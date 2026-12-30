//! Profile-wide session metadata and the atomic switch from legacy scratch recovery.

use super::{
    Catalog as LegacyCatalog, Entry, Id, MAGIC as LEGACY_MAGIC, Options, PAGE_ENTRIES, View,
    invalid, lock_file, private_directory, private_open, try_lock, unlock,
};
#[cfg(test)]
use crate::document::Cancellation;
use crate::document::{Format, IoPoint, LeftTexts, Noted};
use crate::ssh::address::Server;
use codec::{MAGIC, truncated};
pub(crate) use groups::{Group, Placement};
pub(crate) use journal::Check;
use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use unicase::UniCase;

mod audit;
pub(crate) mod backup;
mod codec;
pub(crate) mod folder;
pub(crate) mod groups;
mod image;
mod journal;
mod records;
pub(crate) mod registry;

/// Session identity and revisions are shared; focus is the initial value for a new attachment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Session {
    pub(crate) id: Id,
    pub(crate) ordinal: u64,
    pub(crate) created: u64,
    pub(crate) name: Option<String>,
    pub(crate) membership: u64,
    pub(crate) focus: Option<Id>,
    /// The folder this session was opened for, or `None` for an ordinary session.
    pub(crate) folder: Option<Folder>,
    /// The server that this session is tied to. Its named tabs are files there.
    /// `None` when they are on this computer.
    pub(crate) server: Option<Server>,
}

/// The directory a folder session is bound to.
///
/// The root is stored as the user chose it: absolute, with `.` and `..`
/// resolved lexically, but with symlinks left in place. It is native bytes and
/// need not be UTF-8. `panel` is the side panel's saved state: the initial
/// value for a window that attaches to the session, written back as the panel
/// changes (the last write wins).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Folder {
    pub(crate) root: PathBuf,
    pub(crate) panel: FolderPanel,
}

/// Saved side panel state of a folder session.
///
/// `width` is the panel width the user chose, in columns, or 0 for the
/// default; the layout clamps it to the terminal. `expanded` lists expanded
/// folders as root-relative native paths; it is bounded by
/// [`FolderPanel::bound`] so the session record stays within the catalog's
/// record limit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FolderPanel {
    pub(crate) width: u16,
    pub(crate) collapsed: bool,
    pub(crate) show_hidden: bool,
    pub(crate) show_buttons: bool,
    pub(crate) expanded: Vec<PathBuf>,
}

impl Default for FolderPanel {
    /// A fresh panel: default width, open, hidden files and buttons shown.
    fn default() -> Self {
        Self {
            width: 0,
            collapsed: false,
            show_hidden: true,
            show_buttons: true,
            expanded: Vec::new(),
        }
    }
}

impl FolderPanel {
    /// Bytes of expanded paths (each with its 4-byte length) a record may hold.
    ///
    /// With a root of at most a few KiB and a short name, this keeps a folder
    /// session record well inside the 64 KiB record limit.
    pub(crate) const EXPANDED_BUDGET: usize = 48 << 10;

    /// Drop invalid and duplicate expanded paths, then the deepest ones until
    /// the rest fit [`Self::EXPANDED_BUDGET`].
    ///
    /// Valid paths are relative, non-empty and contain only normal
    /// components. Among equally deep paths the longer ones go first, and the
    /// result is sorted so that equal states encode identically.
    pub(crate) fn bound(&mut self) {
        let valid = |path: &PathBuf| {
            !path.as_os_str().is_empty()
                && path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
        };
        self.expanded.retain(valid);
        self.expanded.sort();
        self.expanded.dedup();
        let cost = |path: &PathBuf| path.as_os_str().len() + 4;
        let mut total: usize = self.expanded.iter().map(cost).sum();
        if total > Self::EXPANDED_BUDGET {
            let mut order = std::mem::take(&mut self.expanded);
            // Shallowest first; the tail is dropped.
            order.sort_by_key(|path| (path.components().count(), path.as_os_str().len()));
            while total > Self::EXPANDED_BUDGET {
                let dropped = order.pop().expect("a non-empty list exceeds the budget");
                total -= cost(&dropped);
            }
            order.sort();
            self.expanded = order;
        }
    }
}

