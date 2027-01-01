//! Recovery cleanup performed only while the verified catalog is pinned by the registry lock.

use super::{
    Id, Options, Records, Tab, instance_directory, instance_is_live, invalid, private_open,
};
#[cfg(test)]
use crate::document::IoPoint;
use crate::{
    recovery::catalog::{Kept, TabKind, backup},
    ssh,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::{self, DirBuilder},
    io::{self, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    thread,
};

/// The recovery-store objects a row keeps alive: a scratch's text, a remote
/// tab's cached body, or the texts of kept edits.
pub(super) fn objects_of(tab: &Tab) -> impl Iterator<Item = (Id, Id)> {
    let kept = tab.kind.kept().into_iter().flat_map(Kept::stored);
    let kept = kept.map(|text| (text.creator, text.object));
    let one = match &tab.kind {
        TabKind::Scratch {
            creator, object, ..
        } => Some((*creator, *object)),
        TabKind::Stream {
            remote: Some(remote),
            ..
        } => remote
            .cache
            .as_ref()
            .map(|cache| (cache.creator, cache.object)),
        _ => None,
    };
    one.into_iter().chain(kept)
}

/// What a row keeps in the profile.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum Held {
    /// A text in the recovery store: who has written it, and its own number.
    Object(Id, Id),
    /// A folder with working files, and the Instance that left it behind.
    Folder(Id, OsString),
}

/// All that this row keeps.
pub(super) fn held_by(tab: &Tab) -> impl Iterator<Item = Held> {
    let left = tab.kind.kept().and_then(Kept::left);
    let folder = left.map(|left| Held::Folder(left.instance, left.texts.folder.clone().into()));
    let objects = objects_of(tab).map(|(creator, object)| Held::Object(creator, object));
    objects.chain(folder)
}

/// Remove what of this no tab has any more. What cannot be removed is left to the
/// next start.
pub(super) fn reclaim(options: &Options, rows: &Records, unused: Vec<Held>) {
    if unused.is_empty() {
        return;
    }
    let used: HashSet<_> = rows.tabs().flat_map(held_by).collect();
    let mut folders = Vec::new();
    for held in unused {
        if used.contains(&held) {
            continue;
        }
        match held {
            Held::Object(creator, object) => {
                let _ = remove_file(&options.object_path(creator, object));
            }
            Held::Folder(instance, folder) => {
                let directory = instance_directory(&options.root.join("instances"), instance);
                folders.push(Dead::Folder(directory, folder));
            }
        }
    }
    remove_dead(options.clone(), folders);
}

/// The version of the profile that this ede writes, in the file `format` of
/// its Instance's folder. Versions before 0.5 have no such file.
const FORMAT: u32 = 3;

/// Say in the new Instance's `directory` that it reads what this version
/// writes.
pub(super) fn write_format(directory: &Path) -> io::Result<()> {
    writeln!(private_open(&directory.join("format"), true)?, "{FORMAT}")
}

/// Refuse to give the catalog the form that it has while this version runs
/// when an older ede runs with the profile. That one could not read the
/// catalog any more, and so not save either.
///
/// An entry that cannot be checked is not what an older ede leaves.
pub(in crate::recovery::catalog) fn refuse_older(instances: &Path) -> io::Result<()> {
    for entry in fs::read_dir(instances)? {
        let entry = entry?;
        let Some(instance) = entry.file_name().to_str().and_then(parse_id) else {
            continue;
        };
        if !instance_is_live(instances, instance).unwrap_or(false) {
            continue;
        }
        let mut format = String::new();
        let known = private_open(&entry.path().join("format"), false)
            .and_then(|file| file.take(16).read_to_string(&mut format))
            .is_ok_and(|_| {
                format
                    .trim_end()
                    .parse()
                    .is_ok_and(|format: u32| format >= FORMAT)
            });
        if !known {
            return Err(invalid(
                "Quit the older ede that is using this profile, then start ede again",
            ));
        }
    }
    Ok(())
}

