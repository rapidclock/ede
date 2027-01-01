//! Parse an entire settings revision and publish edits using a verified disk base.

use super::{
    AddCaretClick, ClipboardMode, ClipboardUnit, Context, Flag, LineNumberStyle, Revision, Scalar,
    ssh,
    values::{HTTP, POLLING, REDIRECTS, REMOTE, SSL, Values},
};
use crate::document::Newline;
use nix::{
    errno::Errno,
    fcntl::{AtFlags, Flock, FlockArg, OFlag, open, openat, renameat},
    sys::stat::{Mode, fchmod, mkdirat},
    unistd::{UnlinkatFlags, linkat, unlinkat},
};
use std::{
    fs::{self, File, Metadata},
    hash::{BuildHasher, RandomState},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use toml::{Table, Value};
use toml_edit::{Array, DocumentMut, Item, TableLike};

const NAME: &str = "config.toml";
const DEFAULT_LINE_ENDING: &str = "default_line_ending";
/// `[editor] line_numbers`: show the line-number gutter.
const LINE_NUMBERS: &str = "line_numbers";
/// `[editor] line_number_style`: `absolute` or `relative`.
const LINE_NUMBER_STYLE: &str = "line_number_style";
/// `[editor] add_caret_click`: `ctrl`, `ctrl+alt`, `alt` or `off`.
const ADD_CARET_CLICK: &str = "add_caret_click";
/// `[editor] occurrence_hints`: underline other occurrences of a selected word.
const OCCURRENCE_HINTS: &str = "occurrence_hints";
const RETIRED_LITERAL_PASTE: &str = "literal_terminal_paste";
const STAGED_NAME: &str = "revision";
const LIMIT: u64 = 64 * 1024;
const PROTOCOLS: &str = "protocols";
const ALLOWED_DOMAINS: &str = "allowed_domains";
/// `remote.http.ssl.domains`: Only for these domains.
const SKIP_DOMAINS: &str = "domains";
/// 0.2.4 stored Max redirects directly in `[remote]` under this key.
const LEGACY_MAX_REDIRECTS: &str = "max_redirects";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Identity {
    device: u64,
    inode: u64,
    mode: u32,
    links: u64,
}

impl From<&Metadata> for Identity {
    fn from(meta: &Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            mode: meta.mode(),
            links: meta.nlink(),
        }
    }
}

/// Disk observation captured by the last accepted revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Base {
    Missing,
    Present(Arc<Observation>),
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Observation {
    identity: Identity,
    bytes: String,
}

impl Base {
    pub fn present(&self) -> bool {
        matches!(self, Self::Present(_))
    }

    fn bytes(&self) -> &str {
        match self {
            Self::Missing => "",
            Self::Present(file) => &file.bytes,
        }
    }
}

/// A post-publication failure requires reloading before another save.
#[derive(Clone, Debug)]
pub(crate) struct Failure {
    pub message: String,
    pub uncertain: bool,
}

pub(super) fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

/// Untrusted filenames, TOML keys and error details receive terminal escaping.
fn diagnostic(root: &Path, error: io::Error, uncertain: bool) -> Failure {
    let path = root.join(NAME);
    let detail = if uncertain {
        format!("file may have changed; reload settings: {error}")
    } else {
        error.to_string()
    };
    Failure {
        message: crate::text::safe(&format!("{path:?}: {detail}")),
        uncertain,
    }
}

pub(super) fn parse(text: &str) -> io::Result<Revision> {
    let mut table = text.parse::<Table>().map_err(|error| {
        let (line, column) = error.span().map_or((1, 1), |span| {
            let prefix = &text.as_bytes()[..span.start.min(text.len())];
            let line = memchr::memchr_iter(b'\n', prefix).count() + 1;
            let column =
                memchr::memrchr(b'\n', prefix).map_or(prefix.len() + 1, |i| prefix.len() - i);
            (line, column)
        });
        invalid(format!("line {line}, column {column}: {}", error.message()))
    })?;
    let mut settings = Revision::default();
    if let Some(bindings) = table.remove("keybindings") {
        let Value::Table(bindings) = bindings else {
            return Err(invalid("keybindings: expected table"));
        };
        for (name, entries) in bindings {
            let context = Context::ALL
                .into_iter()
                .find(|context| context.id() == name)
                .ok_or_else(|| invalid(format!("keybindings.{name}: unknown context")))?;
            let Value::Table(entries) = entries else {
                return Err(invalid(format!("keybindings.{name}: expected table")));
            };
            for (id, shortcuts) in entries {
                let field = format!("keybindings.{name}.{id}");
                let Value::Array(shortcuts) = shortcuts else {
                    return Err(invalid(format!("{field}: expected shortcut array")));
                };
                if shortcuts.len() > 8 {
                    return Err(invalid(format!("{field}: at most eight shortcuts")));
                }
                let chords = shortcuts
                    .iter()
                    .map(|value| {
                        let chord = value
                            .as_str()
                            .ok_or_else(|| invalid(format!("{field}: expected shortcut string")))?;
                        chord
                            .parse()
                            .map_err(|reason| invalid(format!("{field}: {chord:?}: {reason}")))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                settings
                    .map
                    .set_override(context, &id, chords)
                    .map_err(invalid)?;
            }
        }
    }
    settings.map.revalidate().map_err(invalid)?;
    if let Some(clipboard) = table.remove("clipboard") {
        let Value::Table(entries) = clipboard else {
            return Err(invalid("clipboard: expected table"));
        };
        if entries.contains_key("mode") && entries.contains_key("copy_to_system") {
            return Err(invalid("clipboard: use mode or copy_to_system, not both"));
        }
        for (key, value) in entries {
            // Accept configs saved by the earlier draft without applying its paste option.
            if key == RETIRED_LITERAL_PASTE && value.is_bool() {
                continue;
            }
            let units = |choices: &[ClipboardUnit], expected: &str| {
                choices
                    .iter()
                    .copied()
                    .find(|unit| value.as_str() == Some(unit.label()))
                    .ok_or_else(|| invalid(format!("clipboard.{key}: expected {expected}")))
            };
            match key.as_str() {
                "mode" => {
                    settings.values.clipboard_override = Some(
                        value
                            .as_str()
                            .and_then(ClipboardMode::parse)
                            .ok_or_else(|| {
                                invalid("clipboard.mode: expected internal, system, or both")
                            })?,
                    )
                }
                "copy_to_system" => {
                    settings.values.clipboard_override = Some(match value.as_bool() {
                        Some(true) => ClipboardMode::Automatic,
                        Some(false) => ClipboardMode::Internal,
                        None => return Err(invalid("clipboard.copy_to_system: expected boolean")),
                    })
                }
                "remote_copy_unit" => {
                    settings.values.remote_copy_unit =
                        Some(units(&ClipboardUnit::SIZE, "KB, MB or GB")?)
                }
                "tmux_timeout_unit" => {
                    settings.values.tmux_timeout_unit =
                        Some(units(&ClipboardUnit::TIME, "ms or s")?)
                }
                "tmux_copy_all" => {
                    settings.values.tmux_copy_all = Some(
                        value
                            .as_bool()
                            .ok_or_else(|| invalid("clipboard.tmux_copy_all: expected boolean"))?,
                    )
                }
                "remote_copy_limit" | "tmux_timeout" => {
                    let scalar = if key == "remote_copy_limit" {
                        Scalar::RemoteCopyLimit
                    } else {
                        Scalar::TmuxTimeout
                    };
                    let number = scalar
                        .validate(
                            value
                                .as_integer()
                                .and_then(|number| u64::try_from(number).ok()),
                        )
                        .map_err(invalid)?;
                    settings.values.set(scalar, Some(number));
                }
                _ => return Err(invalid(format!("clipboard.{key}: unknown setting"))),
            }
        }
        settings.values.validate_clipboard().map_err(invalid)?;
    }
    if let Some(editor) = table.remove("editor") {
        let Value::Table(entries) = editor else {
            return Err(invalid("editor: expected table"));
        };
        for (key, value) in entries {
            let find_rows = Scalar::FindMatchRows;
            if key == find_rows.id() {
                let value = find_rows
                    .validate(value.as_integer().and_then(|n| u64::try_from(n).ok()))
                    .map_err(invalid)?;
                settings.values.set(find_rows, Some(value));
                continue;
            }
            if key == LINE_NUMBERS {
                settings.values.line_numbers = Some(
                    value
                        .as_bool()
                        .ok_or_else(|| invalid("editor.line_numbers: expected boolean"))?,
                );
                continue;
            }
            if key == LINE_NUMBER_STYLE {
                settings.values.line_number_style = Some(
                    value
                        .as_str()
                        .and_then(LineNumberStyle::parse)
                        .ok_or_else(|| {
                            invalid("editor.line_number_style: expected absolute or relative")
                        })?,
                );
                continue;
            }
            if key == ADD_CARET_CLICK {
                settings.values.add_caret_click = Some(
                    value
                        .as_str()
                        .and_then(AddCaretClick::parse)
                        .ok_or_else(|| {
                            invalid("editor.add_caret_click: expected ctrl, ctrl+alt, alt or off")
                        })?,
                );
                continue;
            }
            if key == OCCURRENCE_HINTS {
                settings.values.occurrence_hints = Some(
                    value
                        .as_bool()
                        .ok_or_else(|| invalid("editor.occurrence_hints: expected boolean"))?,
                );
                continue;
            }
            if key != DEFAULT_LINE_ENDING {
                return Err(invalid(format!("editor.{key}: unknown setting")));
            }
            let ending = [Newline::Lf, Newline::CrLf]
                .into_iter()
                .find(|ending| {
                    value
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(ending.label()))
                })
                .ok_or_else(|| invalid("editor.default_line_ending: expected lf or crlf"))?;
            settings.values.default_line_ending = Some(ending);
        }
    }
    if let Some(remote) = table.remove(REMOTE) {
        parse_remote(remote, &mut settings)?;
    }
    if let Some(table) = table.remove("ssh") {
        ssh::parse(table, &mut settings)?;
    }
    for (name, entries) in table {
        if !matches!(name.as_str(), "recovery" | "highlighting") {
            return Err(invalid(format!("{name}: unknown setting")));
        }
        let Value::Table(entries) = entries else {
            return Err(invalid(format!("{name}: expected table")));
        };
        for (key, value) in entries {
            let setting = Scalar::ALL
                .into_iter()
                .find(|setting| setting.table() == name && setting.id() == key)
                .ok_or_else(|| invalid(format!("{name}.{key}: unknown setting")))?;
            let value = setting
                .validate(value.as_integer().and_then(|n| u64::try_from(n).ok()))
                .map_err(invalid)?;
            settings.values.set(setting, Some(value));
        }
    }
    Ok(settings)
}

/// A value in the Remote tables, independent of where the file stored it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RemoteTarget {
    Flag(Flag),
    Scalar(Scalar),
    Protocols,
    Domains,
    /// `remote.http.ssl.domains`.
    SkipDomains,
}