/// A stable tab identity with membership authority independent of document content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Tab {
    pub(crate) id: Id,
    pub(crate) session: Id,
    pub(crate) order: u64,
    pub(crate) membership: u64,
    /// Pinned, in a group, or neither. A retained Recovery scratch is always
    /// ungrouped. Changing it leaves `membership` alone.
    pub(crate) placement: Placement,
    pub(crate) kind: TabKind,
    pub(crate) view: Option<SavedView>,
}

/// Persistent membership and the facts required to reopen a tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TabKind {
    Named {
        path: PathBuf,
        diagnostic: String,
        /// Unsaved edits that ede had when it ended.
        kept: Option<Box<Kept>>,
    },
    Scratch {
        content: u64,
        creator: Id,
        object: Id,
        len: u64,
        format: Format,
        recovery: bool,
        diagnostic: String,
    },
    Stream {
        owner: Id,
        source: StreamSource,
        label: String,
        /// What a remote tab needs to come back after a restart; `None` for
        /// Stdin and Follow, and for remote rows written by ede 0.2.4.
        remote: Option<Box<RemoteRow>>,
    },
}

/// Edits to a file that were not saved when ede ended. They are in the profile
/// until they are saved or discarded.
///
/// There are always the file as ede had read or saved it last, and the text with
/// the edits. When a save was under way of which nobody knew yet what had become
/// of it, there is also what that wrote.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Kept {
    pub(crate) texts: KeptIn,
    /// Of all of them.
    pub(crate) format: Format,
    /// What was known about the file.
    pub(crate) noted: Noted,
}

/// Where the texts of kept edits are.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum KeptIn {
    /// Whole in the recovery store. The user had them kept at Quit, because the
    /// server could not be reached.
    Stored {
        base: Stored,
        text: Stored,
        cut: Option<Stored>,
    },
    /// In the working files of an Instance that ended without a Quit.
    Left(Left),
}

/// Edits in the working files of an Instance that has ended (see [`backup`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Left {
    /// The number that they had in the backup list.
    pub(crate) id: Id,
    pub(crate) instance: Id,
    pub(crate) texts: LeftTexts,
    /// When they were backed up, in milliseconds since 1970.
    pub(crate) time: u64,
}

/// A complete text in the recovery store, stored as a scratch's is, and how to
/// tell that it still is what was written.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Stored {
    pub(crate) creator: Id,
    pub(crate) object: Id,
    /// Text bytes, excluding a stored byte-order mark.
    pub(crate) len: u64,
    /// CRC-32 of the whole file.
    pub(crate) check: u32,
}

impl Kept {
    /// The two or three texts that are in the recovery store.
    pub(crate) fn stored(&self) -> impl Iterator<Item = Stored> {
        let texts = match self.texts {
            KeptIn::Stored { base, text, cut } => [Some(base), Some(text), cut],
            KeptIn::Left(_) => [None; 3],
        };
        texts.into_iter().flatten()
    }

    /// Where the edits are when an Instance has left them behind.
    pub(crate) fn left(&self) -> Option<&Left> {
        match &self.texts {
            KeptIn::Left(left) => Some(left),
            KeptIn::Stored { .. } => None,
        }
    }
}

impl TabKind {
    /// A tab of the file `path`, without kept edits.
    pub(crate) fn named(path: PathBuf) -> Self {
        Self::Named {
            path,
            diagnostic: String::new(),
            kept: None,
        }
    }

    /// The edits that were kept for this tab.
    pub(crate) fn kept(&self) -> Option<&Kept> {
        match self {
            Self::Named { kept, .. } => kept.as_deref(),
            _ => None,
        }
    }

