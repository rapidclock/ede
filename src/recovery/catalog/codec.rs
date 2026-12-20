//! Bounded framing for the session catalog. All fields use little-endian encoding.

use super::{
    Binding, Folder, FolderPanel, NamedVersion, Receipt, Record, RemoteCache, RemoteDetails,
    RemoteRow, SavedView, Session, StreamSource, Tab, TabKind,
};
use crate::document::{Format, Newline};
use crate::recovery::{Id, View, invalid, private_open};
use std::{
    fs::File,
    io::{self, BufReader, Read, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

pub(super) const MAGIC: &[u8; 8] = b"EDECAT02";
const HEADER_BYTES: u64 = 24;
const MAX_RECORD_BYTES: usize = 64 << 10;
/// Layout of a folder session record (kind 4); bump when fields are added.
///
/// Layout 1 (`0.3.0-stage1`) holds the root only. Layout 2 adds the side
/// panel state after it. Both are read; layout 2 is written.
const FOLDER_LAYOUT: u8 = 2;

/// The error for a catalog that ends before its header or a record does, or
/// whose record length runs past its end (damage to the length looks the same).
///
/// Only a whole, synchronized catalog is ever renamed into place, so a short
/// one is damage, not a write in progress. It is refused and left as it is.
pub(super) fn truncated(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        invalid("Recovery catalog is damaged or truncated; existing data retained")
    } else {
        error
    }
}

/// A reader retains the open catalog inode and allocates at most one record payload.
pub(super) struct Reader {
    input: BufReader<File>,
    pub(super) generation: u64,
    remaining: u64,
    bytes_remaining: u64,
}

impl Reader {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let file = private_open(path, false)?;
        let length = file.metadata()?.len();
        let mut input = BufReader::with_capacity(64 << 10, file);
        let mut header = [0; HEADER_BYTES as usize];
        input.read_exact(&mut header).map_err(truncated)?;
        if &header[..8] != MAGIC {
            return Err(invalid("Unsupported session catalog"));
        }
        let generation = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let remaining = u64::from_le_bytes(header[16..24].try_into().unwrap());
        let bytes_remaining = length - HEADER_BYTES;
        if generation == 0 || remaining == 0 || remaining > bytes_remaining / 5 {
            return Err(invalid("Invalid session catalog header"));
        }
        Ok(Self {
            input,
            generation,
            remaining,
            bytes_remaining,
        })
    }

    fn record(&mut self) -> io::Result<Record> {
        let length = read_u32(&mut self.input).map_err(truncated)? as usize;
        if !(1..=MAX_RECORD_BYTES).contains(&length) {
            return Err(invalid("Invalid session record length"));
        }
        if length as u64 + 4 > self.bytes_remaining {
            return Err(truncated(io::ErrorKind::UnexpectedEof.into()));
        }
        self.bytes_remaining -= length as u64 + 4;
        let mut buffer = vec![0; length];
        self.input.read_exact(&mut buffer).map_err(truncated)?;
        decode(&buffer).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                invalid("Invalid session record")
            } else {
                error
            }
        })
    }
}

impl Iterator for Reader {
    type Item = io::Result<Record>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return (std::mem::take(&mut self.bytes_remaining) != 0)
                .then(|| Err(invalid("Trailing session catalog bytes")));
        }
        self.remaining -= 1;
        let record = self.record();
        if record.is_err() {
            self.remaining = 0;
            self.bytes_remaining = 0;
        }
        Some(record)
    }
}

pub(super) fn write_header(output: &mut impl Write, generation: u64) -> io::Result<()> {
    output.write_all(MAGIC)?;
    output.write_all(&generation.to_le_bytes())?;
    output.write_all(&0u64.to_le_bytes())
}