/// Whether no other Instance runs with this profile, and none has left unsaved
/// edits that wait to be taken over. One that cannot be checked counts as running.
pub(super) fn is_alone(instances: &Path, current: Id) -> bool {
    let is_dead = |entry: io::Result<fs::DirEntry>| {
        let instance = entry?.file_name().to_str().and_then(parse_id);
        match instance.filter(|instance| *instance != current) {
            Some(instance) => {
                let waits = backup::waits(&instance_directory(instances, instance));
                instance_is_live(instances, instance).map(|live| !live && !waits)
            }
            None => Ok(true),
        }
    };
    fs::read_dir(instances)
        .is_ok_and(|mut entries| entries.all(|entry| is_dead(entry).unwrap_or(false)))
}

/// The folder for the working files of the Instance whose own folder is
/// `directory`. What goes in it is described in `crate::working_folder`.
pub(super) fn work_folder(directory: &Path) -> PathBuf {
    directory.join("work")
}

/// Create the folder for working files in a new Instance's `directory`. Only
/// the user can enter it.
pub(super) fn create_work(_options: &Options, directory: &Path) -> io::Result<()> {
    #[cfg(test)]
    _options.check(IoPoint::WorkFolder)?;
    DirBuilder::new().mode(0o700).create(work_folder(directory))
}