    /// Whether this is a Recovery scratch the legacy upgrade kept aside. It is
    /// not shown as a tab until the user restores it.
    pub(crate) fn is_retained(&self) -> bool {
        matches!(self, Self::Scratch { recovery: true, .. })
    }
}

/// The URL of a remote tab and its last good body, if one was saved.
///
/// A remote row whose owner has exited is adopted by the next window that
/// attaches its session when it has a cache, and reaped like other streams
/// when it has none.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteRow {
    /// The URL as requested.
    pub(crate) url: String,
    pub(crate) cache: Option<RemoteCache>,
}

/// A remote tab's last good body: an immutable object in the recovery store
/// plus the response details needed to show it and to check it again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteCache {
    pub(crate) creator: Id,
    pub(crate) object: Id,
    /// Text bytes, excluding a stored byte-order mark.
    pub(crate) len: u64,
    pub(crate) details: RemoteDetails,
}

/// Response details stored with a remote tab's cached body.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RemoteDetails {
    /// Seconds since the Unix epoch when the body was saved.
    pub(crate) saved: u64,
    /// The URL the body came from, after redirects.
    pub(crate) final_url: String,
    pub(crate) content_type: Option<String>,
    /// Validators sent with the first check after a restore.
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
}

/// Largest remote body kept for restore.
pub(crate) const REMOTE_CACHE_LIMIT: u64 = 2 << 30;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StreamSource {
    Stdin,
    Follow,
    /// A read-only HTTP(S) download; like other streams it is owner-scoped.
    Remote,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NamedVersion {
    pub(crate) device: u64,
    pub(crate) inode: u64,
    pub(crate) len: u64,
    pub(crate) modified: (i64, u32),
    pub(crate) changed: (i64, u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Binding {
    Scratch(u64),
    Named(NamedVersion),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SavedView {
    pub(crate) binding: Binding,
    pub(crate) view: View,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Receipt {
    instance: Id,
    request: Id,
    generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Record {
    Session(Session),
    Tab(Tab),
    Group(Group),
    Receipt(Receipt),
}

fn valid_custom_name(name: &str) -> bool {
    let reserved_generated = name.split_once(' ').is_some_and(|(prefix, digits)| {
        UniCase::new(prefix) == UniCase::new("Session")
            && !digits.is_empty()
            && digits.bytes().all(|digit| digit.is_ascii_digit())
    });
    !name.is_empty()
        && name.trim() == name
        && !name.chars().any(char::is_control)
        && UniCase::new(name) != UniCase::new("default")
        && !reserved_generated
}

fn read_magic(path: &Path) -> io::Result<Option<[u8; 8]>> {
    let mut file = match private_open(path, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut magic = [0; 8];
    file.read_exact(&mut magic).map_err(truncated)?;
    Ok(Some(magic))
}

/// The registry lock covers the lease scan and the catalog's single visibility point.
#[cfg(test)]
fn upgrade(options: &Options) -> io::Result<()> {
    let registry = open_registry(options)?;
    let _guard = lock_file(&registry, &Cancellation::default())?;
    upgrade_locked(options)?;
    audit::validate(&options.root.join("catalog")).map(drop)
}

fn open_registry(options: &Options) -> io::Result<File> {
    if !options.root.is_absolute() {
        return Err(invalid("Sessions require an absolute profile directory"));
    }
    private_directory(&options.root)?;
    private_directory(&options.root.join("owners"))?;
    private_directory(&options.root.join("objects"))?;
    private_open(&options.root.join("registry.lock"), true)
}

/// Make sure that there is a session catalog: a new one, or the one that a
/// legacy catalog becomes. Whether one that was there can be read is not
/// checked.
fn upgrade_locked(options: &Options) -> io::Result<()> {
    let path = options.root.join("catalog");
    match read_magic(&path)?.as_ref() {
        Some(MAGIC | journal::MAGIC) => Ok(()),
        Some(LEGACY_MAGIC) => {
            exclude_legacy_writers(&options.root)?;
            migrate(options, &path)
        }
        None => {
            exclude_legacy_writers(&options.root)?;
            let session = default_session(Id::fresh()?, None, 1);
            publish(options, 1, [Ok(Record::Session(session))])?.confirmed()
        }
        _ => Err(invalid(
            "Unsupported recovery catalog; existing data retained",
        )),
    }
}

fn exclude_legacy_writers(root: &Path) -> io::Result<()> {
    // Legacy startup creates and locks this inode before releasing registry.lock.
    // Inspect even leases with no matching catalog row.
    for entry in fs::read_dir(root.join("owners"))? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .filter(|name| name.len() == 32)
            .and_then(|name| u128::from_str_radix(name, 16).ok())
            .is_none_or(|id| id == 0)
        {
            return Err(invalid("Invalid legacy owner lease name"));
        }
        let lease = private_open(&entry.path(), false)?;
        if !try_lock(&lease)? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Quit all older Ede instances before upgrading this profile",
            ));
        }
        unlock(&lease);
    }
    Ok(())
}

fn default_session(id: Id, focus: Option<Id>, generation: u64) -> Session {
    Session {
        id,
        ordinal: 0,
        created: generation,
        name: None,
        membership: generation,
        focus,
        folder: None,
        server: None,
    }
}

fn migrate(options: &Options, path: &Path) -> io::Result<()> {
    let generation = next_generation(audit::validate_legacy(path)?)?;
    let id = loop {
        let id = Id::fresh()?;
        if !LegacyCatalog::open(path)?.try_fold(false, |found, entry| {
            Ok::<_, io::Error>(found || entry?.id == id)
        })? {
            break id;
        }
    };
    // The legacy format chooses the newest group, then ascending order/ID.
    // Keep the newest eligible focus; attachment falls back when none survives.
    let mut focus = None;
    for entry in LegacyOrder::new(path) {
        let entry = entry?;
        if !legacy_diagnostic(options, &entry).is_empty() {
            continue;
        }
        if entry.view.active {
            focus = Some(entry.id);
            break;
        }
    }
    let records = LegacyOrder::new(path).zip(0u64..).map(|(entry, order)| {
        let entry = entry?;
        let diagnostic = legacy_diagnostic(options, &entry);
        let recovery = !diagnostic.is_empty();
        Ok(Record::Tab(Tab {
            id: entry.id,
            session: id,
            order,
            membership: generation,
            placement: Placement::Ungrouped,
            kind: TabKind::Scratch {
                content: generation,
                creator: entry.creator,
                object: entry.object,
                len: entry.len,
                format: entry.format,
                recovery,
                diagnostic,
            },
            view: Some(SavedView {
                binding: Binding::Scratch(generation),
                view: View {
                    order: 0,
                    active: false,
                    ..entry.view
                },
            }),
        }))
    });
    publish(
        options,
        generation,
        std::iter::once(Ok(Record::Session(default_session(id, focus, generation)))).chain(records),
    )?
    .confirmed()
}

fn legacy_diagnostic(options: &Options, entry: &Entry) -> String {
    let diagnostic = std::str::from_utf8(&entry.restore_error)
        .expect("validated legacy diagnostic")
        .trim_end_matches('\0');
    if !diagnostic.is_empty() {
        return diagnostic.to_owned();
    }
    let path = options.object_path(entry.creator, entry.object);
    let metadata = (|| {
        let mut object = private_open(&path, false)?;
        let len = object.metadata()?.len();
        if entry.len.checked_add(if entry.format.bom { 3 } else { 0 }) != Some(len) {
            return Err(invalid("Scratch object length changed"));
        }
        if entry.format.bom {
            let mut prefix = [0; 3];
            object.read_exact(&mut prefix)?;
            if prefix != [0xef, 0xbb, 0xbf] {
                return Err(invalid("Scratch object BOM changed"));
            }
        }
        Ok(())
    })();
    match metadata {
        Ok(()) => String::new(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => "Scratch object is missing".into(),
        Err(error) => format!("Cannot open scratch object: {error}"),
    }
}

fn next_generation(generation: u64) -> io::Result<u64> {
    generation
        .checked_add(1)
        .ok_or_else(|| invalid("Session catalog generation overflow"))
}

/// Read legacy rows in restoration order with a single bounded page of entries.
struct LegacyOrder<'a> {
    path: &'a Path,
    group: Option<(u64, Id)>,
    after: Option<(u64, Id)>,
    page: std::vec::IntoIter<Entry>,
    done: bool,
}

impl<'a> LegacyOrder<'a> {
    fn new(path: &'a Path) -> Self {
        Self {
            path,
            group: None,
            after: None,
            page: Vec::new().into_iter(),
            done: false,
        }
    }

    fn group(&self) -> io::Result<Option<(u64, Id)>> {
        let mut selected = None;
        for entry in LegacyCatalog::open(self.path)? {
            let entry = entry?;
            let key = (entry.group, entry.owner);
            if !entry.retired
                && self.group.is_none_or(|group| key < group)
                && selected.is_none_or(|previous| previous < key)
            {
                selected = Some(key);
            }
        }
        Ok(selected)
    }

    fn page(&self) -> io::Result<Vec<Entry>> {
        let mut page = Vec::with_capacity(PAGE_ENTRIES);
        for entry in LegacyCatalog::open(self.path)? {
            let entry = entry?;
            let key = (entry.view.order, entry.id);
            if entry.retired
                || self.group != Some((entry.group, entry.owner))
                || self.after.is_some_and(|after| key <= after)
            {
                continue;
            }
            let index = page.partition_point(|row: &Entry| (row.view.order, row.id) < key);
            if index < PAGE_ENTRIES {
                if page.len() == PAGE_ENTRIES {
                    page.pop();
                }
                page.insert(index, entry);
            }
        }
        Ok(page)
    }

    fn advance(&mut self) -> io::Result<Option<Entry>> {
        if let Some(row) = self.page.next() {
            return Ok(Some(row));
        }
        if self.group.is_some() && self.after.is_some() {
            let mut page = self.page()?;
            if let Some(last) = page.last() {
                self.after = Some((last.view.order, last.id));
                self.page = std::mem::take(&mut page).into_iter();
                return Ok(self.page.next());
            }
        }
        self.group = self.group()?;
        self.after = None;
        if self.group.is_none() {
            return Ok(None);
        }
        let page = self.page()?;
        self.after = page.last().map(|entry| (entry.view.order, entry.id));
        self.page = page.into_iter();
        Ok(self.page.next())
    }
}

impl Iterator for LegacyOrder<'_> {
    type Item = io::Result<Entry>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.advance() {
            Ok(Some(entry)) => Some(Ok(entry)),
            result => {
                self.done = true;
                result.transpose()
            }
        }
    }
}

/// How a catalog file is written.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Form {
    /// As ede 0.2 to 0.4 read and write it, for the time that no ede runs.
    AtRest,
    /// With room for changes at the end, for the time that one does. Older
    /// versions refuse it.
    Journal,
}