pub(super) fn write_record(output: &mut impl Write, record: Record) -> io::Result<()> {
    let mut bytes = Encoder(Vec::new());
    match record {
        Record::Session(session) => {
            // Ordinary sessions keep kind 1 so 0.2.x can still read a profile
            // without folder sessions. Kind 4 (introduced in 0.3.0) adds a
            // layout version and the folder fields after the common ones.
            bytes.byte(if session.folder.is_some() { 4 } else { 1 });
            if session.folder.is_some() {
                bytes.byte(FOLDER_LAYOUT);
            }
            bytes.id(session.id);
            bytes.word(session.ordinal);
            bytes.word(session.created);
            bytes.optional(session.name, |bytes, name| bytes.string(name))?;
            bytes.word(session.membership);
            bytes.id(session.focus.unwrap_or_default());
            if let Some(folder) = session.folder {
                bytes.bytes(folder.root.as_os_str().as_bytes())?;
                let mut panel = folder.panel;
                panel.bound();
                bytes.word(u64::from(panel.width));
                bytes.flag(panel.collapsed);
                bytes.flag(panel.show_hidden);
                bytes.flag(panel.show_buttons);
                bytes.word(panel.expanded.len() as u64);
                for path in panel.expanded {
                    bytes.bytes(path.as_os_str().as_bytes())?;
                }
            }
        }
        Record::Tab(tab) => {
            bytes.byte(2);
            bytes.id(tab.id);
            bytes.id(tab.session);
            bytes.word(tab.order);
            bytes.word(tab.membership);
            match tab.kind {
                TabKind::Named { path, diagnostic } => {
                    bytes.byte(1);
                    bytes.bytes(path.as_os_str().as_bytes())?;
                    bytes.string(diagnostic)?;
                }
                TabKind::Scratch {
                    content,
                    creator,
                    object,
                    len,
                    format,
                    recovery,
                    diagnostic,
                } => {
                    bytes.byte(2);
                    bytes.word(content);
                    bytes.id(creator);
                    bytes.id(object);
                    bytes.word(len);
                    bytes.flag(format.bom);
                    bytes.flag(format.newline == Newline::CrLf);
                    bytes.flag(recovery);
                    bytes.string(diagnostic)?;
                }
                TabKind::Stream {
                    owner,
                    label,
                    remote: Some(remote),
                    ..
                } => {
                    // Introduced in 0.2.5; 0.2.4 remote rows use kind 3.
                    bytes.byte(4);
                    bytes.id(owner);
                    bytes.string(label)?;
                    let RemoteRow { url, cache } = *remote;
                    bytes.string(url)?;
                    bytes.optional(cache, |bytes, cache| {
                        bytes.id(cache.creator);
                        bytes.id(cache.object);
                        bytes.word(cache.len);
                        let details = cache.details;
                        bytes.word(details.saved);
                        bytes.string(details.final_url)?;
                        for text in [details.content_type, details.etag, details.last_modified] {
                            bytes.optional(text, Encoder::string)?;
                        }
                        Ok(())
                    })?;
                }
                TabKind::Stream {
                    owner,
                    source,
                    label,
                    remote: None,
                } => {
                    bytes.byte(3);
                    bytes.id(owner);
                    bytes.byte(match source {
                        StreamSource::Stdin => 1,
                        StreamSource::Follow => 2,
                        StreamSource::Remote => 3,
                    });
                    bytes.string(label)?;
                }
            }
            bytes.optional(tab.view, Encoder::view)?;
        }
        Record::Receipt(receipt) => {
            bytes.byte(3);
            bytes.id(receipt.instance);
            bytes.id(receipt.request);
            bytes.word(receipt.generation);
        }
    }
    if bytes.0.len() > MAX_RECORD_BYTES {
        return Err(invalid("Session record exceeds storage limit"));
    }
    output.write_all(&(bytes.0.len() as u32).to_le_bytes())?;
    output.write_all(&bytes.0)
}

