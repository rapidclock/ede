//! Bounded framing for the session catalog. All fields use little-endian encoding.
//!
//! This is the format at rest, which ede 0.2 to 0.4 read and write, and the
//! records of both formats. What a catalog has more of while ede runs is in
//! [`journal`].

use super::{
    Binding, Folder, FolderPanel, Group, Kept, KeptIn, Left, NamedVersion, Placement, Receipt,
    Record, RemoteCache, RemoteDetails, RemoteRow, SavedView, Session, Stored, StreamSource, Tab,
    TabKind, journal,
};
use crate::document::{Format, LeftText, LeftTexts, Newline, Noted};
use crate::recovery::{Id, View, invalid};
use crate::ssh::address::{Kind, Server};
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};

pub(super) const MAGIC: &[u8; 8] = b"EDECAT02";
pub(super) const HEADER_BYTES: u64 = 24;
const MAX_RECORD_BYTES: usize = 64 << 10;
/// Layout of a folder session record (kind 4); bump when fields are added.
///
/// Layout 1 (`0.3.0-stage1`) holds the root only. Layout 2 adds the side
/// panel state after it. Both are read; layout 2 is written.
const FOLDER_LAYOUT: u8 = 2;
/// Layout of a group record (kind 5) and of a placed tab record (kind 6),
/// both introduced in 0.4.0. Older versions refuse a catalog that has either,
/// so they are written only for a session that uses pins or groups.
const GROUP_LAYOUT: u8 = 1;
const PLACED_LAYOUT: u8 = 1;
/// Layout of the record of a session on a server (kind 7), introduced in 0.5.0.
/// Older versions refuse a catalog that has one.
const SERVER_LAYOUT: u8 = 1;
/// Layout of the record of a folder session on a server (kind 8), introduced in
/// 0.5.0: the fields of kind 4 as its layout 2 writes them, then those of kind
/// 7. Older versions refuse a catalog that has one.
const SERVER_FOLDER_LAYOUT: u8 = 1;

/// The error for a catalog that ends too early, or whose bytes are not what was
/// written. It is refused and left as it is: only a whole, synchronized base
/// is ever renamed into place, and a change that was cut off while it was
/// appended is told apart from damage (see [`image`](super::image)).
pub(super) fn damaged() -> io::Error {
    invalid("Recovery catalog is damaged or truncated; existing data retained")
}

/// Turn the end of the file into [`damaged`].
pub(super) fn truncated(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        damaged()
    } else {
        error
    }
}

/// Reads the base of a catalog, record by record. At rest that is all there
/// is. It allocates at most one record payload.
pub(super) struct BaseReader<'a> {
    input: BufReader<&'a File>,
    /// Whether the file has the format of ede 0.2 to 0.4.
    pub(super) at_rest: bool,
    pub(super) generation: u64,
    /// Where the base ends.
    pub(super) end: u64,
    remaining: u64,
    bytes_remaining: u64,
}

impl<'a> BaseReader<'a> {
    pub(super) fn open(mut file: &'a File) -> io::Result<Self> {
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(0))?;
        let mut input = BufReader::with_capacity(64 << 10, file);
        let mut magic = [0; 8];
        input.read_exact(&mut magic).map_err(truncated)?;
        let at_rest = match &magic {
            MAGIC => true,
            journal::MAGIC => false,
            _ => return Err(invalid("Unsupported session catalog")),
        };
        let (generation, remaining, end) = if at_rest {
            let mut header = [0; HEADER_BYTES as usize - 8];
            input.read_exact(&mut header).map_err(truncated)?;
            let generation = u64::from_le_bytes(header[..8].try_into().unwrap());
            let records = u64::from_le_bytes(header[8..].try_into().unwrap());
            (generation, records, length)
        } else {
            let mut header = [0; journal::HEADER_BYTES];
            header[..8].copy_from_slice(&magic);
            input.read_exact(&mut header[8..]).map_err(truncated)?;
            let (generation, records, bytes) = journal::read_header(&header).ok_or_else(damaged)?;
            let end = bytes
                .checked_add(header.len() as u64)
                .filter(|end| *end <= length)
                .ok_or_else(damaged)?;
            (generation, records, end)
        };
        let bytes_remaining = end - input.stream_position()?;
        if generation == 0 || remaining == 0 || remaining > bytes_remaining / 5 {
            return Err(invalid("Invalid session catalog header"));
        }
        Ok(Self {
            input,
            at_rest,
            generation,
            end,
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
            return Err(damaged());
        }
        self.bytes_remaining -= length as u64 + 4;
        let mut buffer = vec![0; length];
        self.input.read_exact(&mut buffer).map_err(truncated)?;
        read_payload(&buffer)
    }
}