/// A catalog that was just written.
struct Written {
    file: File,
    length: u64,
    publication: Publication,
}

/// Publish a complete catalog at rest, when no Instance has a copy of the one
/// it replaces.
fn publish(
    options: &Options,
    generation: u64,
    records: impl IntoIterator<Item = io::Result<Record>>,
) -> io::Result<Publication> {
    options.reserve(&File::open(&options.root)?, 128 << 10)?;
    let written = write_catalog(options, Form::AtRest, generation, records)?;
    Ok(written.publication)
}

/// Write one complete validated generation. Only the rename changes visibility.
fn write_catalog(
    options: &Options,
    form: Form,
    generation: u64,
    records: impl IntoIterator<Item = io::Result<Record>>,
) -> io::Result<Written> {
    let mut staging = tempfile::Builder::new()
        .prefix("sessions-catalog-stage-")
        .tempfile_in(&options.root)?;
    let mut output = BufWriter::with_capacity(64 << 10, staging.as_file_mut());
    match form {
        Form::AtRest => codec::write_header(&mut output, generation)?,
        Form::Journal => output.write_all(&[0; journal::HEADER_BYTES])?,
    }
    let mut count = 0u64;
    for record in records {
        codec::write_record(&mut output, record?)?;
        count = count
            .checked_add(1)
            .ok_or_else(|| invalid("Session catalog count overflow"))?;
    }
    let length = output.stream_position()?;
    output.flush()?;
    drop(output);
    // The header is complete only now that everything has been written.
    match form {
        Form::AtRest => {
            staging.as_file_mut().seek(SeekFrom::Start(16))?;
            staging.write_all(&count.to_le_bytes())?;
        }
        Form::Journal => {
            let bytes = length - journal::HEADER_BYTES as u64;
            staging.as_file_mut().seek(SeekFrom::Start(0))?;
            staging.write_all(&journal::header(generation, count, bytes))?;
        }
    }
    audit::validate(staging.path())?;
    staging.as_file().sync_all()?;
    options.check(IoPoint::Publish)?;
    let file = staging
        .persist(options.root.join("catalog"))
        .map_err(|error| error.error)?;
    let publication = match synchronize(options) {
        Ok(()) => Publication::Confirmed,
        Err(error) => Publication::Uncertain(error),
    };
    Ok(Written {
        file,
        length,
        publication,
    })
}

