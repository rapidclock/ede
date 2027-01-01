//! Retargeting named tabs after a file or folder is renamed on disk.
//!
//! A rename in a folder session's side panel moves an entry within its
//! folder. Every named tab in the profile, in any session, whose path is the
//! renamed entry or lies inside a renamed folder must follow it, so no tab is
//! left pointing at a path that no longer exists.
//!
//! An entry of a server is moved the same way by the tabs of the sessions on
//! that server, and by no others: a path that reads the same here or on
//! another server is another file. Nothing here asks a server; what it said
//! about the paths is handed in (see [`Resolved`]).
//!
//! Retargeted rows keep their identity and membership revision. Other
//! windows' claims (unsaved edits) name a row by that authority, so keeping it
//! lets those windows keep their edits and save them to the new path. Peers
//! notice the new path when they next observe the catalog generation.

use super::{Change, ChangeStatus, Record, Records, Registry, TabUpdate, Update, invalid};
use crate::{
    recovery::{
        Id,
        catalog::{Folder, Session, TabKind},
    },
    ssh::address::Server,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The longest path a retargeted row may hold, matching Save As reservations.
const MAX_PATH_BYTES: usize = 16 << 10;

/// `path` with its `from` prefix replaced by `to`, if it is `from` or lies
/// inside it. Components are compared exactly (native bytes).
pub(crate) fn rebase(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

/// Whether paths of both are paths of one computer: this one, or one server.
pub(super) fn is_same_computer(one: Option<&Server>, other: Option<&Server>) -> bool {
    match (one, other) {
        (Some(one), Some(other)) => one.has_same_login(other),
        (None, None) => true,
        _ => false,
    }
}

/// The paths of a renamed entry as tabs have them, each with what takes its
/// place.
pub(crate) type Spellings = Vec<(PathBuf, PathBuf)>;

/// Where paths lead to, with every link in them followed.
#[derive(Clone, Debug)]
pub(crate) enum Resolved {
    /// Paths of this computer, which is asked each time.
    Here,
    /// Paths of a server, with what it said when it was asked. A path that is
    /// not among them did not exist then, or was not asked about.
    There(Server, Arc<HashMap<PathBuf, PathBuf>>),
}

impl Resolved {
    /// The server that the paths are of. `None` is this computer.
    pub(crate) fn server(&self) -> Option<&Server> {
        match self {
            Self::Here => None,
            Self::There(server, _) => Some(server),
        }
    }

    /// Where `path` leads to, if it exists.
    pub(crate) fn real(&self, path: &Path) -> Option<PathBuf> {
        match self {
            Self::Here => fs::canonicalize(path).ok(),
            Self::There(_, known) => known.get(path).cloned(),
        }
    }

    /// Where `path` lies: its longest existing ancestor with links resolved,
    /// joined with the components that do not exist.
    fn real_existing(&self, path: &Path) -> Option<PathBuf> {
        path.ancestors().find_map(|ancestor| {
            let resolved = self.real(ancestor)?;
            Some(resolved.join(path.strip_prefix(ancestor).ok()?))
        })
    }
}

/// An entry about to be renamed, matched by its own path and, for a real
/// file or folder, by where it resolves, so that a tab reaching it through
/// another spelling (a symlinked folder, `..`, `/tmp` and `/private/tmp`)
/// follows the rename too. Build it before the rename.
#[derive(Clone, Debug)]
pub(crate) struct Renamed {
    from: PathBuf,
    resolved: Option<PathBuf>,
    paths: Resolved,
}

impl Renamed {
    /// `from` as it is now. A symlink is matched by its own path only:
    /// renaming it leaves tabs on what it points to alone.
    pub(crate) fn new(from: &Path) -> Self {
        let link = fs::symlink_metadata(from).map_or(true, |meta| meta.file_type().is_symlink());
        Self {
            from: from.to_path_buf(),
            resolved: (!link).then(|| fs::canonicalize(from).ok()).flatten(),
            paths: Resolved::Here,
        }
    }

    /// The entry of a server at `from`, which is a link or not, with where the
    /// paths that may lead into it lead to.
    pub(crate) fn on_server(from: &Path, is_link: bool, paths: Resolved) -> Self {
        Self {
            from: from.to_path_buf(),
            resolved: (!is_link).then(|| paths.real(from)).flatten(),
            paths,
        }
    }

    /// The server that the entry is on. `None` is this computer.
    pub(crate) fn server(&self) -> Option<&Server> {
        self.paths.server()
    }

    /// The renamed entry's path.
    pub(crate) fn from(&self) -> &Path {
        &self.from
    }

    /// The spelling of the renamed entry that `path` starts with, if `path`
    /// is the entry or lies inside it: `from` itself, or an alias of it. An
    /// alias is a leading part of `path` that itself resolves to the entry;
    /// matching trailing names alone is not enough, since a link named like
    /// what it points to (`app/shared -> ../lib/shared`) would make its
    /// parent (`app`) look like an alias of `lib`.
    ///
    /// What follows the alias is not looked at: it may be a name that does
    /// not exist yet, or a link inside the entry that points anywhere
    /// (`alias/src/out.txt -> ../../elsewhere/real.txt`). The link is an
    /// entry of the renamed folder and moves with it. Of several leading
    /// parts that resolve to the entry, the longest is the spelling.
    pub(crate) fn prefix(&self, path: &Path) -> Option<PathBuf> {
        if path.starts_with(&self.from) {
            return Some(self.from.clone());
        }
        let resolved = self.resolved.as_ref()?;
        path.ancestors()
            .find(|head| self.paths.real(head).is_some_and(|real| real == *resolved))
            .map(Path::to_path_buf)
    }

    /// Whether `path` is the entry or lies inside it, under any spelling
    /// [`Self::spelling`] recognizes.
    pub(crate) fn reaches(&self, path: &Path) -> bool {
        self.spelling(path, Path::new("/")).is_some()
    }

    /// How `path` follows the entry renamed to `to`: the spelling to
    /// replace and what replaces it, if `path` is the entry or lies inside
    /// it. A path with [`Self::prefix`] keeps its spelling, rebased onto
    /// `to`. A link elsewhere that resolves inside the entry (`alias.txt →
    /// foo/real.txt` when `foo` is renamed) would dangle after the rename,
    /// so the whole path is replaced by where it now leads (`bar/real.txt`).
    pub(crate) fn spelling(&self, path: &Path, to: &Path) -> Option<(PathBuf, PathBuf)> {
        if let Some(prefix) = self.prefix(path) {
            return Some((prefix, to.to_path_buf()));
        }
        let rest = self
            .paths
            .real_existing(path)?
            .strip_prefix(self.resolved.as_ref()?)
            .ok()?
            .to_path_buf();
        let target = if rest.as_os_str().is_empty() {
            to.to_path_buf()
        } else {
            to.join(rest)
        };
        Some((path.to_path_buf(), target))
    }
}

/// The paths of `server`, or of this computer, that the catalog names.
fn paths_on<'a>(rows: &'a Records, server: Option<&'a Server>) -> impl Iterator<Item = &'a Path> {
    rows.iter().filter_map(move |row| {
        let (path, on) = match row {
            Record::Tab(tab) => match &tab.kind {
                TabKind::Named { path, .. } => (path, rows.server(tab.session)),
                _ => return None,
            },
            // A folder session opened at or inside a folder that is renamed
            // follows it.
            Record::Session(session) => (&session.folder.as_ref()?.root, session.server.as_ref()),
            _ => return None,
        };
        is_same_computer(on, server).then_some(path.as_path())
    })
}

impl Registry {
    /// Check, before anything moves on disk, that renaming the entry to `to`
    /// can be followed by every tab: no other window is saving an affected
    /// tab or has reserved a Save As path inside it, and no session would
    /// end up with two tabs for one path. Returns every spelling of the
    /// entry that a tab uses with what replaces it (see
    /// [`Renamed::spelling`]), the entry's own path first, for
    /// [`super::Change::RetargetPaths`].
    pub(crate) fn check_retarget(&self, renamed: &Renamed, to: &Path) -> io::Result<Spellings> {
        let catalog = self.catalog.verify()?;
        let rows = catalog.records();
        let mut spellings = vec![(renamed.from.clone(), to.to_path_buf())];
        for current in paths_on(rows, renamed.server()) {
            if let Some(spelling) = renamed.spelling(current, to)
                && !spellings.contains(&spelling)
            {
                spellings.push(spelling);
            }
        }
        self.retargeted_rows(rows, renamed.server(), &spellings)?;
        self.check_peer_destinations(rows, renamed)?;
        Ok(spellings)
    }

    /// Every path of `server` that the catalog names: those of its named tabs,
    /// and the folders of its folder sessions. A server has to be asked where
    /// they lead to before [`Self::check_retarget`].
    pub(crate) fn paths_on(&self, server: &Server) -> io::Result<Vec<PathBuf>> {
        let catalog = self.catalog.verify()?;
        let paths = paths_on(catalog.records(), Some(server));
        Ok(paths.map(Path::to_path_buf).collect())
    }

    /// Let the rename on disk stand while its change, which had these
    /// `spellings`, is open. Should the disk not keep the change, it has to be
    /// made again (see [`Self::repeat_rename`]): the tabs would otherwise
    /// name a path that no longer exists.
    pub(crate) fn stand_by_rename(&mut self, spellings: Spellings, server: Option<Server>) {
        self.renamed = Some((spellings, server));
    }

    /// Whether a rename stands whose change is open or lost.
    pub(crate) fn stands_by_rename(&self) -> bool {
        self.renamed.is_some()
    }

    /// Make the change again of a rename that stands, after the disk did not
    /// keep it. Returns whether the tabs follow the rename now. They cannot
    /// when the entry has been renamed again since, or a tab is in the way.
    ///
    /// A server can not be asked here, so there the rename is taken as it was
    /// made. After an error it is still to be made.
    pub(crate) fn repeat_rename(&mut self) -> io::Result<bool> {
        let (mut spellings, server) = self.renamed.clone().unwrap_or_default();
        spellings.retain(|(from, to)| server.is_some() || (!from.exists() && to.exists()));
        let made = if spellings.is_empty() {
            false
        } else {
            match self.change(Id::fresh()?, Change::RetargetPaths { spellings, server }) {
                Ok(ChangeStatus::Committed(_)) => true,
                Ok(ChangeStatus::Uncertain { error, .. }) => return Err(error),
                Err(error) => match error.kind() {
                    io::ErrorKind::AlreadyExists | io::ErrorKind::InvalidData => false,
                    _ => return Err(error),
                },
            }
        };
        self.renamed = None;
        Ok(made)
    }

    /// The catalog update for a rename on `server`, or on this computer: every
    /// row there at or inside one of the entry's spellings `from`, with its
    /// new path.
    pub(super) fn prepare_retarget(
        &self,
        rows: &Records,
        server: Option<&Server>,
        spellings: &[(PathBuf, PathBuf)],
    ) -> io::Result<Update> {
        let tabs = self
            .retargeted_rows(rows, server, spellings)?
            .into_iter()
            .map(|tab| TabUpdate {
                replaces: Some(tab.id),
                replacement: Some(tab),
            })
            .collect();
        // Folder sessions opened at or inside the renamed folder follow it,
        // keeping their panel state (stored relative to the root).
        let mut sessions = Vec::new();
        for session in rows.sessions() {
            if let Some(folder) = &session.folder
                && is_same_computer(session.server.as_ref(), server)
                && let Some(root) = spellings
                    .iter()
                    .find_map(|(from, to)| rebase(&folder.root, from, to))
            {
                let panel = folder.panel.clone();
                sessions.push(Session {
                    folder: Some(Folder { root, panel }),
                    ..session.clone()
                });
            }
        }
        Ok(Update {
            sessions,
            tabs,
            ..Update::default()
        })
    }

    /// Affected rows with their paths already rebased, after checking peers
    /// and per-session path uniqueness.
    fn retargeted_rows(
        &self,
        rows: &Records,
        server: Option<&Server>,
        spellings: &[(PathBuf, PathBuf)],
    ) -> io::Result<Vec<super::Tab>> {
        if spellings.is_empty()
            || spellings
                .iter()
                .any(|(from, to)| !from.is_absolute() || !to.is_absolute())
            || spellings[0].0 == spellings[0].1
        {
            return Err(invalid("Invalid rename paths"));
        }
        // A tab's path that already is the new name (a link named like it,
        // or the same entry under another letter case): the session has a
        // tab at the new name.
        if spellings.iter().any(|(from, to)| from == to) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "A tab for the new name is already open",
            ));
        }
        let mut moved = Vec::new();
        // Paths of the rows that stay where they are, per session.
        let mut staying: HashMap<Id, HashSet<OsString>> = HashMap::new();
        // New paths of the moved rows, per session: two spellings of the
        // entry in one session would otherwise become one path twice.
        let mut arriving: HashMap<Id, HashSet<OsString>> = HashMap::new();
        for tab in rows.tabs() {
            let TabKind::Named {
                path: current,
                diagnostic,
                kept,
            } = &tab.kind
            else {
                continue;
            };
            if !is_same_computer(rows.server(tab.session), server) {
                continue;
            }
            match spellings
                .iter()
                .find_map(|(from, to)| rebase(current, from, to))
            {
                Some(rebased) => {
                    if rebased.as_os_str().len() > MAX_PATH_BYTES {
                        return Err(invalid("The new path is too long for an open tab"));
                    }
                    if !arriving
                        .entry(tab.session)
                        .or_default()
                        .insert(rebased.clone().into_os_string())
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "Two tabs open this file through different paths",
                        ));
                    }
                    moved.push(super::Tab {
                        kind: TabKind::Named {
                            path: rebased,
                            diagnostic: diagnostic.clone(),
                            kept: kept.clone().map(|mut kept| {
                                kept.noted.retarget(spellings);
                                kept
                            }),
                        },
                        ..tab.clone()
                    });
                }
                None => {
                    staying
                        .entry(tab.session)
                        .or_default()
                        .insert(current.clone().into_os_string());
                }
            }
        }
        for tab in &moved {
            if let TabKind::Named { path: rebased, .. } = &tab.kind
                && staying
                    .get(&tab.session)
                    .is_some_and(|paths| paths.contains(rebased.as_os_str()))
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "A tab for the new name is already open",
                ));
            }
        }
        let ids: Vec<Id> = moved.iter().map(|tab| tab.id).collect();
        let from: Vec<PathBuf> = spellings.iter().map(|(from, _)| from.clone()).collect();
        self.check_peer_retarget(rows, server, &ids, &from)?;
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_replaces_whole_components_only() {
        let from = Path::new("/p/src");
        let to = Path::new("/p/lib");
        assert_eq!(rebase(from, from, to).as_deref(), Some(to));
        assert_eq!(
            rebase(Path::new("/p/src/a/b.rs"), from, to).as_deref(),
            Some(Path::new("/p/lib/a/b.rs"))
        );
        assert_eq!(rebase(Path::new("/p/srcs/a.rs"), from, to), None);
        assert_eq!(rebase(Path::new("/p/a.rs"), from, to), None);
    }

    /// A link named like what it points to (`app/shared -> ../lib/shared`)
    /// is not a spelling of its parent: only a head that resolves to the
    /// renamed entry is an alias, and the link's own path is replaced by
    /// where it now leads.
    #[test]
    fn a_same_named_link_does_not_make_its_parent_an_alias() {
        let root = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(root.path()).unwrap();
        fs::create_dir_all(base.join("lib/shared")).unwrap();
        fs::create_dir_all(base.join("app")).unwrap();
        fs::write(base.join("lib/shared/util.rs"), "util").unwrap();
        fs::write(base.join("app/main.rs"), "main").unwrap();
        std::os::unix::fs::symlink("../lib/shared", base.join("app/shared")).unwrap();
        std::os::unix::fs::symlink("lib", base.join("alias")).unwrap();
        let renamed = Renamed::new(&base.join("lib"));
        let to = base.join("libs");
        let util = base.join("app/shared/util.rs");
        assert_eq!(renamed.prefix(&util), None);
        assert_eq!(
            renamed.spelling(&util, &to),
            Some((util.clone(), to.join("shared/util.rs")))
        );
        assert_eq!(renamed.spelling(&base.join("app/main.rs"), &to), None);
        // A real alias of the entry still keeps its spelling.
        assert_eq!(
            renamed.prefix(&base.join("alias/shared/util.rs")),
            Some(base.join("alias"))
        );
    }

    /// C-8: a path whose last component is a link, reached through an
    /// alias of the renamed folder (`alias -> project`, renaming
    /// `project/src`), keeps that spelling like any other path in the
    /// folder: the link moves with the folder, wherever it points. Paths
    /// that only resolve into the folder, or do not reach it, are treated
    /// as before.
    #[test]
    fn an_alias_path_ending_in_a_link_follows_its_folder() {
        let root = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(root.path()).unwrap();
        fs::create_dir_all(base.join("project/src")).unwrap();
        fs::create_dir_all(base.join("elsewhere")).unwrap();
        fs::write(base.join("elsewhere/real.txt"), "x").unwrap();
        fs::write(base.join("project/src/in.txt"), "x").unwrap();
        fs::write(base.join("project/top.txt"), "x").unwrap();
        let link = std::os::unix::fs::symlink;
        link("../../elsewhere/real.txt", base.join("project/src/out.txt")).unwrap();
        link("in.txt", base.join("project/src/l.txt")).unwrap();
        link("project", base.join("alias")).unwrap();
        link("../project/src/in.txt", base.join("elsewhere/in.txt")).unwrap();
        let renamed = Renamed::new(&base.join("project/src"));
        let to = base.join("project/lib");
        let entry = (base.join("alias/src"), to.clone());
        for name in ["in.txt", "out.txt", "l.txt", "missing.txt"] {
            // The direct spelling and the alias agree for every name.
            assert_eq!(
                renamed.spelling(&base.join("project/src").join(name), &to),
                Some((base.join("project/src"), to.clone())),
                "{name}"
            );
            assert_eq!(
                renamed.spelling(&base.join("alias/src").join(name), &to),
                Some(entry.clone()),
                "{name}"
            );
            assert!(
                renamed.reaches(&base.join("alias/src").join(name)),
                "{name}"
            );
        }
        // A `..` after the alias leaves the folder but still goes through
        // its old name, which stops existing.
        assert_eq!(
            renamed.spelling(&base.join("alias/src/../top.txt"), &to),
            Some(entry.clone())
        );
        // A link elsewhere that leads into the folder is replaced whole.
        let inward = base.join("elsewhere/in.txt");
        assert_eq!(renamed.prefix(&inward), None);
        assert_eq!(
            renamed.spelling(&inward, &to),
            Some((inward.clone(), to.join("in.txt")))
        );
        // Unrelated paths, the link's own target and the alias's other
        // entries do not move.
        for other in [
            "elsewhere/real.txt",
            "alias/top.txt",
            "project/top.txt",
            "alias",
        ] {
            assert_eq!(renamed.spelling(&base.join(other), &to), None, "{other}");
            assert!(!renamed.reaches(&base.join(other)), "{other}");
        }
    }
}