fn decode(mut data: &[u8]) -> io::Result<Record> {
    let record = match data.byte()? {
        kind @ (1 | 4) => {
            let layout = if kind == 4 { data.byte()? } else { 0 };
            if kind == 4 && !(1..=FOLDER_LAYOUT).contains(&layout) {
                return Err(invalid("Unknown folder session layout"));
            }
            let mut session = Session {
                id: data.id()?,
                ordinal: data.word()?,
                created: data.word()?,
                name: data.optional(Decoder::string)?,
                membership: data.word()?,
                focus: data.optional_id()?,
                folder: None,
            };
            if kind == 4 {
                let root = PathBuf::from(std::ffi::OsString::from_vec(data.field()?.to_vec()));
                if !root.is_absolute() || session.ordinal == 0 {
                    return Err(invalid("Invalid folder session"));
                }
                let panel = if layout >= 2 {
                    decode_panel(&mut data)?
                } else {
                    FolderPanel::default()
                };
                session.folder = Some(Folder { root, panel });
            }
            Record::Session(session)
        }
        2 => {
            let id = data.id()?;
            let session = data.id()?;
            let order = data.word()?;
            let membership = data.word()?;
            let kind = match data.byte()? {
                1 => TabKind::Named {
                    path: std::ffi::OsString::from_vec(data.field()?.to_vec()).into(),
                    diagnostic: data.string()?,
                },
                2 => TabKind::Scratch {
                    content: data.word()?,
                    creator: data.id()?,
                    object: data.id()?,
                    len: data.word()?,
                    format: Format {
                        bom: data.flag()?,
                        newline: if data.flag()? {
                            Newline::CrLf
                        } else {
                            Newline::Lf
                        },
                    },
                    recovery: data.flag()?,
                    diagnostic: data.string()?,
                },
                3 => TabKind::Stream {
                    owner: data.id()?,
                    source: match data.byte()? {
                        1 => StreamSource::Stdin,
                        2 => StreamSource::Follow,
                        3 => StreamSource::Remote,
                        _ => return Err(invalid("Unknown session stream source")),
                    },
                    label: data.string()?,
                    remote: None,
                },
                4 => TabKind::Stream {
                    owner: data.id()?,
                    source: StreamSource::Remote,
                    label: data.string()?,
                    remote: Some(Box::new(RemoteRow {
                        url: data.string()?,
                        cache: data.optional(|data| {
                            Ok(RemoteCache {
                                creator: data.id()?,
                                object: data.id()?,
                                len: data.word()?,
                                details: RemoteDetails {
                                    saved: data.word()?,
                                    final_url: data.string()?,
                                    content_type: data.optional(Decoder::string)?,
                                    etag: data.optional(Decoder::string)?,
                                    last_modified: data.optional(Decoder::string)?,
                                },
                            })
                        })?,
                    })),
                },
                _ => return Err(invalid("Unknown session tab kind")),
            };
            Record::Tab(Tab {
                id,
                session,
                order,
                membership,
                kind,
                view: data.optional(Decoder::view)?,
            })
        }
        3 => Record::Receipt(Receipt {
            instance: data.id()?,
            request: data.id()?,
            generation: data.word()?,
        }),
        _ => return Err(invalid("Unknown session record kind")),
    };
    if !data.is_empty() {
        return Err(invalid("Trailing bytes in session record"));
    }
    Ok(record)
}

fn read_u32(reader: &mut impl Read) -> io::Result<u32> {
    let mut value = [0; 4];
    reader.read_exact(&mut value)?;
    Ok(u32::from_le_bytes(value))
}

struct Encoder(Vec<u8>);

impl Encoder {
    fn byte(&mut self, value: u8) {
        self.0.push(value);
    }

    fn flag(&mut self, value: bool) {
        self.byte(u8::from(value));
    }