/// Remove the working files of the Instance whose own folder is `directory`, but
/// for the `spared` folders.
///
/// This can take seconds when there is much to remove, so the caller must
/// not hold the registry lock: every other Instance would wait for it. Nobody
/// else touches the folder. A running Instance removes only its own, when it
/// ends, and a dead one's belongs to whoever removed its lease.
///
/// Links in it are removed, never followed.
pub(super) fn remove_work(
    _options: &Options,
    directory: &Path,
    spared: &HashSet<OsString>,
) -> io::Result<()> {
    #[cfg(test)]
    _options.check(IoPoint::WorkRemoval)?;
    let work = work_folder(directory);
    if spared.is_empty() {
        return match fs::remove_dir_all(work) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    let mut first = Ok(());
    for entry in fs::read_dir(work)? {
        let entry = entry?;
        if spared.contains(&entry.file_name()) {
            continue;
        }
        let removed = match entry.file_type() {
            Ok(kind) if kind.is_dir() => fs::remove_dir_all(entry.path()),
            _ => fs::remove_file(entry.path()),
        };
        first = first.and(removed);
    }
    first
}

/// What is left of an Instance that has ended, and that nobody needs.
pub(super) enum Dead {
    /// All of its folder but for these folders with working files, which tabs have.
    Instance(PathBuf, HashSet<OsString>),
    /// One folder with working files that a tab had.
    Folder(PathBuf, OsString),
}

/// The folders with working files that rows name, by the Instance that left them.
fn folders_of(rows: &Records) -> HashMap<Id, HashSet<OsString>> {
    let mut folders: HashMap<_, HashSet<_>> = HashMap::new();
    for held in rows.tabs().flat_map(held_by) {
        if let Held::Folder(instance, folder) = held {
            folders.entry(instance).or_default().insert(folder);
        }
    }
    folders
}

/// Remove what is quick to remove of these Instances. They have ended, and nothing
/// of them waits to be taken over. The rest is the answer.
pub(super) fn remove_instances(options: &Options, rows: &Records, ended: Vec<Id>) -> Vec<Dead> {
    let mut folders = folders_of(rows);
    let instances = options.root.join("instances");
    let ended = ended.into_iter();
    let ended = ended.filter(|instance| remove_instance(options, *instance).is_err());
    ended
        .map(|instance| {
            let spared = folders.remove(&instance).unwrap_or_default();
            Dead::Instance(instance_directory(&instances, instance), spared)
        })
        .collect()
}

/// Remove what nobody needs of dead Instances, on a thread of its own, so that
/// ede goes on meanwhile. What cannot be removed now, also because ede ends first,
/// is left to the next start.
pub(super) fn remove_dead(_options: Options, dead: Vec<Dead>) {
    if dead.is_empty() {
        return;
    }
    let _ = thread::Builder::new()
        .name("ede-sweep".into())
        .spawn(move || {
            for dead in dead {
                #[cfg(test)]
                if _options.check(IoPoint::WorkRemoval).is_err() {
                    continue;
                }
                let (directory, spared) = match dead {
                    Dead::Instance(directory, spared) => (directory, spared),
                    Dead::Folder(directory, folder) => {
                        let work = work_folder(&directory);
                        let _ = fs::remove_dir_all(work.join(folder));
                        // Unless something else is still in them.
                        let _ = fs::remove_dir(work);
                        let _ = fs::remove_dir(directory);
                        continue;
                    }
                };
                // It can be outside the profile, and only a file in here
                // tells where. That file stays until the folder is gone.
                if ssh::folder::remove(&directory).is_err() || !spared.is_empty() {
                    let _ = remove_work(&_options, &directory, &spared);
                    continue;
                }
                // Not only `work`: an Instance that was killed while it
                // replaced its state has left the new one as well.
                let _ = fs::remove_dir_all(directory);
            }
        });
}

/// Remove an Instance's state, format, ssh folder, lease and folder. The folder
/// stays, and this fails, while its working files are still in it (see
/// [`remove_work`]). Without a lease the Instance counts as dead from then on.
pub(super) fn remove_instance(options: &Options, instance: Id) -> io::Result<()> {
    let directory = instance_directory(&options.root.join("instances"), instance);
    remove_file(&directory.join("state"))?;
    remove_file(&directory.join("format"))?;
    // A few small files. It can be outside the profile.
    ssh::folder::remove(&directory)?;
    remove_file(&directory.join("lease"))?;
    match fs::remove_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// The startup sweep can discard abandoned staging and finalized unpublished objects.
///
/// It runs under the registry lock. Every catalog publication stages under
/// that lock too, so a catalog stage found here was left by a process that
/// stopped part way through publishing, and is removed.
///
/// What is left of dead Instances and can take long to remove, such as working
/// files, is added to `dead`. That is left to [`remove_dead`], once the lock is
/// released. An Instance whose unsaved edits wait to be taken over is not touched.
///
/// An entry that cannot be removed or checked does not stop the sweep: the
/// rest is still cleaned, and the first error is returned at the end.
pub(super) fn sweep(
    options: &Options,
    rows: &Records,
    current: Id,
    dead: &mut Vec<Dead>,
) -> io::Result<()> {
    let instances = options.root.join("instances");
    let mut unused = Vec::new();
    let mut first = Ok(());
    let mut note = |result: io::Result<()>| {
        if first.is_ok() {
            first = result;
        }
    };
    for entry in fs::read_dir(&options.root)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                note(Err(error));
                continue;
            }
        };
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("sessions-catalog-stage-"))
        {
            note(remove_file(&entry.path()));
        }
    }
    for entry in fs::read_dir(options.root.join("objects"))? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                note(Err(error));
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some((owner, temporary)) = name
            .strip_prefix("session-object-stage-")
            .and_then(|rest| rest.split_once('-'))
            && !temporary.is_empty()
            && let Some(owner) = parse_id(owner)
        {
            match instance_is_live(&instances, owner) {
                Ok(true) => {}
                Ok(false) => note(remove_file(&entry.path())),
                Err(error) => note(Err(error)),
            }
        } else if let Some((owner, object)) = name.split_once('-')
            && let (Some(owner), Some(object)) = (parse_id(owner), parse_id(object))
        {
            unused.push(Held::Object(owner, object));
        }
    }
    reclaim(options, rows, unused);
    let mut ended = Vec::new();
    for entry in fs::read_dir(&instances)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                note(Err(error));
                continue;
            }
        };
        // A link by such a name is no Instance: nothing behind it is removed.
        if let Some(instance) = entry.file_name().to_str().and_then(parse_id)
            && instance != current
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            match instance_is_live(&instances, instance) {
                Ok(true) => {}
                Ok(false) => {
                    let directory = entry.path();
                    if !backup::waits(&directory) && !backup::was_damaged(&directory) {
                        ended.push(instance);
                    }
                }
                Err(error) => note(Err(error)),
            }
        }
    }
    dead.extend(remove_instances(options, rows, ended));
    first
}

pub(super) fn parse_id(name: &str) -> Option<Id> {
    (name.len() == 32
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then(|| u128::from_str_radix(name, 16).ok())
    .flatten()
    .filter(|value| *value != 0)
    .map(Id)
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