impl Iterator for BaseReader<'_> {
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

/// Decode one record from exactly its bytes.
pub(super) fn read_payload(bytes: &[u8]) -> io::Result<Record> {
    if !(1..=MAX_RECORD_BYTES).contains(&bytes.len()) {
        return Err(invalid("Invalid session record length"));
    }
    decode(bytes).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            invalid("Invalid session record")
        } else {
            error
        }
    })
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
            // layout version and the folder fields after the common ones, kind
            // 7 those of a server, and kind 8 has both.
            match (&session.folder, &session.server) {
                (None, None) => bytes.byte(1),
                (Some(_), None) => bytes.0.extend([4, FOLDER_LAYOUT]),
                (None, Some(_)) => bytes.0.extend([7, SERVER_LAYOUT]),
                (Some(_), Some(_)) => bytes.0.extend([8, SERVER_FOLDER_LAYOUT]),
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
            if let Some(server) = session.server {
                bytes.server(server)?;
            }
        }
        Record::Tab(tab) => {
            match tab.placement {
                // The record 0.3.x writes and reads.
                Placement::Ungrouped => bytes.byte(2),
                Placement::Pinned => {
                    bytes.byte(6);
                    bytes.byte(PLACED_LAYOUT);
                    bytes.byte(1);
                }
                Placement::Group(group) => {
                    bytes.byte(6);
                    bytes.byte(PLACED_LAYOUT);
                    bytes.byte(2);
                    bytes.id(group);
                }
            }
            bytes.tab(tab)?;
        }
        Record::Group(group) => {
            bytes.byte(5);
            bytes.byte(GROUP_LAYOUT);
            bytes.id(group.id);
            bytes.id(group.session);
            bytes.word(group.created);
            bytes.string(group.name)?;
            bytes.byte(group.color);
            bytes.flag(group.collapsed);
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
        kind @ (1 | 4 | 7 | 8) => {
            let layout = if kind == 1 { 0 } else { data.byte()? };
            match kind {
                4 if !(1..=FOLDER_LAYOUT).contains(&layout) => {
                    return Err(invalid("Unknown folder session layout"));
                }
                7 if layout != SERVER_LAYOUT => {
                    return Err(invalid("Unknown server session layout"));
                }
                8 if layout != SERVER_FOLDER_LAYOUT => {
                    return Err(invalid("Unknown server folder session layout"));
                }
                _ => (),
            }
            let mut session = Session {
                id: data.id()?,
                ordinal: data.word()?,
                created: data.word()?,
                name: data.optional(Decoder::string)?,
                membership: data.word()?,
                focus: data.optional_id()?,
                folder: None,
                server: None,
            };
            if matches!(kind, 4 | 8) {
                let root = PathBuf::from(std::ffi::OsString::from_vec(data.field()?.to_vec()));
                if !root.is_absolute() || session.ordinal == 0 {
                    return Err(invalid("Invalid folder session"));
                }
                // Only the first layout of kind 4 has no panel.
                let panel = if kind == 4 && layout == 1 {
                    FolderPanel::default()
                } else {
                    decode_panel(&mut data)?
                };
                session.folder = Some(Folder { root, panel });
            }
            if matches!(kind, 7 | 8) {
                let server = decode_server(&mut data)?;
                if !server.is_valid() || session.ordinal == 0 {
                    return Err(invalid("Invalid server session"));
                }
                session.server = Some(server);
            }
            Record::Session(session)
        }
        2 => Record::Tab(decode_tab(&mut data, Placement::Ungrouped)?),
        3 => Record::Receipt(Receipt {
            instance: data.id()?,
            request: data.id()?,
            generation: data.word()?,
        }),
        5 => {
            if data.byte()? != GROUP_LAYOUT {
                return Err(invalid("Unknown tab group layout"));
            }
            Record::Group(Group {
                id: data.id()?,
                session: data.id()?,
                created: data.word()?,
                name: data.string()?,
                color: data.byte()?,
                collapsed: data.flag()?,
            })
        }
        6 => {
            if data.byte()? != PLACED_LAYOUT {
                return Err(invalid("Unknown placed tab layout"));
            }
            let placement = match data.byte()? {
                1 => Placement::Pinned,
                2 => Placement::Group(data.id()?),
                _ => return Err(invalid("Unknown tab placement")),
            };
            Record::Tab(decode_tab(&mut data, placement)?)
        }
        _ => return Err(invalid("Unknown session record kind")),
    };
    if !data.is_empty() {
        return Err(invalid("Trailing bytes in session record"));
    }
    Ok(record)
}