    fn word(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn id(&mut self, value: Id) {
        self.0.extend_from_slice(&value.0.to_le_bytes());
    }

    fn bytes(&mut self, value: &[u8]) -> io::Result<()> {
        if value.len() > MAX_RECORD_BYTES {
            return Err(invalid("Session metadata field exceeds storage limit"));
        }
        self.0
            .extend_from_slice(&(value.len() as u32).to_le_bytes());
        self.0.extend_from_slice(value);
        Ok(())
    }

    fn string(&mut self, value: String) -> io::Result<()> {
        self.bytes(value.as_bytes())
    }

    fn optional<T>(
        &mut self,
        value: Option<T>,
        write: impl FnOnce(&mut Self, T) -> io::Result<()>,
    ) -> io::Result<()> {
        self.flag(value.is_some());
        if let Some(value) = value {
            write(self, value)?;
        }
        Ok(())
    }

    fn view(&mut self, saved: SavedView) -> io::Result<()> {
        match saved.binding {
            Binding::Scratch(content) => {
                self.byte(1);
                self.word(content);
            }
            Binding::Named(version) => {
                self.byte(2);
                self.word(version.device);
                self.word(version.inode);
                self.word(version.len);
                for time in [version.modified, version.changed] {
                    self.word(time.0 as u64);
                    self.word(u64::from(time.1));
                }
            }
        }
        let View {
            caret,
            anchor,
            top,
            left,
            preferred,
            ..
        } = saved.view;
        for value in [caret, anchor, top, left] {
            self.word(value);
        }
        self.optional(preferred, |bytes, column| {
            bytes.word(column);
            Ok(())
        })
    }
}

/// Read the side panel fields of a layout 2 folder session record.
fn decode_panel(data: &mut &[u8]) -> io::Result<FolderPanel> {
    let width = u16::try_from(data.word()?).map_err(|_| invalid("Invalid folder panel width"))?;
    let collapsed = data.flag()?;
    let show_hidden = data.flag()?;
    let show_buttons = data.flag()?;
    let count = data.word()?;
    // Each path costs at least its 4-byte length, so a count beyond the
    // record's remaining bytes is corrupt; this also bounds the allocation.
    if count > data.len() as u64 / 4 {
        return Err(invalid("Invalid folder panel"));
    }
    let mut expanded = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let path = PathBuf::from(std::ffi::OsString::from_vec(data.field()?.to_vec()));
        if path.as_os_str().is_empty() || path.is_absolute() {
            return Err(invalid("Invalid folder panel"));
        }
        expanded.push(path);
    }
    Ok(FolderPanel {
        width,
        collapsed,
        show_hidden,
        show_buttons,
        expanded,
    })
}

/// A decoder consumes a single bounded record and never reads into the next record.
trait Decoder {
    fn byte(&mut self) -> io::Result<u8>;
    fn word(&mut self) -> io::Result<u64>;
    fn optional_id(&mut self) -> io::Result<Option<Id>>;
    fn field(&mut self) -> io::Result<&[u8]>;

    fn flag(&mut self) -> io::Result<bool> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid("Invalid session metadata flag")),
        }
    }

    fn id(&mut self) -> io::Result<Id> {
        self.optional_id()?
            .ok_or_else(|| invalid("Missing session metadata identity"))
    }

    fn string(&mut self) -> io::Result<String> {
        std::str::from_utf8(self.field()?)
            .map(str::to_owned)
            .map_err(|_| invalid("Invalid session metadata text"))
    }

    fn optional<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        if self.flag()? {
            read(self).map(Some)
        } else {
            Ok(None)
        }
    }

    fn timestamp(&mut self) -> io::Result<(i64, u32)> {
        let seconds = self.word()? as i64;
        let nanos = self.word()?;
        if nanos >= 1_000_000_000 {
            return Err(invalid("Invalid saved file timestamp"));
        }
        Ok((seconds, nanos as u32))
    }

    fn view(&mut self) -> io::Result<SavedView>
    where
        Self: Sized,
    {
        let binding = match self.byte()? {
            1 => Binding::Scratch(self.word()?),
            2 => Binding::Named(NamedVersion {
                device: self.word()?,
                inode: self.word()?,
                len: self.word()?,
                modified: self.timestamp()?,
                changed: self.timestamp()?,
            }),
            _ => return Err(invalid("Unknown saved view binding")),
        };
        Ok(SavedView {
            binding,
            view: View {
                caret: self.word()?,
                anchor: self.word()?,
                top: self.word()?,
                left: self.word()?,
                preferred: self.optional(Decoder::word)?,
                ..View::default()
            },
        })
    }
}

impl Decoder for &[u8] {
    fn byte(&mut self) -> io::Result<u8> {
        let mut bytes = [0];
        self.read_exact(&mut bytes)?;
        Ok(bytes[0])
    }