impl RemoteTarget {
    /// The value stored under `key` in the table at the dotted `path`.
    ///
    /// Keys of the 0.2.4 flat `[remote]` layout map to the same targets.
    fn find(path: &str, key: &str) -> Option<Self> {
        if let Some(flag) = Flag::ALL.into_iter().find(|flag| {
            flag.key() == Some((path, key)) || (path == REMOTE && flag.legacy_id() == Some(key))
        }) {
            return Some(Self::Flag(flag));
        }
        if let Some(scalar) = Scalar::ALL
            .into_iter()
            .find(|scalar| scalar.table() == path && scalar.id() == key)
        {
            return Some(Self::Scalar(scalar));
        }
        match (path, key) {
            (REMOTE, LEGACY_MAX_REDIRECTS) => Some(Self::Scalar(Scalar::MaxRedirects)),
            (HTTP | REMOTE, PROTOCOLS) => Some(Self::Protocols),
            (HTTP | REMOTE, ALLOWED_DOMAINS) => Some(Self::Domains),
            (SSL, SKIP_DOMAINS) => Some(Self::SkipDomains),
            _ => None,
        }
    }
}

/// Sub-tables nested under the Remote tables, as (parent, key, path).
const REMOTE_TABLES: [(&str, &str, &str); 4] = [
    (REMOTE, "polling", POLLING),
    (REMOTE, "http", HTTP),
    (HTTP, "redirects", REDIRECTS),
    (HTTP, "ssl", SSL),
];

/// Read `[remote]` and its `polling`, `http`, `http.redirects`, and
/// `http.ssl` sub-tables.
///
/// The 0.2.4 flat keys in `[remote]` still load. A file that sets one value
/// both there and in its new place is rejected, naming both keys.
fn parse_remote(remote: Value, settings: &mut Revision) -> io::Result<()> {
    let mut seen = Vec::new();
    parse_remote_table(REMOTE, remote, settings, &mut seen)
}

fn parse_remote_table(
    path: &str,
    table: Value,
    settings: &mut Revision,
    seen: &mut Vec<(RemoteTarget, String)>,
) -> io::Result<()> {
    let Value::Table(entries) = table else {
        return Err(invalid(format!("{path}: expected table")));
    };
    for (key, value) in entries {
        let field = format!("{path}.{key}");
        if let Some((_, _, child)) = REMOTE_TABLES
            .iter()
            .find(|(parent, name, _)| *parent == path && *name == key)
        {
            parse_remote_table(child, value, settings, seen)?;
            continue;
        }
        let target = RemoteTarget::find(path, &key)
            .ok_or_else(|| invalid(format!("{field}: unknown setting")))?;
        if let Some((_, other)) = seen.iter().find(|(earlier, _)| *earlier == target) {
            return Err(invalid(format!(
                "{field}: also set as {other}; keep only one"
            )));
        }
        match target {
            RemoteTarget::Flag(flag) => {
                let enabled = value
                    .as_bool()
                    .ok_or_else(|| invalid(format!("{field}: expected boolean")))?;
                settings.values.set_flag(flag, Some(enabled));
            }
            RemoteTarget::Scalar(scalar) => {
                let number = scalar
                    .validate(value.as_integer().and_then(|n| u64::try_from(n).ok()))
                    .map_err(|reason| {
                        // Name the key as written, which may be a 0.2.4 key.
                        let range = reason.split_once(": ").map_or(reason.as_str(), |(_, r)| r);
                        invalid(format!("{field}: {range}"))
                    })?;
                settings.values.set(scalar, Some(number));
            }
            RemoteTarget::Protocols => {
                let Value::Array(items) = value else {
                    return Err(invalid(format!("{field}: expected array")));
                };
                let mut protocols = Vec::new();
                for item in items {
                    let name = item
                        .as_str()
                        .filter(|name| matches!(*name, "http" | "https"))
                        .ok_or_else(|| {
                            invalid(format!("{field}: expected \"http\" or \"https\""))
                        })?;
                    if protocols.contains(&name.to_owned()) {
                        return Err(invalid(format!("{field}: {name} is listed twice")));
                    }
                    protocols.push(name.to_owned());
                }
                for (flag, name) in [(Flag::Http, "http"), (Flag::Https, "https")] {
                    settings
                        .values
                        .set_flag(flag, Some(protocols.iter().any(|p| p == name)));
                }
            }
            RemoteTarget::Domains => settings.domains = parse_domains(&field, value)?,
            RemoteTarget::SkipDomains => settings.skip_domains = parse_domains(&field, value)?,
        }
        seen.push((target, field));
    }
    Ok(())
}

/// Read a domain list: normalized entries in file order, without duplicates.
fn parse_domains(field: &str, value: Value) -> io::Result<Vec<String>> {
    let Value::Array(items) = value else {
        return Err(invalid(format!("{field}: expected array")));
    };
    let mut domains: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let entry = item
            .as_str()
            .ok_or_else(|| invalid(format!("{field}: expected strings")))?;
        let domain = crate::remote::normalize_domain(entry)
            .map_err(|reason| invalid(format!("{field}: {reason}")))?;
        if domains.contains(&domain) {
            return Err(invalid(format!(
                "{field}: {} is listed twice",
                crate::text::safe(&domain)
            )));
        }
        domains.push(domain);
    }
    Ok(domains)
}

/// Every key of the 0.2.4 flat `[remote]` layout that moved to a sub-table.
fn legacy_remote_keys() -> impl Iterator<Item = &'static str> {
    Flag::ALL.into_iter().filter_map(Flag::legacy_id).chain([
        LEGACY_MAX_REDIRECTS,
        PROTOCOLS,
        ALLOWED_DOMAINS,
    ])
}

/// Write changed Remote settings into `[remote]` and its sub-tables.
///
/// When the file still uses 0.2.4 flat keys, they are removed and every
/// explicit Remote value is written in the new layout, so one save migrates
/// the file.
fn serialize_remote(
    doc: &mut DocumentMut,
    previous: &Revision,
    draft: &Revision,
    comments: &mut String,
) -> io::Result<()> {
    let mut base = previous.clone();
    if let Some(remote) = doc.get_mut(REMOTE).and_then(Item::as_table_like_mut)
        && legacy_remote_keys().any(|key| remote.contains_key(key))
    {
        for key in legacy_remote_keys() {
            remove(remote, key, comments);
        }
        // Treat the moved values as unset so the comparison below rewrites them.
        for flag in Flag::ALL {
            if flag.legacy_id().is_some() || flag.key().is_none() {
                base.values.set_flag(flag, None);
            }
        }
        base.values.set(Scalar::MaxRedirects, None);
        base.domains.clear();
    }
    for flag in Flag::ALL {
        let Some((path, id)) = flag.key() else {
            continue;
        };
        let updated = draft.values.flag_override(flag);
        if base.values.flag_override(flag) != updated {
            let section = table_path(doc.as_table_mut(), path)?;
            match updated {
                Some(enabled) => change(section, id, toml_edit::value(enabled)),
                None => remove(section, id, comments),
            }
        }
    }
    for scalar in remote_scalars() {
        let updated = draft.values.override_value(scalar);
        if base.values.override_value(scalar) != updated {
            let section = table_path(doc.as_table_mut(), scalar.table())?;
            match updated {
                Some(value) => change(section, scalar.id(), toml_edit::value(value as i64)),
                None => remove(section, scalar.id(), comments),
            }
        }
    }
    let protocols =
        |values: Values| [Flag::Http, Flag::Https].map(|flag| values.flag_override(flag));
    if protocols(base.values) != protocols(draft.values) {
        let http = table_path(doc.as_table_mut(), HTTP)?;
        if protocols(draft.values) == [None, None] {
            remove(http, PROTOCOLS, comments);
        } else {
            let mut array = Array::new();
            for (flag, name) in [(Flag::Http, "http"), (Flag::Https, "https")] {
                if draft.values.flag(flag) {
                    array.push(name);
                }
            }
            change(http, PROTOCOLS, toml_edit::value(array));
        }
    }
    for (path, key, before, after) in [
        (HTTP, ALLOWED_DOMAINS, &base.domains, &draft.domains),
        (SSL, SKIP_DOMAINS, &base.skip_domains, &draft.skip_domains),
    ] {
        if before == after {
            continue;
        }
        let section = table_path(doc.as_table_mut(), path)?;
        if after.is_empty() {
            remove(section, key, comments);
        } else {
            let array: Array = after.iter().map(String::as_str).collect();
            change(section, key, toml_edit::value(array));
        }
    }
    Ok(())
}

/// Scalars stored in the Remote tables; [`serialize_remote`] writes them.
fn remote_scalars() -> impl Iterator<Item = Scalar> {
    Scalar::ALL
        .into_iter()
        .filter(|scalar| scalar.table().split('.').next() == Some(REMOTE))
}

