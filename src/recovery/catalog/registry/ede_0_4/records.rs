//! How ede 0.4.0 read one record of a catalog, as it was.

use crate::{
    document::{Format, Newline},
    recovery::{
        Id, View,
        catalog::{
            Binding, Folder, FolderPanel, Group, NamedVersion, Placement, Receipt, Record,
            RemoteCache, RemoteDetails, RemoteRow, SavedView, Session, StreamSource, Tab, TabKind,
        },
        invalid,
    },
};
use std::{
    io::{self, Read},
    os::unix::ffi::OsStringExt,
    path::PathBuf,
};

const FOLDER_LAYOUT: u8 = 2;
const GROUP_LAYOUT: u8 = 1;
const PLACED_LAYOUT: u8 = 1;

pub(super) fn decode(mut data: &[u8]) -> io::Result<Record> {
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
                server: None,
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
            path: std::ffi::OsString::from_vec(data.field()?.to_vec()).into(),
            diagnostic: data.string()?,
            kept: None,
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