/// Read the fields of a tab record that follow its kind and placement.
fn decode_tab(data: &mut &[u8], placement: Placement) -> io::Result<Tab> {
    let id = data.id()?;
    let session = data.id()?;
    let order = data.word()?;
    let membership = data.word()?;
    let kind = match data.byte()? {
        1 => TabKind::Named {
            path: data.path()?,
            diagnostic: data.string()?,
            kept: None,
        },
        5 => TabKind::Named {
            path: data.path()?,
            diagnostic: data.string()?,
            kept: Some(Box::new(Kept {
                texts: KeptIn::Stored {
                    base: data.stored()?,
                    text: data.stored()?,
                    cut: data.optional(Decoder::stored)?,
                },
                format: data.format()?,
                noted: data.noted()?,
            })),
        },
        6 => TabKind::Named {
            path: data.path()?,
            diagnostic: data.string()?,
            kept: Some(Box::new({
                let left = Left {
                    id: data.id()?,
                    instance: data.id()?,
                    texts: data.left()?,
                    time: data.word()?,
                };
                Kept {
                    format: left.texts.format,
                    texts: KeptIn::Left(left),
                    noted: data.noted_with_version()?,
                }
            })),
        },
        2 => TabKind::Scratch {
            content: data.word()?,
            creator: data.id()?,
            object: data.id()?,
            len: data.word()?,
            format: data.format()?,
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
    Ok(Tab {
        id,
        session,
        order,
        membership,
        placement,
        kind,
        view: data.optional(Decoder::view)?,
    })
}

fn read_u32(reader: &mut impl Read) -> io::Result<u32> {
    let mut value = [0; 4];
    reader.read_exact(&mut value)?;
    Ok(u32::from_le_bytes(value))
}

#[derive(Default)]
pub(super) struct Encoder(pub(super) Vec<u8>);

impl Encoder {
    pub(super) fn byte(&mut self, value: u8) {
        self.0.push(value);
    }

    pub(super) fn flag(&mut self, value: bool) {
        self.byte(u8::from(value));
    }

    pub(super) fn word(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn id(&mut self, value: Id) {
        self.0.extend_from_slice(&value.0.to_le_bytes());
    }

    pub(super) fn bytes(&mut self, value: &[u8]) -> io::Result<()> {
        if value.len() > MAX_RECORD_BYTES {
            return Err(invalid("Session metadata field exceeds storage limit"));
        }
        self.0
            .extend_from_slice(&(value.len() as u32).to_le_bytes());
        self.0.extend_from_slice(value);
        Ok(())
    }

    pub(super) fn string(&mut self, value: String) -> io::Result<()> {
        self.bytes(value.as_bytes())
    }

    pub(super) fn optional<T>(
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

    fn number(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn format(&mut self, format: Format) {
        self.flag(format.bom);
        self.flag(format.newline == Newline::CrLf);
    }

    fn stored(&mut self, text: Stored) {
        self.id(text.creator);
        self.id(text.object);
        self.word(text.len);
        self.number(text.check);
    }

    pub(super) fn server(&mut self, server: Server) -> io::Result<()> {
        self.string(server.name)?;
        self.string(server.user.unwrap_or_default())?;
        self.word(server.port.unwrap_or(0).into());
        self.byte(match server.kind {
            Kind::Target => 1,
            Kind::Host => 2,
            Kind::Other => 3,
        });
        Ok(())
    }

    pub(super) fn ids(&mut self, ids: &[Id]) {
        self.number(ids.len() as u32);
        for id in ids {
            self.id(*id);
        }
    }

    fn noted(&mut self, noted: &Noted) -> io::Result<()> {
        self.bytes(noted.resolved.as_os_str().as_bytes())?;
        self.flag(noted.moved);
        self.word(noted.len);
        self.word(noted.modified.cast_unsigned());
        self.number(noted.mode);
        self.number(noted.owner.0);
        self.number(noted.owner.1);
        Ok(())
    }

    pub(super) fn noted_with_version(&mut self, noted: &Noted) -> io::Result<()> {
        self.noted(noted)?;
        self.optional(noted.here, |bytes, version| {
            bytes.version(version);
            Ok(())
        })
    }

    fn version(&mut self, version: NamedVersion) {
        self.word(version.device);
        self.word(version.inode);
        self.word(version.len);
        for time in [version.modified, version.changed] {
            self.word(time.0 as u64);
            self.word(u64::from(time.1));
        }
    }

    pub(super) fn left(&mut self, texts: &LeftTexts) -> io::Result<()> {
        self.bytes(texts.folder.as_bytes())?;
        for count in [texts.bytes, texts.lines, texts.pages] {
            self.word(count);
        }
        self.number(texts.page_bytes.0);
        self.number(texts.page_bytes.1);
        self.left_text(texts.base);
        self.left_text(texts.text);
        self.optional(texts.cut, |bytes, cut| {
            bytes.left_text(cut);
            Ok(())
        })?;
        self.format(texts.format);
        Ok(())
    }

    fn left_text(&mut self, text: LeftText) {
        self.word(text.page);
        self.number(text.height.into());
        self.word(text.bytes);
        self.word(text.lines);
    }

    /// Every field of a tab record after its kind and placement.
    fn tab(&mut self, tab: Tab) -> io::Result<()> {
        self.id(tab.id);
        self.id(tab.session);
        self.word(tab.order);
        self.word(tab.membership);
        match tab.kind {
            TabKind::Named {
                path,
                diagnostic,
                kept,
            } => {
                // Kinds 5 and 6 came with 0.5.0. Older versions refuse a catalog
                // with one of those.
                self.byte(match kept.as_deref().map(|kept| &kept.texts) {
                    None => 1,
                    Some(KeptIn::Stored { .. }) => 5,
                    Some(KeptIn::Left(_)) => 6,
                });
                self.bytes(path.as_os_str().as_bytes())?;
                self.string(diagnostic)?;
                if let Some(kept) = kept {
                    match kept.texts {
                        KeptIn::Stored { base, text, cut } => {
                            self.stored(base);
                            self.stored(text);
                            self.optional(cut, |bytes, cut| {
                                bytes.stored(cut);
                                Ok(())
                            })?;
                            self.format(kept.format);
                            self.noted(&kept.noted)?;
                        }
                        KeptIn::Left(left) => {
                            self.id(left.id);
                            self.id(left.instance);
                            self.left(&left.texts)?;
                            self.word(left.time);
                            self.noted_with_version(&kept.noted)?;
                        }
                    }
                }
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
                self.byte(2);
                self.word(content);
                self.id(creator);
                self.id(object);
                self.word(len);
                self.format(format);
                self.flag(recovery);
                self.string(diagnostic)?;
            }
            TabKind::Stream {
                owner,
                label,
                remote: Some(remote),
                ..
            } => {
                // Introduced in 0.2.5; 0.2.4 remote rows use kind 3.
                self.byte(4);
                self.id(owner);
                self.string(label)?;
                let RemoteRow { url, cache } = *remote;
                self.string(url)?;
                self.optional(cache, |bytes, cache| {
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
                self.byte(3);
                self.id(owner);
                self.byte(match source {
                    StreamSource::Stdin => 1,
                    StreamSource::Follow => 2,
                    StreamSource::Remote => 3,
                });
                self.string(label)?;
            }
        }
        self.optional(tab.view, Encoder::view)?;
        Ok(())
    }

    pub(super) fn view(&mut self, saved: SavedView) -> io::Result<()> {
        match saved.binding {
            Binding::Scratch(content) => {
                self.byte(1);
                self.word(content);
            }
            Binding::Named(version) => {
                self.byte(2);
                self.version(version);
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

/// Read the fields of a session record that are about its server.
pub(super) fn decode_server(data: &mut &[u8]) -> io::Result<Server> {
    Ok(Server {
        name: data.string()?,
        user: Some(data.string()?).filter(|user| !user.is_empty()),
        port: match u16::try_from(data.word()?) {
            Ok(0) => None,
            Ok(port) => Some(port),
            Err(_) => return Err(invalid("Invalid server session")),
        },
        kind: match data.byte()? {
            1 => Kind::Target,
            2 => Kind::Host,
            3 => Kind::Other,
            _ => return Err(invalid("Invalid server session")),
        },
    })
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
pub(super) trait Decoder {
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

    fn ids(&mut self) -> io::Result<Vec<Id>> {
        (0..self.number()?).map(|_| self.id()).collect()
    }

    fn string(&mut self) -> io::Result<String> {
        std::str::from_utf8(self.field()?)
            .map(str::to_owned)
            .map_err(|_| invalid("Invalid session metadata text"))
    }

    fn path(&mut self) -> io::Result<PathBuf> {
        Ok(std::ffi::OsString::from_vec(self.field()?.to_vec()).into())
    }

    fn number(&mut self) -> io::Result<u32> {
        let mut number = 0;
        for shift in [0, 8, 16, 24] {
            number |= u32::from(self.byte()?) << shift;
        }
        Ok(number)
    }

    fn format(&mut self) -> io::Result<Format> {
        Ok(Format {
            bom: self.flag()?,
            newline: if self.flag()? {
                Newline::CrLf
            } else {
                Newline::Lf
            },
        })
    }

    fn stored(&mut self) -> io::Result<Stored> {
        Ok(Stored {
            creator: self.id()?,
            object: self.id()?,
            len: self.word()?,
            check: self.number()?,
        })
    }

    fn noted(&mut self) -> io::Result<Noted> {
        Ok(Noted {
            resolved: self.path()?,
            moved: self.flag()?,
            len: self.word()?,
            modified: self.word()?.cast_signed(),
            mode: self.number()?,
            owner: (self.number()?, self.number()?),
            here: None,
        })
    }

    fn noted_with_version(&mut self) -> io::Result<Noted> {
        let noted = self.noted()?;
        let here = self.optional(Self::version)?;
        Ok(Noted { here, ..noted })
    }

    fn version(&mut self) -> io::Result<NamedVersion> {
        Ok(NamedVersion {
            device: self.word()?,
            inode: self.word()?,
            len: self.word()?,
            modified: self.timestamp()?,
            changed: self.timestamp()?,
        })
    }

    fn left(&mut self) -> io::Result<LeftTexts> {
        let texts = LeftTexts {
            folder: self.string()?,
            bytes: self.word()?,
            lines: self.word()?,
            pages: self.word()?,
            page_bytes: (self.number()?, self.number()?),
            base: self.left_text()?,
            text: self.left_text()?,
            cut: self.optional(Self::left_text)?,
            format: self.format()?,
        };
        if texts.has_plain_name() {
            Ok(texts)
        } else {
            Err(invalid("Invalid name of a folder with working files"))
        }
    }

    fn left_text(&mut self) -> io::Result<LeftText> {
        Ok(LeftText {
            page: self.word()?,
            height: u16::try_from(self.number()?)
                .map_err(|_| invalid("Invalid height of a text"))?,
            bytes: self.word()?,
            lines: self.word()?,
        })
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
            2 => Binding::Named(self.version()?),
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
    use crate::recovery::{catalog::Reader, private_open};

    fn round_trip(kind: TabKind) -> (Vec<u8>, TabKind) {
        let tab = Tab {
            id: Id(1),
            session: Id(2),
            order: 3,
            membership: 4,
            placement: Placement::Ungrouped,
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
            server: None,
        }
    }

    /// C17: a session on a server keeps what was typed and what the name was.
    #[test]
    fn server_sessions_round_trip() {
        for (user, port, kind) in [
            (None, None, Kind::Target),
            (Some("rt@corp"), Some(2222), Kind::Host),
            (Some("rt"), None, Kind::Other),
            (None, Some(65_535), Kind::Other),
        ] {
            let server = Server {
                name: "web1".into(),
                user: user.map(str::to_owned),
                port,
                kind,
            };
            let row = Session {
                server: Some(server),
                ..session(None)
            };
            let bytes = encode(row.clone());
            assert_eq!(bytes[4..6], [7, SERVER_LAYOUT]);
            assert_eq!(decode(&bytes[4..]).unwrap(), Record::Session(row));
        }
    }

    /// A folder session on a server keeps the folder, the panel's state and the
    /// server. A record that lacks one of them, or has a newer layout, is
    /// refused.
    #[test]
    fn server_folder_sessions_round_trip() {
        let folder = |root: &str| {
            Some(Folder {
                root: root.into(),
                panel: FolderPanel {
                    width: 41,
                    expanded: vec![PathBuf::from(std::ffi::OsString::from_vec(
                        b"caf\xe9".to_vec(),
                    ))],
                    ..FolderPanel::default()
                },
            })
        };
        let row = Session {
            server: Some(Server {
                name: "web1".into(),
                user: Some("rt@corp".into()),
                port: Some(2222),
                kind: Kind::Target,
            }),
            ..session(folder("/srv/site"))
        };
        let bytes = encode(row.clone());
        assert_eq!(bytes[4..6], [8, SERVER_FOLDER_LAYOUT]);
        assert_eq!(decode(&bytes[4..]).unwrap(), Record::Session(row.clone()));

        let refused = |bytes: &[u8]| decode(bytes).unwrap_err().to_string();
        let mut future = bytes.clone();
        future[5] += 1;
        assert_eq!(
            refused(&future[4..]),
            "Unknown server folder session layout"
        );
        let mut nowhere = bytes.clone();
        *nowhere.last_mut().unwrap() = 0;
        assert_eq!(refused(&nowhere[4..]), "Invalid server session");
        let relative = Session {
            folder: folder("srv/site"),
            ..row.clone()
        };
        assert_eq!(refused(&encode(relative)[4..]), "Invalid folder session");
        let ordinary = Session { ordinal: 0, ..row };
        assert_eq!(refused(&encode(ordinary)[4..]), "Invalid folder session");
        // Kind 4 with the same fields has bytes after its end.
        let mut local = bytes;
        local[4..6].copy_from_slice(&[4, FOLDER_LAYOUT]);
        assert!(decode(&local[4..]).is_err());
    }

    /// What the audit refuses about a server's session.
    #[test]
    fn a_server_session_without_a_usable_server_is_refused() {
        let good = Session {
            server: Some(Server::picked("web1", Kind::Target)),
            ..session(None)
        };
        let with = |change: &dyn Fn(&mut Session)| {
            let mut row = good.clone();
            change(&mut row);
            let error = decode(&encode(row)[4..]).unwrap_err();
            assert_eq!(error.to_string(), "Invalid server session");
        };
        for name in ["", "-oProxyCommand=x", "a b", "a\nb"] {
            with(&|row| row.server.as_mut().unwrap().name = name.into());
        }
        with(&|row| row.server.as_mut().unwrap().user = Some("-l".into()));
        with(&|row| row.ordinal = 0);

        let bytes = encode(good);
        let end = bytes.len();
        for (at, value, message) in [
            (5, 2, "Unknown server session layout"),
            (end - 1, 0, "Invalid server session"),
            (end - 1, 4, "Invalid server session"),
            (end - 2, 1, "Invalid server session"),
        ] {
            let mut bytes = bytes.clone();
            bytes[at] = value;
            let error = decode(&bytes[4..]).unwrap_err();
            assert_eq!(error.to_string(), message);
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

    /// Every kind of record and tab a catalog without pins or groups can hold,
    /// with fixed identities, as generation 2 of a profile.
    fn plain_records() -> Vec<Record> {
        let session = |id, ordinal, name: Option<&str>, focus, folder| {
            Record::Session(Session {
                id: Id(id),
                ordinal,
                created: 1,
                name: name.map(Into::into),
                membership: 2,
                focus,
                folder,
                server: None,
            })
        };
        let folder = Folder {
            root: "/tmp/project".into(),
            panel: FolderPanel {
                width: 30,
                expanded: vec!["src".into()],
                ..FolderPanel::default()
            },
        };
        let tab = |id: u128, session: u128, order: u64, kind: TabKind, view: Option<SavedView>| {
            Record::Tab(Tab {
                id: Id(id),
                session: Id(session),
                order,
                membership: 2,
                placement: Placement::Ungrouped,
                kind,
                view,
            })
        };
        let named = |path: &str| TabKind::named(path.into());
        let scratch = |object: u128, recovery: bool, diagnostic: &str| TabKind::Scratch {
            content: 2,
            creator: Id(0x71),
            object: Id(object),
            len: 4,
            format: Format::default(),
            recovery,
            diagnostic: diagnostic.into(),
        };
        let stream = |source, label: &str, remote| TabKind::Stream {
            owner: Id(0x73),
            source,
            label: label.into(),
            remote,
        };
        let page = RemoteRow {
            url: "https://example.com/".into(),
            cache: Some(RemoteCache {
                creator: Id(0x74),
                object: Id(0x75),
                len: 9,
                details: RemoteDetails {
                    saved: 1,
                    final_url: "https://example.com/".into(),
                    content_type: Some("text/plain".into()),
                    etag: Some("\"e\"".into()),
                    last_modified: None,
                },
            }),
        };
        let saved = View {
            caret: 9,
            anchor: 3,
            top: 1,
            left: 2,
            preferred: Some(5),
            ..View::default()
        };
        vec![
            session(0x50, 0, None, Some(Id(0x62)), None),
            session(0x51, 1, Some("project"), None, Some(folder)),
            session(0x52, 2, Some("Notes"), None, None),
            tab(
                0x61,
                0x50,
                0,
                named("/tmp/file.txt"),
                Some(SavedView {
                    binding: Binding::Named(NamedVersion {
                        device: 1,
                        inode: 2,
                        len: 3,
                        modified: (4, 5),
                        changed: (6, 7),
                    }),
                    view: saved,
                }),
            ),
            tab(
                0x62,
                0x50,
                1,
                scratch(0x72, false, ""),
                Some(SavedView {
                    binding: Binding::Scratch(2),
                    view: View::default(),
                }),
            ),
            tab(
                0x63,
                0x50,
                2,
                stream(StreamSource::Remote, "example.com", Some(Box::new(page))),
                None,
            ),
            tab(
                0x64,
                0x50,
                3,
                scratch(0x76, true, "Scratch object is missing"),
                None,
            ),
            tab(0x65, 0x51, 0, named("/tmp/project/a.rs"), None),
            tab(
                0x66,
                0x51,
                1,
                stream(StreamSource::Stdin, "Stdin", None),
                None,
            ),
            tab(
                0x67,
                0x51,
                7,
                stream(StreamSource::Follow, "app.log", None),
                None,
            ),
            Record::Receipt(Receipt {
                instance: Id(0x81),
                request: Id(0x82),
                generation: 2,
            }),
        ]
    }

    /// C1: a catalog without pins or groups is byte for byte what 0.3.2
    /// writes. The fixture was written by the encoder of that release from
    /// these records, before placements existed.
    #[test]
    fn a_catalog_without_placements_is_the_one_0_3_2_writes() {
        let fixture = include_bytes!("fixtures/catalog_0_3_2");
        let records = plain_records();
        let mut written = Vec::new();
        write_header(&mut written, 2).unwrap();
        // Publication fills in the count once every record is written.
        written[16..24].copy_from_slice(&(records.len() as u64).to_le_bytes());
        for record in records.clone() {
            write_record(&mut written, record).unwrap();
        }
        assert_eq!(written, fixture);

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog");
        private_open(&path, true)
            .unwrap()
            .write_all(fixture)
            .unwrap();
        let read: Vec<_> = Reader::open(&path)
            .unwrap()
            .collect::<io::Result<_>>()
            .unwrap();
        assert_eq!(read, records);
    }

    /// C1: the documented bytes of a group record and of placed tab records.
    #[test]
    fn groups_and_placed_tabs_round_trip_with_their_layout() {
        let encode = |record: Record| {
            let mut output = Vec::new();
            write_record(&mut output, record).unwrap();
            output.split_off(4)
        };
        for collapsed in [false, true] {
            let group = Record::Group(Group {
                id: Id(0x0a),
                session: Id(0x0b),
                created: 0x0c,
                name: "\u{6f22} ok".into(),
                color: 7,
                collapsed,
            });
            let mut expected = vec![5, 1];
            expected.extend(0x0au128.to_le_bytes());
            expected.extend(0x0bu128.to_le_bytes());
            expected.extend(0x0cu64.to_le_bytes());
            expected.extend(6u32.to_le_bytes());
            expected.extend("\u{6f22} ok".as_bytes());
            expected.extend([7, u8::from(collapsed)]);
            let bytes = encode(group.clone());
            assert_eq!(bytes, expected);
            assert_eq!(decode(&bytes).unwrap(), group);
        }

        for record in plain_records() {
            let Record::Tab(tab) = record else { continue };
            let plain = encode(Record::Tab(tab.clone()));
            assert_eq!(plain[0], 2);
            let mut grouped = vec![6, 1, 2];
            grouped.extend(0x0au128.to_le_bytes());
            for (placement, mut expected) in [
                (Placement::Pinned, vec![6, 1, 1]),
                (Placement::Group(Id(0x0a)), grouped),
            ] {
                expected.extend(&plain[1..]);
                let placed = Record::Tab(Tab {
                    placement,
                    ..tab.clone()
                });
                let bytes = encode(placed.clone());
                assert_eq!(bytes, expected);
                assert_eq!(decode(&bytes).unwrap(), placed);
            }
        }
    }

    /// C1: a layout, placement or flag byte this version does not know, a
    /// missing group ID, and trailing bytes are refused.
    #[test]
    fn unknown_group_and_placement_bytes_are_refused() {
        let encode = |record: Record| {
            let mut output = Vec::new();
            write_record(&mut output, record).unwrap();
            output.split_off(4)
        };
        let group = encode(Record::Group(Group {
            id: Id(1),
            session: Id(2),
            created: 3,
            name: "Docs".into(),
            color: 0,
            collapsed: false,
        }));
        let Some(Record::Tab(tab)) = plain_records().into_iter().nth(3) else {
            panic!("a tab record");
        };
        let placed = |placement| {
            encode(Record::Tab(Tab {
                placement,
                ..tab.clone()
            }))
        };
        let pinned = placed(Placement::Pinned);
        let grouped = placed(Placement::Group(Id(1)));
        let refused = |bytes: &[u8], at: usize, value: u8| {
            let mut changed = bytes.to_vec();
            changed[at] = value;
            decode(&changed).unwrap_err().to_string()
        };
        for layout in [0, 2] {
            assert_eq!(refused(&group, 1, layout), "Unknown tab group layout");
            assert_eq!(refused(&pinned, 1, layout), "Unknown placed tab layout");
        }
        for placement in [0, 3] {
            assert_eq!(refused(&pinned, 2, placement), "Unknown tab placement");
        }
        let flag = group.len() - 1;
        assert_eq!(refused(&group, flag, 2), "Invalid session metadata flag");
        for (bytes, id) in [(&group, 2), (&group, 18), (&grouped, 3)] {
            assert_eq!(refused(bytes, id, 0), "Missing session metadata identity");
        }
        for mut bytes in [group, pinned, grouped] {
            bytes.push(0);
            let error = decode(&bytes).unwrap_err().to_string();
            assert_eq!(error, "Trailing bytes in session record");
        }
    }
}