fn synchronize(options: &Options) -> io::Result<()> {
    options.check(IoPoint::DirectorySync)?;
    File::open(&options.root)?.sync_all()
}

enum Publication {
    Confirmed,
    Uncertain(io::Error),
}

impl Publication {
    fn confirmed(self) -> io::Result<()> {
        match self {
            Self::Confirmed => Ok(()),
            Self::Uncertain(error) => Err(error),
        }
    }
}

/// The records in a catalog file, whichever form it has, for tests.
#[cfg(test)]
struct Reader {
    generation: u64,
    rows: std::vec::IntoIter<Record>,
}

#[cfg(test)]
impl Reader {
    fn open(path: &Path) -> io::Result<Self> {
        let image = image::Image::read(path)?;
        let rows: Vec<_> = image.records().iter().cloned().collect();
        Ok(Self {
            generation: image.generation(),
            rows: rows.into_iter(),
        })
    }
}

#[cfg(test)]
impl Iterator for Reader {
    type Item = io::Result<Record>;

    fn next(&mut self) -> Option<Self::Item> {
        self.rows.next().map(Ok)
    }
}

/// Place a scratch in Recovery, as an overflow or unloadable row would be.
#[cfg(test)]
pub(crate) fn retain_for_test(options: &Options, id: Id, diagnostic: &str) {
    let registry = open_registry(options).unwrap();
    let _guard = lock_file(&registry, &Cancellation::default()).unwrap();
    let path = options.root.join("catalog");
    let generation = Reader::open(&path).unwrap().generation + 1;
    let rows: Vec<_> = Reader::open(&path)
        .unwrap()
        .map(|row| {
            let mut row = row.unwrap();
            if let Record::Tab(tab) = &mut row
                && tab.id == id
                && let TabKind::Scratch {
                    recovery,
                    diagnostic: text,
                    ..
                } = &mut tab.kind
            {
                *recovery = true;
                *text = diagnostic.into();
            }
            Ok(row)
        })
        .collect();
    publish(options, generation, rows)
        .unwrap()
        .confirmed()
        .unwrap();
}

#[cfg(test)]
mod tests;
