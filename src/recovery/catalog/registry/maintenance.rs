//! Recovery cleanup performed only while the verified catalog is pinned by the registry lock.

use super::{
    Id, Options, Records, Tab, instance_directory, instance_is_live, invalid, private_open,
};
#[cfg(test)]
use crate::document::IoPoint;
use crate::{
    recovery::catalog::{Kept, TabKind},
    ssh,
};
use std::{
    collections::HashSet,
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

/// Remove those of the `objects` that no tab has any more. One that cannot be
/// removed is left to the next start.
pub(super) fn reclaim(options: &Options, rows: &Records, objects: Vec<(Id, Id)>) {
    if objects.is_empty() {
        return;
    }
    let used: HashSet<_> = rows.tabs().flat_map(objects_of).collect();
    for object in objects {
        if !used.contains(&object) {
            let _ = remove_file(&options.object_path(object.0, object.1));
        }
    }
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

/// Whether no other Instance runs with this profile. One that cannot be
/// checked counts as running.
pub(super) fn is_alone(instances: &Path, current: Id) -> bool {
    let is_dead = |entry: io::Result<fs::DirEntry>| {
        let instance = entry?.file_name().to_str().and_then(parse_id);
        match instance.filter(|instance| *instance != current) {
            Some(instance) => instance_is_live(instances, instance).map(|live| !live),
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

/// Remove the working files of the Instance whose own folder is `directory`.
///
/// This can take seconds when there is much to remove, so the caller must
/// not hold the registry lock: every other Instance would wait for it. Nobody
/// else touches the folder. A running Instance removes only its own, when it
/// ends, and a dead one's belongs to whoever removed its lease.
///
/// Links in it are removed, never followed.
pub(super) fn remove_work(_options: &Options, directory: &Path) -> io::Result<()> {
    #[cfg(test)]
    _options.check(IoPoint::WorkRemoval)?;
    match fs::remove_dir_all(work_folder(directory)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Remove what `sweep` found of dead Instances, on a thread of its own, so
/// that the start goes on meanwhile. What cannot be removed now, also because
/// ede ends first, is left to the next start.
pub(super) fn remove_dead(_options: Options, dead: Vec<PathBuf>) {
    if dead.is_empty() {
        return;
    }
    let _ = thread::Builder::new()
        .name("ede-sweep".into())
        .spawn(move || {
            for directory in dead {
                #[cfg(test)]
                if _options.check(IoPoint::WorkRemoval).is_err() {
                    continue;
                }
                // It can be outside the profile, and only a file in here
                // tells where. That file stays until the folder is gone.
                if ssh::folder::remove(&directory).is_err() {
                    let _ = fs::remove_dir_all(work_folder(&directory));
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
/// The folders of dead Instances that still have working files are added to
/// `dead`. Removing those can take long, so it is left to [`remove_dead`],
/// once the lock is released.
///
/// An entry that cannot be removed or checked does not stop the sweep: the
/// rest is still cleaned, and the first error is returned at the end.
pub(super) fn sweep(
    options: &Options,
    rows: &Records,
    current: Id,
    dead: &mut Vec<PathBuf>,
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
            unused.push((owner, object));
        }
    }
    reclaim(options, rows, unused);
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
                    if remove_instance(options, instance).is_err() {
                        dead.push(entry.path());
                    }
                }
                Err(error) => note(Err(error)),
            }
        }
    }
    first
}

fn parse_id(name: &str) -> Option<Id> {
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