    fn word(&mut self) -> io::Result<u64> {
        let mut bytes = [0; 8];
        self.read_exact(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn optional_id(&mut self) -> io::Result<Option<Id>> {
        let mut bytes = [0; 16];
        self.read_exact(&mut bytes)?;
        let value = u128::from_le_bytes(bytes);
        Ok((value != 0).then_some(Id(value)))
    }

    fn field(&mut self) -> io::Result<&[u8]> {
        let length = read_u32(self)? as usize;
        let (value, remaining) = self
            .split_at_checked(length)
            .ok_or_else(|| invalid("Truncated session metadata field"))?;
        *self = remaining;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(kind: TabKind) -> (Vec<u8>, TabKind) {
        let tab = Tab {
            id: Id(1),
            session: Id(2),
            order: 3,
            membership: 4,
            kind,
            view: None,
        };
        let mut output = Vec::new();
        write_record(&mut output, Record::Tab(tab)).unwrap();
        let Record::Tab(decoded) = decode(&output[4..]).unwrap() else {
            panic!("a tab record");
        };
        (output, decoded.kind)
    }

    /// Remote rows with a URL and cache use kind 4 and survive a round
    /// trip; 0.2.4 remote rows keep kind 3 and decode without one.
    #[test]
    fn remote_rows_round_trip_and_0_2_4_rows_still_decode() {
        let cached = TabKind::Stream {
            owner: Id(9),
            source: StreamSource::Remote,
            label: "feed.txt".into(),
            remote: Some(Box::new(RemoteRow {
                url: "https://example.com/feed.txt".into(),
                cache: Some(RemoteCache {
                    creator: Id(9),
                    object: Id(10),
                    len: 19,
                    details: RemoteDetails {
                        saved: 1_765_000_000,
                        final_url: "https://cdn.example.com/feed.txt".into(),
                        content_type: Some("text/plain".into()),
                        etag: Some("\"1\"".into()),
                        last_modified: None,
                    },
                }),
            })),
        };
        let (bytes, decoded) = round_trip(cached.clone());
        assert_eq!(bytes[4 + 1 + 16 + 16 + 8 + 8], 4, "kind 4");
        assert_eq!(decoded, cached);

        let uncached = TabKind::Stream {
            owner: Id(9),
            source: StreamSource::Remote,
            label: "feed.txt".into(),
            remote: Some(Box::new(RemoteRow {
                url: "https://example.com/feed.txt".into(),
                cache: None,
            })),
        };
        assert_eq!(round_trip(uncached.clone()).1, uncached);

        let legacy = TabKind::Stream {
            owner: Id(9),
            source: StreamSource::Remote,
            label: "feed.txt".into(),
            remote: None,
        };
        let (bytes, decoded) = round_trip(legacy.clone());
        assert_eq!(bytes[4 + 1 + 16 + 16 + 8 + 8], 3, "0.2.4 layout");
        assert_eq!(decoded, legacy);
    }
    fn session(folder: Option<Folder>) -> Session {
        Session {
            id: Id(1),
            ordinal: 2,
            created: 3,
            name: Some("src (2)".into()),
            membership: 4,
            focus: Some(Id(5)),
            folder,
        }
    }

    fn encode(session: Session) -> Vec<u8> {
        let mut output = Vec::new();
        write_record(&mut output, Record::Session(session)).unwrap();
        output
    }

    /// Ordinary sessions keep the 0.2.x layout. Folder sessions use record
    /// kind 4 with a layout byte and keep a non-UTF-8 root byte for byte.
    #[test]
    fn folder_sessions_round_trip_and_ordinary_sessions_keep_kind_1() {
        let plain = session(None);
        let bytes = encode(plain.clone());
        assert_eq!(bytes[4], 1);
        assert_eq!(decode(&bytes[4..]).unwrap(), Record::Session(plain));

        let root = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/caf\xe9".to_vec()));
        let folder = session(Some(Folder {
            root,
            panel: FolderPanel::default(),
        }));
        let bytes = encode(folder.clone());
        assert_eq!(bytes[4..6], [4, FOLDER_LAYOUT]);
        assert_eq!(decode(&bytes[4..]).unwrap(), Record::Session(folder));
    }

    /// Layout 2 keeps the panel state, including non-UTF-8 expanded paths.
    /// A stage 1 record (layout 1, root only) still reads, with a default
    /// panel.
    #[test]
    fn folder_panels_round_trip_and_layout_1_records_still_decode() {
        let panel = FolderPanel {
            width: 41,
            collapsed: true,
            show_hidden: false,
            show_buttons: false,
            expanded: vec![
                "a".into(),
                "a/b".into(),
                PathBuf::from(std::ffi::OsString::from_vec(b"caf\xe9".to_vec())),
            ],
        };
        let folder = session(Some(Folder {
            root: "/tmp/src".into(),
            panel,
        }));
        let bytes = encode(folder.clone());
        assert_eq!(decode(&bytes[4..]).unwrap(), Record::Session(folder));

        // A stage 1 record: kind 4, layout 1, common fields, root.
        let ordinary = encode(session(None));
        let mut stage1 = vec![4, 1];
        stage1.extend_from_slice(&ordinary[5..]);
        stage1.extend_from_slice(&8u32.to_le_bytes());
        stage1.extend_from_slice(b"/tmp/src");
        let Record::Session(decoded) = decode(&stage1).unwrap() else {
            panic!("a session record");
        };
        assert_eq!(
            decoded.folder,
            Some(Folder {
                root: "/tmp/src".into(),
                panel: FolderPanel::default(),
            })
        );
    }

    /// The expanded list never pushes a record over the limit: the deepest
    /// entries are dropped first, and invalid entries are never written.
    #[test]
    fn expanded_folders_are_bounded_deepest_first() {
        let mut expanded = vec![PathBuf::from("../escape"), PathBuf::from("/abs")];
        let mut path = PathBuf::new();
        for depth in 0..2000 {
            path.push(format!("folder-with-a-long-name-{depth:04}"));
            expanded.push(path.clone());
        }
        let folder = session(Some(Folder {
            root: "/tmp/src".into(),
            panel: FolderPanel {
                expanded,
                ..FolderPanel::default()
            },
        }));
        let bytes = encode(folder);
        assert!(bytes.len() <= MAX_RECORD_BYTES + 4);
        let Record::Session(decoded) = decode(&bytes[4..]).unwrap() else {
            panic!("a session record");
        };
        let kept = decoded.folder.unwrap().panel.expanded;
        assert!(!kept.is_empty() && kept.len() < 2000);
        // The kept entries are exactly the shallowest ones.
        let deepest = kept.iter().map(|p| p.components().count()).max().unwrap();
        assert_eq!(kept.len(), deepest);
        assert!(kept.iter().all(|p| p.is_relative() && !p.starts_with("..")));
    }

    #[test]
    fn invalid_folder_sessions_are_rejected() {
        let relative = encode(session(Some(Folder {
            root: "relative".into(),
            ..Folder::default()
        })));
        assert!(decode(&relative[4..]).is_err());
        let mut default = session(Some(Folder {
            root: "/tmp".into(),
            ..Folder::default()
        }));
        default.ordinal = 0;
        assert!(decode(&encode(default)[4..]).is_err());
        let mut future = encode(session(Some(Folder {
            root: "/tmp".into(),
            ..Folder::default()
        })));
        future[5] = FOLDER_LAYOUT + 1;
        assert!(decode(&future[4..]).is_err());
        // An expanded count beyond the remaining bytes is corrupt.
        let mut huge = encode(session(Some(Folder {
            root: "/tmp".into(),
            ..Folder::default()
        })));
        let count = huge.len() - 8;
        huge[count..].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(decode(&huge[4..]).is_err());
        // An absolute expanded path is corrupt.
        let mut absolute = encode(session(Some(Folder {
            root: "/tmp".into(),
            panel: FolderPanel {
                expanded: vec!["x".into()],
                ..FolderPanel::default()
            },
        })));
        let last = absolute.len() - 1;
        absolute[last] = b'/';
        assert!(decode(&absolute[4..]).is_err());
    }
}
