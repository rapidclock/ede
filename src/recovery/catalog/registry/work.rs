//! Process-backed presence and work guards for profile catalog transactions.

use super::{
    KeptElsewhere, Records, Registry, TabAuthority, instance_directory, instance_is_live, invalid,
    maintenance, tabs,
};
use crate::{
    recovery::{Id, catalog::TabKind, private_open},
    ssh::address::Server,
};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    fs,
    io::{self, BufReader, Read, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"EDEWORK3";
const MAX_CLAIMS: usize = 4096;
const MAX_PATH_BYTES: usize = 16 << 10;

/// The authority held by this process between registry admissions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Work {
    Dirty,
    Transition(Id),
}

/// The session a live peer is viewing or switching to.
#[derive(Clone, Copy, Debug)]
pub(super) struct Presence {
    pub(super) instance: Id,
    pub(super) active: Option<Id>,
    pub(super) attaching: Option<Id>,
}

#[derive(Clone)]
pub(super) struct Claim {
    pub(super) at: TabAuthority,
    pub(super) dirty: bool,
    pub(super) transition: Option<Id>,
    destination: Option<PathBuf>,
}

impl Claim {
    /// The path this claim reserved, if any: a Save As destination, or the
    /// tab's own path while an in-place save is advertised.
    pub(super) fn destination(&self) -> Option<&Path> {
        self.destination.as_deref()
    }
}

/// What live peers have under way. A change that looks at many tabs reads it
/// once: it stays true for as long as this Instance holds the registry lock.
#[derive(Default)]
pub(super) struct Peers {
    /// Tabs with unsaved changes.
    dirty: HashSet<Id>,
    /// Tabs that are being saved.
    saving: HashSet<Id>,
    /// The paths that these saves have reserved for themselves, each with the
    /// server that it is on.
    reserved: HashSet<(Option<String>, OsString)>,
}

impl Peers {
    /// A live process with unfinished work keeps its authority even if
    /// suspended.
    pub(super) fn check_work(&self, id: Id, exclusive: bool) -> io::Result<()> {
        if self.saving.contains(&id) || (exclusive && self.dirty.contains(&id)) {
            return Err(KeptElsewhere::error("Another window has work in this tab"));
        }
        Ok(())
    }

    /// Refuse a new tab or a Save As at `destination` while a peer's Save As
    /// reserved it. A peer's save in place does not reserve its own path
    /// against opening the file elsewhere.
    pub(super) fn check_path(&self, on: Option<&Server>, destination: &Path) -> io::Result<()> {
        let destination = destination.as_os_str().to_owned();
        if self
            .reserved
            .contains(&(on.map(Server::to_string), destination))
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Another window reserved this Save As path",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(super) struct State {
    pub(super) active: Option<Id>,
    attaching: Option<Id>,
    pub(super) claims: BTreeMap<Id, Claim>,
}

impl Registry {
    /// Recover a committed conversion while its original reservation still protects the row.
    pub(crate) fn converted_save_as(
        &self,
        before: TabAuthority,
        request: Id,
        destination: &Path,
    ) -> io::Result<Option<super::Tab>> {
        let catalog = self.catalog.verify()?;
        if !self.state.claims.get(&before.id).is_some_and(|claim| {
            claim.at == before
                && claim.transition == Some(request)
                && claim.destination.as_deref() == Some(destination)
        }) {
            return Err(invalid("Save As reservation no longer exists"));
        }
        Ok(catalog.records().tab(before.id).filter(|tab| tab.session == before.session
            && tab.membership > before.membership
            && matches!(&tab.kind, TabKind::Named { path, .. } if path.as_os_str() == destination.as_os_str())).cloned())
    }

    /// Transfer protected work from the reserved revision to its confirmed replacement.
    pub(crate) fn rebind_work(
        &mut self,
        before: TabAuthority,
        after: TabAuthority,
        request: Id,
        dirty: bool,
    ) -> io::Result<()> {
        let _guard = self.catalog.lock()?;
        let mut state = self.state.clone();
        let claim = state
            .claims
            .get_mut(&before.id)
            .filter(|claim| claim.at == before && claim.transition == Some(request))
            .ok_or_else(|| invalid("Save As reservation no longer exists"))?;
        claim.at = after;
        claim.transition = None;
        claim.destination = None;
        claim.dirty = dirty;
        if !dirty {
            state.claims.remove(&before.id);
        }
        self.write_state(&state)?;
        self.state = state;
        Ok(())
    }

