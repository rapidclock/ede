//! Recovery cleanup performed only while the verified catalog is pinned by the registry lock.

use super::{Id, Options, Reader, Record, Tab, instance_directory, instance_is_live};
use crate::recovery::catalog::TabKind;
use std::{fs, io, path::Path};

/// The recovery-store object a row keeps alive: a scratch's text or a
/// remote tab's cached body.
pub(super) fn object_of(tab: &Tab) -> Option<(Id, Id)> {
    match &tab.kind {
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
    }
}

pub(super) fn object_for(path: &Path, id: Id) -> io::Result<Option<(Id, Id)>> {
    for row in Reader::open(path)? {
        if let Record::Tab(tab) = row?
            && tab.id == id
        {
            return Ok(object_of(&tab));
        }
    }
    Ok(None)
}

pub(super) fn reclaim(options: &Options, path: &Path, object: (Id, Id)) -> io::Result<()> {
    for row in Reader::open(path)? {
        if let Record::Tab(tab) = row?
            && object_of(&tab) == Some(object)
        {
            return Ok(());
        }
    }
    remove_file(&options.object_path(object.0, object.1))
}

pub(super) fn remove_instance(options: &Options, instance: Id) -> io::Result<()> {
    let directory = instance_directory(&options.root.join("instances"), instance);
    remove_file(&directory.join("state"))?;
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
/// An entry that cannot be removed or checked does not stop the sweep: the
/// rest is still cleaned, and the first error is returned at the end.
pub(super) fn sweep(options: &Options, current: Id) -> io::Result<()> {
    let instances = options.root.join("instances");
    let catalog = options.root.join("catalog");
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
            note(reclaim(options, &catalog, (owner, object)));
        }
    }
    for entry in fs::read_dir(&instances)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                note(Err(error));
                continue;
            }
        };
        if let Some(instance) = entry.file_name().to_str().and_then(parse_id)
            && instance != current
        {
            match instance_is_live(&instances, instance) {
                Ok(true) => {}
                Ok(false) => {
                    let _ = remove_instance(options, instance);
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