/// Find or create the table at a dotted path such as `remote.http.redirects`.
///
/// New tables are implicit, so a parent that only holds sub-tables gets no
/// empty header of its own.
pub(super) fn table_path<'a>(
    root: &'a mut dyn TableLike,
    path: &str,
) -> io::Result<&'a mut dyn TableLike> {
    let mut current = root;
    for name in path.split('.') {
        if !current.contains_key(name) {
            let mut created = toml_edit::Table::new();
            created.set_implicit(true);
            current.insert(name, Item::Table(created));
        }
        current = current
            .get_mut(name)
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| invalid(format!("{path}: expected editable TOML table")))?;
    }
    Ok(current)
}

fn directory(path: &Path) -> io::Result<File> {
    Ok(open(
        path,
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
        Mode::empty(),
    )?
    .into())
}

fn open_named(directory: &File, name: &str) -> io::Result<Option<File>> {
    match openat(
        directory,
        name,
        OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(fd.into())),
        Err(Errno::ENOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn directory_at(parent: &File, name: &str) -> io::Result<File> {
    Ok(openat(
        parent,
        name,
        OFlag::O_RDONLY
            | OFlag::O_DIRECTORY
            | OFlag::O_NOFOLLOW
            | OFlag::O_CLOEXEC
            | OFlag::O_NONBLOCK,
        Mode::empty(),
    )?
    .into())
}

/// Detect edits made to the same inode while a bounded observation was in progress.
fn unchanged(before: &Metadata, after: &Metadata) -> bool {
    Identity::from(before) == Identity::from(after)
        && before.ctime() == after.ctime()
        && before.ctime_nsec() == after.ctime_nsec()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && before.len() == after.len()
}

fn observe(directory: &File, writing: bool) -> io::Result<Base> {
    observe_named(directory, NAME, writing)
}

fn observe_named(directory: &File, name: &str, writing: bool) -> io::Result<Base> {
    let Some(file) = open_named(directory, name)? else {
        return Ok(Base::Missing);
    };
    let attributes = file.metadata()?;
    if !attributes.is_file() {
        return Err(invalid("expected a regular file"));
    }
    if writing && attributes.nlink() != 1 {
        return Err(invalid("refusing to replace a multiply-linked file"));
    }
    let mut bytes = Vec::new();
    (&file).take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("file exceeds 64 KiB"));
    }
    let reopened = open_named(directory, name)?
        .ok_or_else(changed)?
        .metadata()?;
    if !unchanged(&attributes, &file.metadata()?) || !unchanged(&attributes, &reopened) {
        return Err(changed());
    }
    Ok(Base::Present(Arc::new(Observation {
        identity: Identity::from(&attributes),
        bytes: String::from_utf8(bytes).map_err(|_| invalid("file must be UTF-8"))?,
    })))
}

/// Read without taking the writer lock or creating a directory.
pub(crate) fn load(root: &Path) -> Result<(Revision, Base), Failure> {
    let read = || {
        let base = match directory(root) {
            Ok(directory) => observe(&directory, false)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Base::Missing,
            Err(error) => return Err(error),
        };
        Ok((parse(base.bytes())?, base))
    };
    read().map_err(|error| diagnostic(root, error, false))
}

pub(super) fn table<'a>(
    parent: &'a mut dyn TableLike,
    name: &str,
) -> io::Result<&'a mut dyn TableLike> {
    if !parent.contains_key(name) {
        parent.insert(name, Item::Table(toml_edit::Table::new()));
    }
    parent
        .get_mut(name)
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| invalid("expected editable TOML table"))
}

pub(super) fn change(table: &mut dyn TableLike, key: &str, mut item: Item) {
    if let Some(old) = table.get_mut(key) {
        if let (Some(current), Some(replacement)) = (old.as_value(), item.as_value_mut()) {
            *replacement.decor_mut() = current.decor().clone();
        }
        *old = item;
    } else {
        table.insert(key, item);
    }
}

pub(super) fn serialize(base: &Base, draft: &Revision) -> io::Result<String> {
    let previous = parse(base.bytes())?;
    let mut doc = base
        .bytes()
        .parse::<DocumentMut>()
        .map_err(|error| invalid(error.to_string()))?;
    let mut comments = String::new();
    edit_scalars(
        doc.as_table_mut(),
        previous.values,
        draft.values,
        &mut comments,
    )?;
    if previous.values.clipboard_override != draft.values.clipboard_override {
        let clipboard = table(doc.as_table_mut(), "clipboard")?;
        remove(clipboard, "copy_to_system", &mut comments);
        if let Some(mode) = draft.values.clipboard_override {
            change(clipboard, "mode", toml_edit::value(mode.id()));
        } else {
            remove(clipboard, "mode", &mut comments);
        }
    }
    for (key, old, new) in [
        (
            "remote_copy_unit",
            previous.values.remote_copy_unit,
            draft.values.remote_copy_unit,
        ),
        (
            "tmux_timeout_unit",
            previous.values.tmux_timeout_unit,
            draft.values.tmux_timeout_unit,
        ),
    ] {
        if old != new {
            let clipboard = table(doc.as_table_mut(), "clipboard")?;
            if let Some(value) = new {
                change(clipboard, key, toml_edit::value(value.label()));
            } else {
                remove(clipboard, key, &mut comments);
            }
        }
    }
    if previous.values.tmux_copy_all != draft.values.tmux_copy_all {
        let clipboard = table(doc.as_table_mut(), "clipboard")?;
        if let Some(enabled) = draft.values.tmux_copy_all {
            change(clipboard, "tmux_copy_all", toml_edit::value(enabled));
        } else {
            remove(clipboard, "tmux_copy_all", &mut comments);
        }
    }
    if let Some(clipboard) = doc.get_mut("clipboard").and_then(Item::as_table_like_mut) {
        remove(clipboard, RETIRED_LITERAL_PASTE, &mut comments);
    }
    if previous.values.default_line_ending != draft.values.default_line_ending {
        let editor = table(doc.as_table_mut(), "editor")?;
        if let Some(ending) = draft.values.default_line_ending {
            change(
                editor,
                DEFAULT_LINE_ENDING,
                toml_edit::value(ending.label().to_ascii_lowercase()),
            );
        } else {
            remove(editor, DEFAULT_LINE_ENDING, &mut comments);
        }
    }
    // Only non-default values are written, so files stay readable by ede
    // 0.3.0 and older unless numbers are off or relative.
    if previous.values.line_numbers != draft.values.line_numbers {
        let editor = table(doc.as_table_mut(), "editor")?;
        if draft.values.line_numbers() {
            remove(editor, LINE_NUMBERS, &mut comments);
        } else {
            change(editor, LINE_NUMBERS, toml_edit::value(false));
        }
    }
    if previous.values.line_number_style != draft.values.line_number_style {
        let editor = table(doc.as_table_mut(), "editor")?;
        match draft.values.line_number_style() {
            LineNumberStyle::Absolute => remove(editor, LINE_NUMBER_STYLE, &mut comments),
            style => change(editor, LINE_NUMBER_STYLE, toml_edit::value(style.id())),
        }
    }
    // As above: written only when not the default, so older builds keep
    // reading the file until one of these is changed.
    if previous.values.add_caret_click != draft.values.add_caret_click {
        let editor = table(doc.as_table_mut(), "editor")?;
        match draft.values.add_caret_click() {
            AddCaretClick::Ctrl => remove(editor, ADD_CARET_CLICK, &mut comments),
            click => change(editor, ADD_CARET_CLICK, toml_edit::value(click.id())),
        }
    }
    if previous.values.occurrence_hints != draft.values.occurrence_hints {
        let editor = table(doc.as_table_mut(), "editor")?;
        if draft.values.occurrence_hints() {
            remove(editor, OCCURRENCE_HINTS, &mut comments);
        } else {
            change(editor, OCCURRENCE_HINTS, toml_edit::value(false));
        }
    }
    serialize_remote(&mut doc, &previous, draft, &mut comments)?;
    ssh::serialize(&mut doc, &previous.ssh, &draft.ssh, &mut comments)?;
    for (before, after) in previous.map.rows.iter().zip(&draft.map.rows) {
        if before.override_keys == after.override_keys {
            continue;
        }
        let bindings = table(doc.as_table_mut(), "keybindings")?;
        let context = table(bindings, after.context.id())?;
        let id = after.command.id();
        if let Some(chords) = &after.override_keys {
            let mut array = context
                .get(id)
                .and_then(Item::as_array)
                .cloned()
                .unwrap_or_default();
            edit_array(&mut array, chords, &mut comments);
            change(context, id, toml_edit::value(array));
        } else {
            remove(context, id, &mut comments);
        }
    }
    if !comments.is_empty() {
        doc.set_trailing(format!(
            "{}\n{comments}",
            doc.trailing().as_str().unwrap_or("")
        ));
    }
    let bytes = doc.to_string();
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("serialized file exceeds 64 KiB"));
    }
    if parse(&bytes)? != *draft {
        return Err(invalid(
            "serialized file did not reproduce the validated settings",
        ));
    }
    Ok(bytes)
}

fn edit_scalars(
    doc: &mut dyn TableLike,
    previous: Values,
    draft: Values,
    comments: &mut String,
) -> io::Result<()> {
    for setting in Scalar::ALL
        .into_iter()
        .filter(|setting| !remote_scalars().any(|remote| remote == *setting))
    {
        let updated = draft.override_value(setting);
        if previous.override_value(setting) != updated {
            let section = table(doc, setting.table())?;
            if let Some(value) = updated {
                change(section, setting.id(), toml_edit::value(value as i64));
            } else {
                remove(section, setting.id(), comments);
            }
        }
    }
    Ok(())
}

fn edit_array(array: &mut Array, chords: &[super::Chord], comments: &mut String) {
    for (index, chord) in chords.iter().enumerate() {
        let canonical = chord.to_string();
        if index >= array.len() {
            array.push(canonical);
        } else if array
            .get(index)
            .and_then(toml_edit::Value::as_str)
            .and_then(|old| old.parse().ok())
            != Some(*chord)
        {
            array.replace(index, canonical);
        }
    }
    while array.len() > chords.len() {
        collect_decor(array.remove(array.len() - 1).decor(), comments);
    }
}