    /// Advertise both views during switch, then commit active presence under the same authority.
    pub(crate) fn presence(&mut self, active: Option<Id>, attaching: Option<Id>) -> io::Result<()> {
        let catalog = self.catalog.verify()?;
        for target in [active, attaching].into_iter().flatten() {
            tabs::require_session(catalog.records(), target)?;
        }
        let state = State {
            active,
            attaching,
            ..self.state.clone()
        };
        self.write_state(&state)?;
        self.state = state;
        Ok(())
    }

    /// Commit a switch only if its prepared catalog generation and attaching state still match.
    pub(crate) fn attach(
        &mut self,
        previous: Option<Id>,
        target: Id,
        expected: u64,
    ) -> io::Result<()> {
        let catalog = self.catalog.verify()?;
        if catalog.generation() != expected
            || self.state.active != previous
            || self.state.attaching != Some(target)
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Session changed during attachment; retry the switch",
            ));
        }
        tabs::require_session(catalog.records(), target)?;
        let state = State {
            active: Some(target),
            attaching: None,
            ..self.state.clone()
        };
        self.write_state(&state)?;
        self.state = state;
        Ok(())
    }

    /// Admit a dirty claim or membership transition only against current authority.
    pub(crate) fn claim(
        &mut self,
        at: TabAuthority,
        content: Option<u64>,
        work: Work,
    ) -> io::Result<()> {
        self.claim_work(at, content, work, None)
    }

    pub(crate) fn reserve_save_as(
        &mut self,
        at: TabAuthority,
        content: Option<u64>,
        request: Id,
        destination: PathBuf,
    ) -> io::Result<()> {
        self.claim_work(at, content, Work::Transition(request), Some(destination))
    }

    /// How many more tabs this window can protect.
    pub(crate) fn claims_left(&self) -> usize {
        MAX_CLAIMS.saturating_sub(self.state.claims.len())
    }

    /// Protect as many tabs beside `at` as leave room for `left` more, in memory
    /// only, for tests of the limit.
    #[cfg(test)]
    pub(crate) fn fill_claims(&mut self, at: TabAuthority, left: usize) {
        while self.claims_left() > left {
            let id = Id::fresh().unwrap();
            self.state.claims.insert(
                id,
                Claim {
                    at: TabAuthority { id, ..at },
                    dirty: true,
                    transition: None,
                    destination: None,
                },
            );
        }
    }

    fn claim_work(
        &mut self,
        at: TabAuthority,
        content: Option<u64>,
        work: Work,
        destination: Option<PathBuf>,
    ) -> io::Result<()> {
        let catalog = self.catalog.verify()?;
        let tab = tabs::require_tab(catalog.records(), at)?;
        if let Some(content) = content
            && !matches!(tab.kind, TabKind::Scratch { content: current, .. } if content == current)
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Scratch changed in another window; retry after refresh",
            ));
        }
        let rows = catalog.records();
        let peers = self.peers(rows)?;
        peers.check_work(at.id, matches!(work, Work::Transition(_)))?;
        if let Some(destination) = destination.as_ref() {
            if !destination.is_absolute() || destination.as_os_str().len() > MAX_PATH_BYTES {
                return Err(invalid(
                    "Save As path exceeds the profile reservation limit",
                ));
            }
            peers.check_path(rows.server(at.session), destination)?;
            tabs::check_path_duplicate(rows, at.session, at.id, destination)?;
        }
        let mut state = self.state.clone();
        if !state.claims.contains_key(&at.id) && state.claims.len() == MAX_CLAIMS {
            return Err(io::Error::other("Too many protected tabs in this window"));
        }
        let claim = state.claims.entry(at.id).or_insert(Claim {
            at,
            dirty: false,
            transition: None,
            destination: None,
        });
        if claim.at != at {
            return Err(invalid(
                "Existing work belongs to an earlier membership revision",
            ));
        }
        match work {
            Work::Dirty => claim.dirty = true,
            Work::Transition(request) => {
                if claim.transition.is_some_and(|running| request != running) {
                    return Err(io::Error::other("A tab transition is already in progress"));
                }
                claim.transition = Some(request);
                claim.destination = destination;
            }
        }
        self.write_state(&state)?;
        self.state = state;
        Ok(())
    }

    /// Advertise an in-place save of `path` for the tab at `at`, until
    /// [`Registry::release_save_in_place`]. Peers read it as a reserved
    /// path, so a rename or delete of `path` or of a folder above it waits
    /// for the save, as it does for a Save As. It takes no exclusive
    /// authority: peers may keep editing and saving the same tab.
    pub(crate) fn claim_save_in_place(
        &mut self,
        at: TabAuthority,
        path: PathBuf,
    ) -> io::Result<()> {
        let catalog = self.catalog.verify()?;
        let tab = tabs::require_tab(catalog.records(), at)?;
        // A peer may have renamed the file since this window last polled;
        // its save must not publish under the old name.
        if !matches!(&tab.kind, TabKind::Named { path: current, .. } if current == &path) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "The file was renamed in another window; save again",
            ));
        }
        if !path.is_absolute() || path.as_os_str().len() > MAX_PATH_BYTES {
            return Err(invalid("Save path exceeds the profile reservation limit"));
        }
        let mut state = self.state.clone();
        if !state.claims.contains_key(&at.id) && state.claims.len() == MAX_CLAIMS {
            return Err(io::Error::other("Too many protected tabs in this window"));
        }
        let claim = state.claims.entry(at.id).or_insert(Claim {
            at,
            dirty: false,
            transition: None,
            destination: None,
        });
        if claim.at != at {
            return Err(invalid(
                "Existing work belongs to an earlier membership revision",
            ));
        }
        if claim.transition.is_some() {
            return Err(io::Error::other("A tab transition is already in progress"));
        }
        claim.destination = Some(path);
        self.write_state(&state)?;
        self.state = state;
        Ok(())
    }

    /// End the in-place save advertised by [`Registry::claim_save_in_place`],
    /// keeping any dirty claim on the tab.
    pub(crate) fn release_save_in_place(&mut self, at: TabAuthority) -> io::Result<()> {
        let _guard = self.catalog.lock()?;
        let mut state = self.state.clone();
        let Some(claim) = state
            .claims
            .get_mut(&at.id)
            .filter(|claim| claim.at == at && claim.transition.is_none())
        else {
            return Ok(());
        };
        claim.destination = None;
        if !claim.dirty {
            state.claims.remove(&at.id);
        }
        self.write_state(&state)?;
        self.state = state;
        Ok(())
    }

    /// Release precisely the completed kind of work while retaining other claims.
    pub(crate) fn release(&mut self, at: TabAuthority, work: Work) -> io::Result<()> {
        let _guard = self.catalog.lock()?;
        let mut state = self.state.clone();
        let Some(claim) = state.claims.get_mut(&at.id).filter(|claim| claim.at == at) else {
            return Ok(());
        };
        match work {
            Work::Dirty => claim.dirty = false,
            Work::Transition(request) if claim.transition == Some(request) => {
                claim.transition = None;
                claim.destination = None;
            }
            Work::Transition(_) => return Ok(()),
        }
        // An in-place save's reserved path keeps the claim until it ends.
        if !claim.dirty && claim.transition.is_none() && claim.destination.is_none() {
            state.claims.remove(&at.id);
        }
        self.write_state(&state)?;
        self.state = state;
        Ok(())
    }

    /// Refuse a rename while another window is saving one of the `tabs`
    /// being retargeted, or has reserved a Save As or in-place save path at
    /// or under `from`.
    pub(super) fn check_peer_retarget(
        &self,
        rows: &Records,
        server: Option<&Server>,
        tabs: &[Id],
        from: &[PathBuf],
    ) -> io::Result<()> {
        self.check_peer_claims(rows, server, |claim| {
            let saving = claim.transition.is_some() && tabs.contains(&claim.at.id);
            let reserved = claim
                .destination
                .as_ref()
                .is_some_and(|path| from.iter().any(|from| path.starts_with(from)));
            if saving || reserved {
                Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Another window is saving a file being renamed",
                ))
            } else {
                Ok(())
            }
        })
    }

    /// Refuse a rename while another window has reserved a Save As or
    /// in-place save path inside the renamed entry under any spelling: a
    /// path through a link to it that no tab or session record uses.
    pub(super) fn check_peer_destinations(
        &self,
        rows: &Records,
        renamed: &super::Renamed,
    ) -> io::Result<()> {
        self.check_peer_claims(rows, renamed.server(), |claim| {
            if claim
                .destination
                .as_ref()
                .is_some_and(|path| renamed.reaches(path))
            {
                Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Another window is saving a file being renamed",
                ))
            } else {
                Ok(())
            }
        })
    }

    /// What the live peers have under way.
    pub(super) fn peers(&self, rows: &Records) -> io::Result<Peers> {
        let mut peers = Peers::default();
        self.scan_peers(
            |_| Ok(()),
            |_, claim| {
                if claim.transition.is_some() {
                    peers.saving.insert(claim.at.id);
                    let on = rows.server(claim.at.session).map(Server::to_string);
                    let destination = claim.destination.map(|path| (on, path.into()));
                    peers.reserved.extend(destination);
                }
                if claim.dirty {
                    peers.dirty.insert(claim.at.id);
                }
                Ok(())
            },
        )?;
        Ok(peers)
    }

    /// Check the claims on the files of `server`, or of this computer, and on
    /// tabs there without a file.
    fn check_peer_claims(
        &self,
        rows: &Records,
        server: Option<&Server>,
        check: impl Fn(Claim) -> io::Result<()>,
    ) -> io::Result<()> {
        self.scan_peers(
            |_| Ok(()),
            |_, claim| {
                if super::retarget::is_same_computer(rows.server(claim.at.session), server) {
                    check(claim)
                } else {
                    Ok(())
                }
            },
        )
    }

    /// Visit each live peer's advertised presence and its protected claims.
    pub(super) fn scan_peers(
        &self,
        mut presence: impl FnMut(Presence) -> io::Result<()>,
        mut claims: impl FnMut(Id, Claim) -> io::Result<()>,
    ) -> io::Result<()> {
        let instances = self.options.root.join("instances");
        for entry in fs::read_dir(&instances)? {
            let entry = entry?;
            // Another program can leave something here, as Finder does with a
            // folder that somebody has looked at. It is no Instance.
            let name = entry.file_name();
            let Some(peer) = name.to_str().and_then(maintenance::parse_id) else {
                continue;
            };
            if peer == self.instance || !instance_is_live(&instances, peer)? {
                continue;
            }
            let mut file = match private_open(&entry.path().join("state"), false) {
                Ok(file) => BufReader::new(file),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let mut magic = [0; 8];
            file.read_exact(&mut magic)?;
            if &magic != MAGIC || read_id(&mut file)? != peer {
                return Err(invalid("Invalid session instance state"));
            }
            let (active, attaching) = (read_id(&mut file)?, read_id(&mut file)?);
            presence(Presence {
                instance: peer,
                active: (active != Id::default()).then_some(active),
                attaching: (attaching != Id::default()).then_some(attaching),
            })?;
            let mut count = [0; 4];
            file.read_exact(&mut count)?;
            let count = u32::from_le_bytes(count) as usize;
            if count > MAX_CLAIMS {
                return Err(invalid("Instance state exceeds protected tab capacity"));
            }
            for _ in 0..count {
                let tab = read_id(&mut file)?;
                let session = read_id(&mut file)?;
                let mut revision = [0; 8];
                file.read_exact(&mut revision)?;
                let mut dirty = [0; 1];
                file.read_exact(&mut dirty)?;
                let transition = read_id(&mut file)?;
                let mut length = [0; 4];
                file.read_exact(&mut length)?;
                let length = u32::from_le_bytes(length) as usize;
                if length > MAX_PATH_BYTES || dirty[0] > 1 {
                    return Err(invalid("Invalid session instance claim"));
                }
                let mut destination = vec![0; length];
                file.read_exact(&mut destination)?;
                claims(
                    peer,
                    Claim {
                        at: TabAuthority {
                            id: tab,
                            session,
                            membership: u64::from_le_bytes(revision),
                        },
                        dirty: dirty[0] != 0,
                        transition: (transition != Id::default()).then_some(transition),
                        destination: (length != 0)
                            .then(|| PathBuf::from(std::ffi::OsString::from_vec(destination))),
                    },
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn write_state(&self, state: &State) -> io::Result<()> {
        let directory = instance_directory(&self.options.root.join("instances"), self.instance);
        let mut bytes = MAGIC.to_vec();
        write_id(&mut bytes, self.instance);
        write_id(&mut bytes, state.active.unwrap_or_default());
        write_id(&mut bytes, state.attaching.unwrap_or_default());
        bytes.extend((state.claims.len() as u32).to_le_bytes());
        for claim in state.claims.values() {
            write_id(&mut bytes, claim.at.id);
            write_id(&mut bytes, claim.at.session);
            bytes.extend(claim.at.membership.to_le_bytes());
            bytes.push(claim.dirty.into());
            write_id(&mut bytes, claim.transition.unwrap_or_default());
            let destination = claim
                .destination
                .as_ref()
                .map_or(&[][..], |path| path.as_os_str().as_bytes());
            bytes.extend((destination.len() as u32).to_le_bytes());
            bytes.extend(destination);
        }
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        file.write_all(&bytes)?;
        file.persist(directory.join("state"))
            .map_err(|error| error.error)?;
        Ok(())
    }
}

fn read_id(file: &mut impl Read) -> io::Result<Id> {
    let mut bytes = [0; 16];
    file.read_exact(&mut bytes)?;
    Ok(Id(u128::from_le_bytes(bytes)))
}

fn write_id(bytes: &mut Vec<u8>, id: Id) {
    bytes.extend(id.0.to_le_bytes());
}

impl Registry {
    /// A local dirty claim can follow its tab. An in-flight transition cannot.
    pub(super) fn check_move_claims(&self, peers: &Peers, at: TabAuthority) -> io::Result<()> {
        if self
            .state
            .claims
            .get(&at.id)
            .is_some_and(|claim| claim.at != at || claim.transition.is_some())
        {
            return Err(io::Error::other("Finish saving before moving tabs"));
        }
        peers.check_work(at.id, true)
    }

    /// Replace all local claims together. Until this succeeds, peers still check the stable ID.
    pub(crate) fn finish_move(&mut self, request: Id) -> io::Result<Vec<super::Tab>> {
        let _guard = self.catalog.lock()?;
        let rows = self.published_rows(request)?.to_vec();
        if !rows
            .iter()
            .any(|row| self.state.claims.contains_key(&row.id))
        {
            return Ok(rows);
        }
        let mut state = self.state.clone();
        for row in &rows {
            if matches!(row.kind, TabKind::Scratch { .. }) {
                state.claims.remove(&row.id);
            } else if let Some(claim) = state.claims.get_mut(&row.id) {
                claim.at = TabAuthority::from(row);
            }
        }
        self.write_state(&state)?;
        self.state = state;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::{
        Options,
        catalog::registry::{NewTab, TabChange},
        profile::transact_tab,
    };

    /// A registry on a fresh profile and one named row in its default session.
    fn fixture(directory: &Path) -> (Registry, TabAuthority) {
        let mut registry = Registry::open(Options {
            root: directory.join("state"),
            reserve_bytes: 0,
            ..Options::default()
        })
        .unwrap();
        let session = registry.page(None).unwrap()[0].id;
        let row = transact_tab(
            &mut registry,
            TabChange::Add {
                session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Named(directory.join("a.txt")),
            },
        )
        .unwrap();
        (registry, TabAuthority::from(&row))
    }

    /// The claims this registry has published for its window.
    fn published(registry: &Registry) -> usize {
        registry.state.claims.len()
    }

    /// F12: a Save As reservation needs an absolute destination within the
    /// path limit, and a refused one records nothing.
    #[test]
    fn save_as_reservations_need_a_bounded_absolute_path() {
        let directory = tempfile::tempdir().unwrap();
        let (mut registry, at) = fixture(directory.path());
        let long = directory.path().join("x".repeat(MAX_PATH_BYTES));
        for destination in [PathBuf::from("relative.txt"), long] {
            let error = registry
                .reserve_save_as(at, None, Id::fresh().unwrap(), destination)
                .unwrap_err();
            assert_eq!(
                error.to_string(),
                "Save As path exceeds the profile reservation limit"
            );
            assert_eq!(published(&registry), 0);
        }
        let mut limit = directory.path().as_os_str().to_owned();
        limit.push("/");
        let room = MAX_PATH_BYTES - limit.len();
        limit.push("y".repeat(room));
        registry
            .reserve_save_as(at, None, Id::fresh().unwrap(), PathBuf::from(limit))
            .unwrap();
        assert_eq!(published(&registry), 1);
    }

    /// What another program leaves between the folders of the Instances, such as
    /// Finder's `.DS_Store`, stops no work. What another window has under way is
    /// still found.
    #[test]
    fn a_foreign_file_between_the_instances_stops_no_work() {
        let directory = tempfile::tempdir().unwrap();
        let (mut registry, at) = fixture(directory.path());
        let instances = registry.options.root.join("instances");
        for name in [".DS_Store", &"0".repeat(32), &"F".repeat(32)] {
            fs::write(instances.join(name), "foreign").unwrap();
        }
        fs::create_dir(instances.join("lost+found")).unwrap();

        registry.claim(at, None, Work::Dirty).unwrap();
        transact_tab(
            &mut registry,
            TabChange::Add {
                session: at.session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Named(directory.path().join("b.txt")),
            },
        )
        .unwrap();

        let mut other = Registry::open(registry.options.clone()).unwrap();
        let save = Work::Transition(Id::fresh().unwrap());
        let error = other.claim(at, None, save).unwrap_err();
        assert_eq!(error.to_string(), "Another window has work in this tab");
    }

    /// F12: a window can protect at most `MAX_CLAIMS` tabs; a tab it
    /// already protects can still take more work at the limit.
    #[test]
    fn a_window_protects_a_bounded_number_of_tabs() {
        let directory = tempfile::tempdir().unwrap();
        let (mut registry, at) = fixture(directory.path());
        registry.claim(at, None, Work::Dirty).unwrap();
        registry.fill_claims(at, 0);
        let session = at.session;
        let other = transact_tab(
            &mut registry,
            TabChange::Add {
                session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Named(directory.path().join("b.txt")),
            },
        )
        .unwrap();
        let error = registry
            .claim(TabAuthority::from(&other), None, Work::Dirty)
            .unwrap_err();
        assert_eq!(error.to_string(), "Too many protected tabs in this window");
        assert_eq!(published(&registry), MAX_CLAIMS);
        registry
            .claim(at, None, Work::Transition(Id::fresh().unwrap()))
            .unwrap();
    }

    /// F12 (M18): work held for an earlier membership of a tab is not
    /// silently carried over to the tab's new membership.
    #[test]
    fn work_from_an_earlier_membership_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let (mut registry, at) = fixture(directory.path());
        registry.claim(at, None, Work::Dirty).unwrap();
        let row = transact_tab(
            &mut registry,
            TabChange::Convert {
                at,
                kind: NewTab::Named(directory.path().join("converted.txt")),
            },
        )
        .unwrap();
        let now = TabAuthority::from(&row);
        assert_ne!(now.membership, at.membership);
        let error = registry.claim(now, None, Work::Dirty).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Existing work belongs to an earlier membership revision"
        );
        assert_eq!(registry.state.claims[&at.id].at, at);
    }

    /// F12: one transition at a time per tab; repeating the running one is
    /// accepted.
    #[test]
    fn a_second_transition_waits_for_the_first() {
        let directory = tempfile::tempdir().unwrap();
        let (mut registry, at) = fixture(directory.path());
        let first = Id::fresh().unwrap();
        let destination = directory.path().join("first.txt");
        registry
            .reserve_save_as(at, None, first, destination.clone())
            .unwrap();
        let error = registry
            .reserve_save_as(
                at,
                None,
                Id::fresh().unwrap(),
                directory.path().join("second.txt"),
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "A tab transition is already in progress");
        let claim = &registry.state.claims[&at.id];
        assert_eq!(claim.transition, Some(first));
        assert_eq!(claim.destination(), Some(destination.as_path()));
        registry
            .reserve_save_as(at, None, first, destination)
            .unwrap();
    }
}