/// Keep orphaned comments as standalone comments when an override is removed.
pub(super) fn remove(table: &mut dyn TableLike, key: &str, comments: &mut String) {
    if let Some(key) = table.key(key) {
        collect_decor(key.leaf_decor(), comments);
        collect_decor(key.dotted_decor(), comments);
    }
    if let Some(item) = table.remove(key)
        && let Some(value) = item.as_value()
    {
        collect_decor(value.decor(), comments);
        if let Some(array) = value.as_array() {
            for item in array.iter() {
                collect_decor(item.decor(), comments);
            }
            collect_comments(array.trailing(), comments);
        }
    }
}

/// Collect every comment in a removed table or list.
pub(super) fn collect_item(item: &Item, comments: &mut String) {
    if let Some(table) = item.as_table() {
        collect_decor(table.decor(), comments);
    }
    if let Some(tables) = item.as_array_of_tables() {
        for table in tables {
            collect_item(&Item::Table(table.clone()), comments);
        }
    }
    if let Some(value) = item.as_value() {
        collect_decor(value.decor(), comments);
        if let Some(array) = value.as_array() {
            for value in array {
                collect_item(&Item::Value(value.clone()), comments);
            }
            collect_comments(array.trailing(), comments);
        }
    }
    if let Some(table) = item.as_table_like() {
        for (name, item) in table.iter() {
            if let Some(key) = table.key(name) {
                collect_decor(key.leaf_decor(), comments);
                collect_decor(key.dotted_decor(), comments);
            }
            collect_item(item, comments);
        }
    }
}

pub(super) fn collect_decor(decor: &toml_edit::Decor, comments: &mut String) {
    for raw in [decor.prefix(), decor.suffix()].into_iter().flatten() {
        collect_comments(raw, comments);
    }
}

fn collect_comments(raw: &toml_edit::RawString, comments: &mut String) {
    for line in raw.as_str().unwrap_or("").lines() {
        if let Some(comment) = line.trim_start().strip_prefix('#') {
            comments.push('#');
            comments.push_str(comment);
            comments.push('\n');
        }
    }
}

struct Staged<'a> {
    parent: &'a File,
    directory: File,
    name: String,
    file: File,
}

impl<'a> Staged<'a> {
    fn create(parent: &'a File) -> io::Result<Self> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        for _ in 0..32 {
            let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
            let nonce = RandomState::new().hash_one((std::process::id(), serial));
            let name = format!(".config-{nonce:016x}.tmp");
            match mkdirat(parent, name.as_str(), Mode::from_bits_truncate(0o700)) {
                Ok(()) => {}
                Err(Errno::EEXIST) => continue,
                Err(error) => return Err(error.into()),
            }
            let directory = directory_at(parent, &name)?;
            let metadata = directory.metadata()?;
            // SAFETY: geteuid has no preconditions and does not mutate process state.
            let uid = unsafe { nix::libc::geteuid() };
            if metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "settings staging directory must be private",
                ));
            }
            return match openat(
                &directory,
                STAGED_NAME,
                OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC,
                Mode::from_bits_truncate(0o600),
            ) {
                Ok(file) => Ok(Self {
                    parent,
                    directory,
                    name,
                    file: file.into(),
                }),
                Err(error) => {
                    remove_stage_dir(parent, &name, &directory);
                    Err(error.into())
                }
            };
        }
        Err(io::Error::other("could not create a private settings file"))
    }
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        if let (Ok(Some(named)), Ok(staged)) = (
            open_named(&self.directory, STAGED_NAME),
            self.file.metadata(),
        ) && let Ok(named) = named.metadata()
            && same_file(&named, &staged)
        {
            let _ = unlinkat(&self.directory, STAGED_NAME, UnlinkatFlags::NoRemoveDir);
        }
        remove_stage_dir(self.parent, &self.name, &self.directory);
    }
}

fn remove_stage_dir(parent: &File, name: &str, directory: &File) {
    if let Ok(named) = directory_at(parent, name)
        && let (Ok(named), Ok(held)) = (named.metadata(), directory.metadata())
        && same_file(&named, &held)
    {
        let _ = unlinkat(parent, name, UnlinkatFlags::RemoveDir);
    }
}

fn same_file(left: &Metadata, right: &Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn changed() -> io::Error {
    io::Error::other("configuration changed on disk; reload settings before saving")
}

fn lock(directory: &File) -> io::Result<Flock<File>> {
    let file = File::from(openat(
        directory,
        ".config.lock",
        OFlag::O_RDWR | OFlag::O_CREAT | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )?);
    let attributes = file.metadata()?;
    if !attributes.is_file() || attributes.nlink() != 1 {
        return Err(invalid("invalid settings lock file"));
    }
    Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, error)| {
        if error == Errno::EWOULDBLOCK {
            io::Error::other("Busy: another ede instance is saving settings")
        } else {
            error.into()
        }
    })
}

/// Compare, stage, grant, recheck and atomically publish one candidate.
pub(crate) fn save(
    root: &Path,
    base: &Base,
    draft: Revision,
    grant: impl FnOnce() -> bool,
) -> Result<(Revision, Base), Failure> {
    save_with(root, base, draft, grant, || {}, |dir| dir.sync_all())
}

fn save_with(
    root: &Path,
    base: &Base,
    draft: Revision,
    grant: impl FnOnce() -> bool,
    before_publication: impl FnOnce(),
    sync_publication: impl FnOnce(&File) -> io::Result<()>,
) -> Result<(Revision, Base), Failure> {
    let mut published = false;
    let write = || {
        // Validate before a write establishes any new directories or lock files.
        let bytes = serialize(base, &draft)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        let dir = directory(root)?;
        let _lock = lock(&dir)?;
        if observe(&dir, true)? != *base {
            return Err(changed());
        }
        let mut staged = Staged::create(&dir)?;
        staged.file.write_all(bytes.as_bytes())?;
        let mode = match base {
            Base::Missing => 0o600,
            Base::Present(file) => file.identity.mode & 0o7777,
        };
        fchmod(&staged.file, Mode::from_bits_truncate(mode as _))?;
        staged.file.sync_all()?;
        if !grant() {
            return Err(io::Error::other("Settings save cancelled"));
        }
        let staged_metadata = staged.file.metadata()?;
        if staged_metadata.mode() & 0o7777 != mode {
            return Err(io::Error::other(
                "could not preserve settings file permissions",
            ));
        }
        let replacement = Base::Present(Arc::new(Observation {
            identity: Identity::from(&staged_metadata),
            bytes,
        }));
        if observe_named(&staged.directory, STAGED_NAME, true)? != replacement {
            return Err(changed());
        }
        let held = dir.metadata()?;
        if observe(&dir, true)? != *base {
            return Err(changed());
        }
        before_publication();
        let source = open_named(&staged.directory, STAGED_NAME)?
            .ok_or_else(changed)?
            .metadata()?;
        if !unchanged(&staged_metadata, &source) {
            return Err(changed());
        }
        if !same_file(&directory(root)?.metadata()?, &held) {
            return Err(changed());
        }
        if *base == Base::Missing {
            if let Err(error) = linkat(&staged.directory, STAGED_NAME, &dir, NAME, AtFlags::empty())
            {
                return Err(if error == Errno::EEXIST {
                    changed()
                } else {
                    error.into()
                });
            }
        } else {
            renameat(&staged.directory, STAGED_NAME, &dir, NAME)?;
        }
        published = true;
        drop(staged);
        sync_publication(&dir)?;
        if observe(&dir, true)? != replacement {
            return Err(changed());
        }
        let selected = directory(root)?.metadata()?;
        if !same_file(&selected, &held) {
            return Err(changed());
        }
        Ok((draft, replacement))
    };
    write().map_err(|error| diagnostic(root, error, published))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::{PermissionsExt, symlink},
        sync::mpsc,
    };

    fn editing() -> Revision {
        parse("[recovery]\ncheckpoint_interval_seconds = 11\n").unwrap()
    }

    /// A value of the wrong type is refused with the path of the field, so
    /// the person can find it; a TOML syntax error names its line and column.
    #[test]
    fn type_errors_name_the_field() {
        let cases = [
            ("keybindings = 1", "keybindings: expected table"),
            (
                "[keybindings]\neditor = 1",
                "keybindings.editor: expected table",
            ),
            (
                "[keybindings]\nnowhere = {}",
                "keybindings.nowhere: unknown context",
            ),
            (
                "[keybindings.editor]\nselect_all = 'F5'",
                "keybindings.editor.select_all: expected shortcut array",
            ),
            (
                "[keybindings.editor]\nselect_all = [1]",
                "keybindings.editor.select_all: expected shortcut string",
            ),
            ("clipboard = 1", "clipboard: expected table"),
            (
                "[clipboard]\ncopy_to_system = 'yes'",
                "clipboard.copy_to_system: expected boolean",
            ),
            (
                "[clipboard]\ntmux_copy_all = 1",
                "clipboard.tmux_copy_all: expected boolean",
            ),
            (
                "[clipboard]\nunknown = 1",
                "clipboard.unknown: unknown setting",
            ),
            ("editor = 1", "editor: expected table"),
            ("[editor]\nunknown = 1", "editor.unknown: unknown setting"),
            ("recovery = 1", "recovery: expected table"),
            (
                "[recovery]\nunknown = 1",
                "recovery.unknown: unknown setting",
            ),
            ("unknown = 1", "unknown: unknown setting"),
            ("\n\n[editor\n", "line 3, column 8:"),
        ];
        for (text, expected) in cases {
            let error = parse(text).unwrap_err().to_string();
            assert!(error.contains(expected), "{text:?}: {error}");
        }
    }

    /// Explicit workspace bindings only suppress the inherited Settings shortcut.
    #[test]
    fn inherited_settings_shortcut_yields_to_workspace_overrides() {
        use crate::command::Command;
        assert_eq!(
            parse("")
                .unwrap()
                .map
                .shortcuts(Context::Global, Command::Settings),
            "F5"
        );
        let mut config = parse("[keybindings.editor]\nselect_all = ['F5']").unwrap();
        assert_eq!(config.map.shortcuts(Context::Global, Command::Settings), "");
        config
            .map
            .rows
            .iter_mut()
            .find(|row| row.command == Command::SelectAll)
            .unwrap()
            .override_keys = None;
        config.map.revalidate().unwrap();
        assert_eq!(
            config.map.shortcuts(Context::Global, Command::Settings),
            "F5"
        );
        let disjoint = parse("[keybindings.settings]\nreload_settings = ['F5']").unwrap();
        assert_eq!(
            disjoint.map.shortcuts(Context::Global, Command::Settings),
            "F5"
        );
        assert!(parse("[keybindings.global]\nsettings = ['F5']\nquit = ['F5']").is_err());
    }

    /// Old clipboard overrides keep their meaning, including explicit opt-out.
    #[test]
    fn clipboard_modes_parse_without_overriding_legacy_choices() {
        for (setting, mode) in [
            ("", ClipboardMode::Automatic),
            ("mode = \"both\"", ClipboardMode::Automatic),
            ("mode = \"internal\"", ClipboardMode::Internal),
            ("mode = \"system\"", ClipboardMode::Automatic),
            ("copy_to_system = true", ClipboardMode::Automatic),
            ("copy_to_system = false", ClipboardMode::Internal),
        ] {
            let config = format!("[clipboard]\n{setting}");
            assert_eq!(parse(&config).unwrap().values.clipboard_mode(), mode);
        }
        assert!(parse("[clipboard]\nmode = \"auto\"").is_err());
        assert!(parse("[clipboard]\nmode = \"both\"\ncopy_to_system = false").is_err());
    }

    /// An unrelated save preserves the line-ending override, and Restore Defaults clears it.
    #[test]
    fn default_line_ending_preserves_and_restores_settings() {
        let root = tempfile::tempdir().unwrap();
        for ending in [Newline::Lf, Newline::CrLf] {
            let text = format!(
                "[editor]\ndefault_line_ending = {:?} # line ending\n",
                ending.label()
            );
            fs::write(root.path().join("config.toml"), &text).unwrap();
            let (mut draft, base) = load(root.path()).unwrap();
            assert_eq!(draft.values.default_line_ending(), ending);
            draft.values.set(Scalar::Checkpoint, Some(12));
            assert!(serialize(&base, &draft).unwrap().contains(&text));
            let restored = serialize(&base, &Revision::default()).unwrap();
            assert!(!restored.contains(DEFAULT_LINE_ENDING));
            assert!(restored.contains("# line ending"));
        }
        assert!(parse("[editor]\ndefault_line_ending = 'cr'").is_err());
        assert!(parse("[editor]\ndefault_line_ending = true").is_err());
    }

    /// A2/C3: `add_caret_click` and `occurrence_hints` parse and validate.
    /// Saves write only non-default values, remove a key returned to its
    /// default, keep a hand-written default, and preserve comments.
    #[test]
    fn multi_caret_settings_parse_and_save_minimally() {
        let defaults = parse("").unwrap();
        assert_eq!(defaults.values.add_caret_click(), AddCaretClick::Ctrl);
        assert!(defaults.values.occurrence_hints());
        for (value, click) in [
            ("ctrl", AddCaretClick::Ctrl),
            ("Ctrl+Alt", AddCaretClick::CtrlAlt),
            ("ALT", AddCaretClick::Alt),
            ("off", AddCaretClick::Off),
        ] {
            let parsed = parse(&format!(
                "[editor]\nadd_caret_click = '{value}'\noccurrence_hints = false"
            ))
            .unwrap();
            assert_eq!(parsed.values.add_caret_click(), click, "{value}");
            assert!(!parsed.values.occurrence_hints());
        }
        for (text, message) in [
            (
                "[editor]\nadd_caret_click = 'shift'",
                "editor.add_caret_click: expected ctrl, ctrl+alt, alt or off",
            ),
            (
                "[editor]\nadd_caret_click = 'alt+ctrl'",
                "editor.add_caret_click: expected ctrl, ctrl+alt, alt or off",
            ),
            (
                "[editor]\nadd_caret_click = false",
                "editor.add_caret_click: expected ctrl, ctrl+alt, alt or off",
            ),
            (
                "[editor]\noccurrence_hints = 'no'",
                "editor.occurrence_hints: expected boolean",
            ),
            (
                "[editor]\noccurrence_hints = 1",
                "editor.occurrence_hints: expected boolean",
            ),
        ] {
            let error = parse(text).unwrap_err();
            assert!(format!("{error:?}").contains(message), "{text}: {error:?}");
        }

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        fs::write(&path, "# mine\n[editor]\nfind_match_rows = 4 # rows\n").unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        // Non-default values are written.
        draft.values.add_caret_click = Some(AddCaretClick::CtrlAlt);
        draft.values.occurrence_hints = Some(false);
        let written = serialize(&base, &draft).unwrap();
        assert!(
            written.contains("add_caret_click = \"ctrl+alt\""),
            "{written}"
        );
        assert!(written.contains("occurrence_hints = false"), "{written}");
        assert!(written.contains("# mine") && written.contains("# rows"));
        // What was written reads back.
        fs::write(&path, &written).unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        assert_eq!(draft.values.add_caret_click(), AddCaretClick::CtrlAlt);
        assert!(!draft.values.occurrence_hints());
        // Back to the defaults removes both keys.
        draft.values.add_caret_click = None;
        draft.values.occurrence_hints = None;
        let restored = serialize(&base, &draft).unwrap();
        assert!(!restored.contains(ADD_CARET_CLICK), "{restored}");
        assert!(!restored.contains(OCCURRENCE_HINTS), "{restored}");
        assert!(restored.contains("find_match_rows = 4 # rows"));
        // Hand-written defaults stay when nothing changes them.
        fs::write(
            &path,
            "[editor]\nadd_caret_click = \"ctrl\"\noccurrence_hints = true\n",
        )
        .unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft.values.set(Scalar::Checkpoint, Some(9));
        let kept = serialize(&base, &draft).unwrap();
        assert!(kept.contains("add_caret_click = \"ctrl\""), "{kept}");
        assert!(kept.contains("occurrence_hints = true"), "{kept}");
    }

    /// A5: `line_numbers` and `line_number_style` parse and validate. Saves
    /// write only non-default values, remove a key returned to its default,
    /// keep a hand-written default, and preserve comments.
    #[test]
    fn line_number_settings_parse_and_save_minimally() {
        let defaults = parse("").unwrap();
        assert!(defaults.values.line_numbers());
        assert_eq!(
            defaults.values.line_number_style(),
            LineNumberStyle::Absolute
        );
        let parsed =
            parse("[editor]\nline_numbers = false\nline_number_style = 'RELATIVE'").unwrap();
        assert!(!parsed.values.line_numbers());
        assert_eq!(parsed.values.line_number_style(), LineNumberStyle::Relative);
        for (text, message) in [
            (
                "[editor]\nline_numbers = 'no'",
                "editor.line_numbers: expected boolean",
            ),
            (
                "[editor]\nline_numbers = 0",
                "editor.line_numbers: expected boolean",
            ),
            (
                "[editor]\nline_number_style = 'hybrid'",
                "editor.line_number_style: expected absolute or relative",
            ),
            (
                "[editor]\nline_number_style = true",
                "editor.line_number_style: expected absolute or relative",
            ),
        ] {
            let error = parse(text).unwrap_err();
            assert!(format!("{error:?}").contains(message), "{text}: {error:?}");
        }

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        fs::write(&path, "# mine\n[editor]\nfind_match_rows = 4 # rows\n").unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        // Off and Relative are written.
        draft.values.line_numbers = Some(false);
        draft.values.line_number_style = Some(LineNumberStyle::Relative);
        let written = serialize(&base, &draft).unwrap();
        assert!(written.contains("line_numbers = false"), "{written}");
        assert!(
            written.contains("line_number_style = \"relative\""),
            "{written}"
        );
        assert!(written.contains("# mine") && written.contains("# rows"));
        // Back to the defaults removes both keys.
        fs::write(&path, &written).unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft.values.line_numbers = None;
        draft.values.line_number_style = None;
        let restored = serialize(&base, &draft).unwrap();
        assert!(!restored.contains(LINE_NUMBERS), "{restored}");
        assert!(restored.contains("find_match_rows = 4 # rows"));
        // A hand-written default stays when nothing changes it.
        fs::write(&path, "[editor]\nline_numbers = true\n").unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft.values.set(Scalar::Checkpoint, Some(9));
        assert!(
            serialize(&base, &draft)
                .unwrap()
                .contains("line_numbers = true")
        );
    }

    /// `[remote.http.ssl]` is off and empty by default, validates its list
    /// like Allowed domains, round-trips, and 0.2.5 files load unchanged.
    #[test]
    fn ssl_skip_settings_parse_validate_and_round_trip() {
        let defaults = parse("").unwrap().remote_policy();
        assert!(!defaults.skip_verification && defaults.skip_domains.is_empty());

        let text = "[remote.http]\nallowed_domains = ['example.com']\n\n\
                    [remote.http.ssl]\nskip_verification = true # lab only\n\
                    domains = ['Dev.Example.com', '*.lab.test']\n";
        let parsed = parse(text).unwrap();
        let policy = parsed.remote_policy();
        assert!(policy.skip_verification);
        assert_eq!(policy.skip_domains, ["dev.example.com", "lab.test"]);
        assert_eq!(policy.domains, ["example.com"]);

        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("config.toml"), text).unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft.values.set_flag(Flag::SkipVerification, Some(false));
        draft.skip_domains = vec!["new.test".into()];
        let saved = serialize(&base, &draft).unwrap();
        assert!(
            saved.contains("skip_verification = false # lab only"),
            "{saved}"
        );
        assert!(saved.contains(r#"domains = ["new.test"]"#), "{saved}");
        assert!(
            saved.contains("allowed_domains = ['example.com']"),
            "{saved}"
        );
        assert_eq!(parse(&saved).unwrap(), draft);
        let restored = serialize(&base, &Revision::default()).unwrap();
        assert_eq!(parse(&restored).unwrap(), Revision::default());

        // A new file gets only the table that changed.
        let fresh = Revision {
            skip_domains: vec!["a.test".into()],
            ..Revision::default()
        };
        let saved = serialize(&Base::Missing, &fresh).unwrap();
        assert_eq!(saved.trim(), "[remote.http.ssl]\ndomains = [\"a.test\"]");

        for (bad, field) in [
            (
                "[remote.http.ssl]\nskip_verification = 1",
                "remote.http.ssl.skip_verification",
            ),
            (
                "[remote.http.ssl]\ndomains = 'a.test'",
                "remote.http.ssl.domains",
            ),
            (
                "[remote.http.ssl]\ndomains = ['https://a.test']",
                "remote.http.ssl.domains",
            ),
            (
                "[remote.http.ssl]\ndomains = ['a.test', 'A.test']",
                "listed twice",
            ),
            (
                "[remote.http.ssl]\nverify = false",
                "remote.http.ssl.verify",
            ),
            ("[remote.http]\nssl = 1", "remote.http.ssl"),
            (
                "[remote]\nskip_verification = true",
                "remote.skip_verification",
            ),
        ] {
            let error = parse(bad).unwrap_err().to_string();
            assert!(error.contains(field), "{bad}: {error}");
        }
    }

    /// Remote settings parse, default securely, and round-trip without losing comments.
    #[test]
    fn remote_settings_parse_validate_and_round_trip() {
        let defaults = parse("").unwrap();
        let policy = defaults.remote_policy();
        assert!(!policy.enabled);
        assert!(policy.http && policy.https && policy.follow_redirects);
        assert_eq!(policy.max_redirects, 5);
        assert!(!policy.leave_domains && !policy.https_to_http);
        assert!(policy.domains.is_empty());
        assert!(!defaults.values.flag(Flag::PollEnabled));
        assert_eq!(defaults.values.poll_delay().as_secs(), 60);

        let text = "[remote]\nenabled = true # opt in\n\n\
                    [remote.polling]\nenabled = true\ndelay_seconds = 15\n\n\
                    [remote.http]\nprotocols = ['https']\n\
                    allowed_domains = ['Zeta.example', '*.api.test', 'bücher.example']\n\n\
                    [remote.http.redirects]\nmax = 7\nhttps_to_http = true\n";
        let parsed = parse(text).unwrap();
        let policy = parsed.remote_policy();
        assert!(policy.enabled && policy.https && !policy.http);
        assert_eq!(policy.max_redirects, 7);
        assert!(policy.https_to_http && !policy.leave_domains);
        assert_eq!(
            policy.domains,
            ["zeta.example", "api.test", "xn--bcher-kva.example"],
            "entries keep the file order"
        );
        assert!(parsed.values.flag(Flag::PollEnabled));
        assert_eq!(parsed.values.poll_delay().as_secs(), 15);

        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("config.toml"), text).unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft.values.set_flag(Flag::Http, Some(true));
        draft.values.set_flag(Flag::LeaveDomains, Some(true));
        draft.values.set_flag(Flag::HttpsToHttp, None);
        draft.values.set(Scalar::PollDelay, Some(10_000));
        draft.domains = vec!["new.org".into(), "other.org".into()];
        let saved = serialize(&base, &draft).unwrap();
        assert!(saved.contains("# opt in"), "{saved}");
        assert!(saved.contains("delay_seconds = 10000"), "{saved}");
        assert!(
            saved.contains(r#"protocols = ["http", "https"]"#),
            "{saved}"
        );
        assert!(saved.contains("leave_allowed_domains = true"), "{saved}");
        assert!(!saved.contains("https_to_http"), "{saved}");
        assert!(
            saved.contains(r#"allowed_domains = ["new.org", "other.org"]"#),
            "{saved}"
        );
        assert_eq!(parse(&saved).unwrap(), draft);
        let restored = serialize(&base, &Revision::default()).unwrap();
        assert_eq!(parse(&restored).unwrap(), Revision::default());
        assert!(!restored.contains(ALLOWED_DOMAINS));

        for (bad, field) in [
            ("[remote]\nenabled = 'yes'", "remote.enabled"),
            (
                "[remote.http]\nprotocols = ['ftp']",
                "remote.http.protocols",
            ),
            (
                "[remote.http]\nprotocols = ['http', 'http']",
                "remote.http.protocols",
            ),
            ("[remote.http]\nprotocols = 'http'", "remote.http.protocols"),
            (
                "[remote.http.redirects]\nmax = 0",
                "remote.http.redirects.max",
            ),
            (
                "[remote.http.redirects]\nmax = 21",
                "remote.http.redirects.max",
            ),
            (
                "[remote.polling]\ndelay_seconds = 9",
                "remote.polling.delay_seconds",
            ),
            (
                "[remote.polling]\ndelay_seconds = 10001",
                "remote.polling.delay_seconds",
            ),
            ("[remote.polling]\nenabled = 1", "remote.polling.enabled"),
            (
                "[remote.http]\nallowed_domains = ['http://example.com']",
                "remote.http.allowed_domains",
            ),
            (
                "[remote.http]\nallowed_domains = [1]",
                "remote.http.allowed_domains",
            ),
            (
                "[remote.http]\nallowed_domains = ['a.com', 'A.com']",
                "a.com is listed twice",
            ),
            ("[remote]\npoll = true", "remote.poll"),
            ("[remote]\npolling = true", "remote.polling"),
            (
                "[remote.http.redirects]\nfollow_redirects = true",
                "unknown",
            ),
            ("remote = 1", "remote"),
            (
                "[remote]\nmax_redirects = 3\n[remote.http.redirects]\nmax = 4",
                "keep only one",
            ),
            (
                "[remote]\nallowed_domains = ['a.com']\n[remote.http]\nallowed_domains = []",
                "keep only one",
            ),
            (
                "[remote]\nfollow_redirects = false\n[remote.http.redirects]\nfollow = true",
                "keep only one",
            ),
        ] {
            let error = parse(bad).unwrap_err().to_string();
            assert!(error.contains(field), "{bad}: {error}");
        }
        assert!(
            !parse("[remote.http]\nprotocols = []")
                .unwrap()
                .remote_policy()
                .http
        );
    }

    /// A 0.2.4 flat `[remote]` table loads, and the next save moves it to the new layout.
    #[test]
    fn flat_remote_settings_from_0_2_4_load_and_migrate_on_save() {
        let text = "[remote]\nenabled = true # opt in\nprotocols = ['https']\n\
                    follow_redirects = false\nmax_redirects = 7\n\
                    redirects_leave_allowed_domains = true\nredirects_https_to_http = true\n\
                    allowed_domains = ['b.com', 'a.com'] # mine\n";
        let parsed = parse(text).unwrap();
        let policy = parsed.remote_policy();
        assert!(policy.enabled && policy.https && !policy.http);
        assert!(!policy.follow_redirects && policy.leave_domains && policy.https_to_http);
        assert_eq!(policy.max_redirects, 7);
        assert_eq!(policy.domains, ["b.com", "a.com"]);

        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("config.toml"), text).unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft.values.set_flag(Flag::PollEnabled, Some(true));
        let saved = serialize(&base, &draft).unwrap();
        assert_eq!(parse(&saved).unwrap(), draft, "{saved}");
        for legacy in [
            "follow_redirects",
            "max_redirects",
            "redirects_leave_allowed_domains",
            "redirects_https_to_http",
        ] {
            assert!(!saved.contains(legacy), "{legacy} stayed: {saved}");
        }
        let doc: Table = saved.parse().unwrap();
        let remote = doc["remote"].as_table().unwrap();
        assert_eq!(remote["enabled"].as_bool(), Some(true));
        assert!(!remote.contains_key(PROTOCOLS) && !remote.contains_key(ALLOWED_DOMAINS));
        let http = remote["http"].as_table().unwrap();
        assert_eq!(http[PROTOCOLS].as_array().unwrap().len(), 1);
        assert_eq!(http[ALLOWED_DOMAINS].as_array().unwrap().len(), 2);
        let redirects = http["redirects"].as_table().unwrap();
        assert_eq!(redirects["follow"].as_bool(), Some(false));
        assert_eq!(redirects["max"].as_integer(), Some(7));
        assert_eq!(redirects["leave_allowed_domains"].as_bool(), Some(true));
        assert_eq!(redirects["https_to_http"].as_bool(), Some(true));
        assert_eq!(remote["polling"]["enabled"].as_bool(), Some(true));
        assert!(saved.contains("# opt in"), "{saved}");
        assert!(
            saved.contains("# mine"),
            "comments of moved keys are kept: {saved}"
        );

        // A new file gets no empty `[remote]` header for sub-tables alone.
        let mut draft = Revision::default();
        draft.values.set(Scalar::PollDelay, Some(30));
        let saved = serialize(&Base::Missing, &draft).unwrap();
        assert_eq!(saved.trim(), "[remote.polling]\ndelay_seconds = 30");
    }

    /// Migrate the old draft key without dropping an existing private clipboard preference.
    #[test]
    fn retired_paste_setting_preserves_other_settings() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("config.toml"),
            "[clipboard]\nmode = 'internal'\nliteral_terminal_paste = true # old draft\n",
        )
        .unwrap();
        let (draft, base) = load(root.path()).unwrap();
        assert_eq!(draft.values.clipboard_mode(), ClipboardMode::Internal);
        assert_eq!(draft.values.default_line_ending(), Newline::Lf);
        let migrated = serialize(&base, &draft).unwrap();
        assert!(!migrated.contains(RETIRED_LITERAL_PASTE));
        assert!(migrated.contains("# old draft"));
        assert_eq!(parse(&migrated).unwrap(), draft);
    }

    #[test]
    fn clipboard_settings_validate_units_types_and_overflow() {
        let valid = parse(
            "[clipboard]\nremote_copy_limit = 12\nremote_copy_unit = 'KB'\n\
             tmux_timeout = 3\ntmux_timeout_unit = 's'\ntmux_copy_all = true\n",
        );
        assert!(valid.is_ok(), "{valid:?}");
        for (entry, key) in [
            ("remote_copy_limit = -10", "remote_copy_limit"),
            ("remote_copy_limit = 0", "remote_copy_limit"),
            ("remote_copy_limit = 1.5", "remote_copy_limit"),
            ("remote_copy_unit = 'TB'", "remote_copy_unit"),
            (
                "remote_copy_limit = 9223372036854775807",
                "remote_copy_limit",
            ),
            ("tmux_timeout = -1", "tmux_timeout"),
            (
                "tmux_timeout = 9223372036854775807\ntmux_timeout_unit = 's'",
                "tmux_timeout",
            ),
            ("tmux_timeout_unit = 'minutes'", "tmux_timeout_unit"),
            ("tmux_copy_all = 'true'", "tmux_copy_all"),
        ] {
            let error = parse(&format!("[clipboard]\n{entry}")).unwrap_err();
            assert!(
                error.to_string().contains(&format!("clipboard.{key}:")),
                "{error}"
            );
        }
    }

    /// Each clipboard choice is written under its stable name, a legacy
    /// `copy_to_system` is migrated, and Restore Defaults removes every
    /// clipboard override while keeping its comments.
    #[test]
    fn clipboard_choices_serialize_migrate_and_restore_defaults() {
        for (mode, id) in [
            (ClipboardMode::Automatic, "both"),
            (ClipboardMode::Internal, "internal"),
        ] {
            let mut draft = Revision::default();
            draft.values.clipboard_override = Some(mode);
            let bytes = serialize(&Base::Missing, &draft).unwrap();
            assert!(bytes.contains(&format!("mode = \"{id}\"")), "{bytes}");
            assert_eq!(parse(&bytes).unwrap().values.clipboard_mode(), mode);
        }
        let mut draft = Revision::default();
        draft.values.remote_copy_unit = Some(ClipboardUnit::Kb);
        draft.values.tmux_timeout_unit = Some(ClipboardUnit::Millisecond);
        draft.values.tmux_copy_all = Some(false);
        let bytes = serialize(&Base::Missing, &draft).unwrap();
        for entry in [
            "remote_copy_unit = \"KB\"",
            "tmux_timeout_unit = \"ms\"",
            "tmux_copy_all = false",
        ] {
            assert!(bytes.contains(entry), "missing {entry} in {bytes}");
        }

        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(NAME),
            "[clipboard]\ncopy_to_system = false # legacy\n",
        )
        .unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft.values.clipboard_override = Some(ClipboardMode::Automatic);
        let migrated = serialize(&base, &draft).unwrap();
        assert!(!migrated.contains("copy_to_system"), "{migrated}");
        assert!(migrated.contains("mode = \"both\"") && migrated.contains("# legacy"));

        fs::write(
            root.path().join(NAME),
            concat!(
                "[clipboard]\nmode = 'internal' # mode\n",
                "remote_copy_limit = 12 # limit\nremote_copy_unit = 'KB' # remote unit\n",
                "tmux_timeout = 3 # timeout\ntmux_timeout_unit = 's' # tmux unit\n",
                "tmux_copy_all = true # all\n",
            ),
        )
        .unwrap();
        let (_, base) = load(root.path()).unwrap();
        let restored = serialize(&base, &Revision::default()).unwrap();
        for key in [
            "mode =",
            "remote_copy_limit",
            "remote_copy_unit",
            "tmux_timeout",
            "tmux_copy_all",
        ] {
            assert!(!restored.contains(key), "{key} survived in {restored}");
        }
        for comment in ["# mode", "# remote unit", "# tmux unit", "# all"] {
            assert!(restored.contains(comment), "lost {comment} in {restored}");
        }
        assert_eq!(parse(&restored).unwrap(), Revision::default());
    }

    /// A changed chord is replaced in place: its neighbours keep their
    /// spelling and every comment stays.
    #[test]
    fn changed_chords_are_replaced_in_place() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(NAME),
            "[keybindings.global]\nsave = [\n 'Ctrl+S', # primary\n 'f9', # alternate\n] # choices\n",
        )
        .unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft
            .map
            .set_override(
                Context::Global,
                "save",
                vec!["Ctrl+Alt+F2".parse().unwrap(), "F9".parse().unwrap()],
            )
            .unwrap();
        draft.map.revalidate().unwrap();
        let output = serialize(&base, &draft).unwrap();
        assert!(!output.contains("Ctrl+S"), "{output}");
        let replaced = output.find("Ctrl+Alt+F2").expect("replacement chord");
        let kept = output
            .find("'f9'")
            .expect("unchanged chord keeps its spelling");
        assert!(replaced < kept, "{output}");
        for comment in ["# primary", "# alternate", "# choices"] {
            assert!(output.contains(comment), "lost {comment} in {output}");
        }
        assert_eq!(parse(&output).unwrap(), draft);
    }

    /// A save may produce exactly 64 KiB, never more.
    #[test]
    fn serialized_settings_are_bounded_to_64_kib() {
        let root = tempfile::tempdir().unwrap();
        let head = "[recovery]\ncheckpoint_interval_seconds = 11\n";
        let padding = "x".repeat(LIMIT as usize - head.len() - 2);
        fs::write(root.path().join(NAME), format!("{head}#{padding}\n")).unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft.values.set(Scalar::Checkpoint, Some(12));
        assert_eq!(serialize(&base, &draft).unwrap().len() as u64, LIMIT);
        draft.values.set(Scalar::Checkpoint, Some(123));
        let error = serialize(&base, &draft).unwrap_err();
        assert!(error.to_string().contains("exceeds 64 KiB"), "{error}");
    }

    #[test]
    fn full_schema_rejects_invalid_values_and_resolves_complete_effective_bindings() {
        for scalar in Scalar::ALL
            .into_iter()
            .filter(|scalar| scalar.table() != "clipboard")
        {
            for valid in [scalar.minimum(), scalar.maximum()] {
                let text = format!("[{}]\n{} = {valid}", scalar.table(), scalar.id());
                assert_eq!(parse(&text).unwrap().values.get(scalar), valid);
            }
            for bad in [
                (scalar.minimum() - 1).to_string(),
                (scalar.maximum() + 1).to_string(),
                "-1".into(),
                "1.0".into(),
                "'1'".into(),
            ] {
                assert!(
                    parse(&format!("[{}]\n{} = {bad}", scalar.table(), scalar.id()))
                        .unwrap_err()
                        .to_string()
                        .contains(scalar.id())
                );
            }
        }
        for (text, error) in [
            ("[recovery\n", "line 1, column"),
            ("foo = 1", "unknown setting"),
            ("[keybindings.invalid]\nsave = ['F9']", "unknown context"),
            ("[keybindings.editor]\nsave = ['F9']", "unknown command"),
            ("[keybindings.global]\nsave = 3", "expected shortcut array"),
            (
                "[keybindings.global]\nsave = [9]",
                "expected shortcut string",
            ),
            (
                "[keybindings.global]\nsave = ['Shift+A']",
                "reserved for typing",
            ),
            (
                "[keybindings.global]\nsave = ['Cmd+S','Super+s']",
                "conflicts with save",
            ),
            (
                "[keybindings.global]\nsave = ['F6']",
                "conflicts with global.save",
            ),
            (
                "[keybindings.global]\nquit = ['Cmd+Q']",
                "Quit requires a portable shortcut",
            ),
            (
                "[keybindings.settings]\nactivate = []",
                "Activate requires a portable shortcut",
            ),
            (
                "[keybindings.search]\nfocus_editor = ['Ctrl+H']",
                "conflicts with global.replace",
            ),
            (
                "[keybindings.global]\nsave = ['F9','F9','F9','F9','F9','F9','F9','F9','F9']",
                "at most eight",
            ),
        ] {
            let diagnostic = parse(text).unwrap_err().to_string();
            assert!(diagnostic.contains(error), "{text:?}: {diagnostic:?}");
        }
        let valid = parse("[keybindings.global]\nreload_settings = []\nsave = ['F9']\n[keybindings.picker]\nactivate = ['Ctrl+O']").unwrap();
        assert_eq!(
            valid
                .map
                .shortcuts(Context::Global, crate::command::Command::ReloadSettings),
            ""
        );
        assert_eq!(
            valid
                .map
                .shortcuts(Context::Global, crate::command::Command::Save),
            "F9"
        );
        assert_eq!(
            valid
                .map
                .shortcuts(Context::Picker, crate::command::Command::Activate),
            "Ctrl+O"
        );
        assert!(parse("[keybindings.global]\nsave = ['F4']\nsave_as = ['Ctrl+S']").is_ok());
    }

    #[test]
    fn bounded_regular_no_follow_reads_and_safe_diagnostics() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("config-\x1b");
        let path = root.join(NAME);
        assert_eq!(load(&root).unwrap().1, Base::Missing);
        assert!(!root.exists());
        fs::create_dir(&root).unwrap();
        symlink(root.join("unavailable"), &path).unwrap();
        let diag = load(&root).unwrap_err().message;
        assert!(!diag.contains('\x1b'));
        assert!(diag.contains("config-\\u{1b}"));
        fs::remove_file(&path).unwrap();
        nix::unistd::mkfifo(&path, Mode::S_IRUSR).unwrap();
        assert!(load(&root).unwrap_err().message.contains("regular file"));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(load(&root).unwrap_err().message.contains("regular file"));
        fs::remove_dir(&path).unwrap();
        fs::write(&path, vec![b' '; LIMIT as usize]).unwrap();
        assert!(load(&root).is_ok());
        fs::write(&path, vec![b' '; LIMIT as usize + 1]).unwrap();
        assert!(load(&root).unwrap_err().message.contains("64 KiB"));
        fs::write(&path, b"\xff").unwrap();
        assert!(load(&root).unwrap_err().message.contains("UTF-8"));
    }

    /// A configuration directory that is a regular file (itself or as a
    /// parent) is an error, never an absent file, and a save leaves it.
    #[test]
    fn a_config_directory_that_is_a_file_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("ede");
        fs::write(&file, "not a directory").unwrap();
        for root in [file.clone(), file.join("nested")] {
            let failure = load(&root).unwrap_err();
            assert!(!failure.uncertain);
            assert!(
                failure.message.contains("ot a directory"),
                "{}",
                failure.message
            );
            let failure = save(&root, &Base::Missing, editing(), || {
                panic!("a save into a file reached the grant")
            })
            .unwrap_err();
            assert!(!failure.uncertain, "{}", failure.message);
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "not a directory");
    }

    /// Restores a path's permission bits when dropped, even after a failed
    /// assertion, so the temporary directory can be removed.
    struct RestoreMode(std::path::PathBuf, u32);

    impl RestoreMode {
        fn set(path: &Path, mode: u32) -> Self {
            let previous = fs::metadata(path).unwrap().permissions().mode() & 0o7777;
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            Self(path.to_owned(), previous)
        }
    }

    impl Drop for RestoreMode {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(self.1));
        }
    }

    /// An unreadable settings file or directory is reported, not taken as
    /// absent, and a save publishes nothing. Root ignores permissions, so
    /// this check needs an ordinary user (as on CI).
    #[test]
    fn unreadable_settings_are_reported_not_ignored() {
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("ede");
        fs::create_dir(&root).unwrap();
        let original = "[recovery]\ncheckpoint_interval_seconds = 11\n";
        fs::write(root.join(NAME), original).unwrap();
        let (_, base) = load(&root).unwrap();
        for locked in [root.join(NAME), root.clone()] {
            let _restore = RestoreMode::set(&locked, 0o000);
            let failure = load(&root).unwrap_err();
            assert!(
                failure.message.contains("ermission denied"),
                "{}",
                failure.message
            );
            let mut draft = editing();
            draft.values.set(Scalar::Checkpoint, Some(12));
            let failure = save(&root, &base, draft, || {
                panic!("an unreadable base reached the grant")
            })
            .unwrap_err();
            assert!(!failure.uncertain, "{}", failure.message);
        }
        assert_eq!(fs::read_to_string(root.join(NAME)).unwrap(), original);
        assert_eq!(load(&root).unwrap().1, base);
    }

    #[test]
    fn saved_edits_keep_comments_unrelated_entries_and_modes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(NAME);
        let original = concat!(
            "# profile\n[recovery]\n# cadence rationale\ncheckpoint_interval_seconds = 5 # cadence\n",
            "[keybindings.global]\n# save rationale\nsave = [\n 'Ctrl+S',\n # alternate key\n 'F9',\n] # choices\n",
            "open = ['Ctrl+O'] # leave this spelling\n",
        );
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        draft.values.set(Scalar::Checkpoint, None);
        draft
            .map
            .set_override(Context::Global, "save", vec!["Ctrl+S".parse().unwrap()])
            .unwrap();
        draft.map.revalidate().unwrap();
        let (applied, new_base) = save(root.path(), &base, draft.clone(), || true).unwrap();
        assert_eq!((applied, new_base), load(root.path()).unwrap());
        let output = fs::read_to_string(&path).unwrap();
        for comment in [
            "# profile",
            "# cadence rationale",
            "# cadence",
            "# save rationale",
            "# alternate key",
            "# choices",
        ] {
            assert!(output.contains(comment), "missing {comment} in {output}");
        }
        assert!(output.contains("open = ['Ctrl+O'] # leave this spelling"));
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
        assert_eq!(parse(&output).unwrap(), draft);

        let new = root.path().join("new");
        let (applied, base) = save(&new, &Base::Missing, editing(), || true).unwrap();
        assert_eq!((applied, base), load(&new).unwrap());
        assert_eq!(fs::metadata(new.join(NAME)).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn initial_guard_refuses_changes_that_precede_opening_the_draft() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(NAME);
        let prior = "# original\n";
        fs::write(&path, prior).unwrap();
        let (_, base) = load(root.path()).unwrap();
        fs::write(&path, "# external edit before opening draft\n").unwrap();
        let tried = save(root.path(), &base, editing(), || {
            panic!("stale draft reached grant")
        });
        assert!(tried.unwrap_err().message.contains("changed on disk"));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# external edit before opening draft\n"
        );
    }

    #[test]
    fn final_guard_keeps_external_changes_and_discards_unpublished_temporary_files() {
        for change in [
            "bytes",
            "mode",
            "hardlink",
            "symlink",
            "replaced",
            "created",
            "directory",
        ] {
            let parent = tempfile::tempdir().unwrap();
            let root = parent.path().join("ede");
            fs::create_dir(&root).unwrap();
            let path = root.join(NAME);
            if change != "created" {
                fs::write(&path, "# unchanged\n").unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            }
            let (_, base) = load(&root).unwrap();
            let (ready, staged) = mpsc::sync_channel(0);
            let (release, wait) = mpsc::sync_channel(0);
            std::thread::scope(|scope| {
                let write = scope.spawn(|| {
                    save(&root, &base, editing(), move || {
                        ready.send(()).unwrap();
                        wait.recv_timeout(crate::test_support::timeout()).unwrap();
                        true
                    })
                });
                staged.recv_timeout(crate::test_support::timeout()).unwrap();
                let before = match change {
                    "bytes" => {
                        fs::write(&path, "# new bytes\n").unwrap();
                        "# new bytes\n"
                    }
                    "mode" => {
                        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
                        "# unchanged\n"
                    }
                    "hardlink" => {
                        fs::hard_link(&path, root.join("alias")).unwrap();
                        "# unchanged\n"
                    }
                    "symlink" => {
                        fs::rename(&path, root.join("target")).unwrap();
                        symlink(root.join("target"), &path).unwrap();
                        "# unchanged\n"
                    }
                    "replaced" => {
                        fs::rename(&path, root.join("previous")).unwrap();
                        fs::write(&path, "# unchanged\n").unwrap();
                        "# unchanged\n"
                    }
                    "created" => {
                        fs::write(&path, "# newly created\n").unwrap();
                        "# newly created\n"
                    }
                    "directory" => {
                        fs::rename(&root, parent.path().join("parked")).unwrap();
                        fs::create_dir(&root).unwrap();
                        fs::write(&path, "# new directory\n").unwrap();
                        "# new directory\n"
                    }
                    _ => unreachable!(),
                };
                release.send(()).unwrap();
                let result = write.join().unwrap();
                assert_eq!(
                    fs::read_to_string(&path).unwrap(),
                    before,
                    "{change}: external file changed"
                );
                assert!(
                    !result.unwrap_err().uncertain,
                    "{change}: published before noticing change"
                );
                if change == "mode" {
                    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
                }
                let stage_dir = if change == "directory" {
                    parent.path().join("parked")
                } else {
                    root.clone()
                };
                for entry in fs::read_dir(stage_dir).unwrap() {
                    assert!(
                        !entry
                            .unwrap()
                            .file_name()
                            .to_string_lossy()
                            .ends_with(".tmp")
                    );
                }
            });
        }
    }

    #[test]
    fn lock_contention_and_revoked_grant_never_publish() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(NAME);
        fs::write(&path, "# before\n").unwrap();
        let (_, base) = load(root.path()).unwrap();
        let dir = directory(root.path()).unwrap();
        let guard = lock(&dir).unwrap();
        assert!(
            save(root.path(), &base, editing(), || panic!(
                "busy writer reached grant"
            ))
            .unwrap_err()
            .message
            .contains("Busy")
        );
        drop(guard);
        let cancelled = save(root.path(), &base, editing(), || false).unwrap_err();
        assert!(cancelled.message.contains("cancelled"));
        assert!(!cancelled.uncertain);
        assert_eq!(fs::read_to_string(&path).unwrap(), "# before\n");
    }

    #[test]
    fn failure_after_publish_reports_uncertainty() {
        let root = tempfile::tempdir().unwrap();
        let failed = save_with(
            root.path(),
            &Base::Missing,
            editing(),
            || true,
            || {},
            |_| Err(io::Error::other("injected directory sync failure")),
        )
        .unwrap_err();
        assert!(failed.uncertain);
        assert!(failed.message.contains("file may have changed"));
        assert_eq!(load(root.path()).unwrap().0, editing());
    }

    #[test]
    fn publication_from_absence_never_clobbers_a_new_name() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(NAME);
        let result = save_with(
            root.path(),
            &Base::Missing,
            editing(),
            || true,
            || {
                fs::write(&path, "# created after check\n").unwrap();
            },
            |_| Ok(()),
        );
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "# created after check\n",
            "no-clobber publication replaced a new file"
        );
        assert!(!result.unwrap_err().uncertain);
    }

    #[test]
    fn staged_bytes_stay_private_and_cannot_change_before_publication() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(NAME);
        fs::write(&path, "# original\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
        let (_, base) = load(root.path()).unwrap();
        let result = save_with(
            root.path(),
            &base,
            editing(),
            || true,
            || {
                let temp = fs::read_dir(root.path())
                    .unwrap()
                    .filter_map(Result::ok)
                    .find(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
                    .unwrap();
                assert!(
                    temp.file_type().unwrap().is_dir(),
                    "the candidate must be in a private directory"
                );
                assert_eq!(temp.metadata().unwrap().mode() & 0o777, 0o700);
                fs::write(temp.path().join(STAGED_NAME), "# unvalidated replacement\n").unwrap();
            },
            |_| Ok(()),
        );
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "# original\n",
            "unvalidated staged bytes reached the destination"
        );
        assert!(!result.unwrap_err().uncertain);
    }
}
