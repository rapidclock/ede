//! `[ssh]` in the settings file: the targets that ede stores, and the Global
//! options. The rules for both are in [`crate::ssh::options`].
//!
//! ```toml
//! [ssh]
//! drop_silent_after_seconds = 45
//!
//! [ssh.options]
//! IdentityFile = ["~/.ssh/id_work", "~/.ssh/id_ed25519"]
//!
//! [[ssh.targets]]
//! name = "buildbox"
//! host = "buildbox.lan"
//! port = 22
//! user = "rt"
//! drop_silent_after_seconds = 20
//!
//! [ssh.targets.options]
//! ProxyJump = "bastion"
//! ```

use super::{
    Revision, Scalar,
    file::{change, collect_item, invalid, remove, table, table_path},
};
use crate::ssh::{
    options::{
        Config, Options, Origin, Part, Scope, TARGETS, Target, adds_up, check_host, check_name,
        check_user, same_key,
    },
    probe::Refusal,
};
use std::io;
use toml::Value;
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, TableLike};

const TABLE: &str = "ssh";
const OPTIONS: &str = "options";
const TARGET_LIST: &str = "targets";
const NAME: &str = "name";
const HOST: &str = "host";
const PORT: &str = "port";
const USER: &str = "user";

/// The SSH settings, except the general drop time, which is a
/// [`Scalar`](super::Scalar) like every other number.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Ssh {
    /// Used for every connection unless something else sets the option.
    pub options: Options,
    /// In the order of the file.
    pub targets: Vec<Target>,
}

impl Ssh {
    /// The target of this name, in any letters: two names that differ only in
    /// those are too easily mixed up.
    pub(crate) fn find(&self, name: &str) -> Option<usize> {
        self.targets
            .iter()
            .position(|target| target.name.eq_ignore_ascii_case(name))
    }
}

impl Revision {
    /// What `ssh` is to be given for these settings.
    pub(crate) fn ssh_config(&self) -> Config {
        Config {
            targets: self.ssh.targets.clone(),
            options: self.ssh.options.clone(),
            drop_after: self.values.get(Scalar::DropSilent),
        }
    }
}

/// The message for a refusal of `ssh`, with the row that it is about.
pub(super) fn describe(refusal: &Refusal, config: &Config) -> String {
    let Some(Origin { target, part }) = &refusal.origin else {
        return refusal.text.clone();
    };
    let options = match target {
        Some(name) => config
            .targets
            .iter()
            .find(|target| target.name == *name)
            .map(|target| &target.options),
        None => Some(&config.options),
    };
    let row = match part {
        Part::Whole => None,
        Part::Host => Some("Host"),
        Part::Port => Some("Port"),
        Part::User => Some("User"),
        Part::DropAfter => Some(Scalar::DropSilent.label()),
        Part::Option(slot) => options
            .and_then(|options| options.at(*slot))
            .map(|(key, _)| key),
    };
    let place = target.as_deref().unwrap_or("Global Options");
    match row {
        Some(row) => format!("{place} · {row}: {}", refusal.text),
        None => format!("{place}: {}", refusal.text),
    }
}

/// Read the `ssh` table. An error names the key.
pub(super) fn parse(value: Value, settings: &mut Revision) -> io::Result<()> {
    let Value::Table(entries) = value else {
        return Err(invalid(format!("{TABLE}: expected table")));
    };
    for (key, value) in entries {
        let field = format!("{TABLE}.{key}");
        match key.as_str() {
            OPTIONS => settings.ssh.options = parse_options(&field, value, Scope::Global)?,
            TARGET_LIST => {
                let Value::Array(items) = value else {
                    return Err(invalid(format!("{field}: expected array of tables")));
                };
                if items.len() > TARGETS {
                    return Err(invalid(format!("{field}: at most {TARGETS} targets")));
                }
                for (index, item) in items.into_iter().enumerate() {
                    let target = parse_target(&field, index, item)?;
                    if settings.ssh.find(&target.name).is_some() {
                        return Err(invalid(format!(
                            "{field}: the name {} is used twice",
                            target.name
                        )));
                    }
                    settings.ssh.targets.push(target);
                }
            }
            _ if key == Scalar::DropSilent.id() => {
                let seconds = parse_drop(&field, &value)?;
                settings.values.set(Scalar::DropSilent, Some(seconds));
            }
            _ => return Err(invalid(format!("{field}: unknown setting"))),
        }
    }
    Ok(())
}

fn parse_drop(field: &str, value: &Value) -> io::Result<u64> {
    let scalar = Scalar::DropSilent;
    value
        .as_integer()
        .and_then(|seconds| u64::try_from(seconds).ok())
        .filter(|seconds| (scalar.minimum()..=scalar.maximum()).contains(seconds))
        .ok_or_else(|| {
            invalid(format!(
                "{field}: expected an integer from {} to {}",
                scalar.minimum(),
                scalar.maximum()
            ))
        })
}

fn parse_target(list: &str, index: usize, value: Value) -> io::Result<Target> {
    // Until the name is known, the place in the list tells which one it is.
    let place = format!("{list}[{}]", index + 1);
    let Value::Table(entries) = value else {
        return Err(invalid(format!("{place}: expected table")));
    };
    let name = entries
        .get(NAME)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("{place}.{NAME}: expected string")))?;
    check_name(name).map_err(|reason| invalid(format!("{place}.{NAME}: {reason}")))?;
    let mut target = Target {
        name: name.to_owned(),
        ..Target::default()
    };
    let place = format!("{list}.{name}");
    for (key, value) in entries {
        let field = format!("{place}.{key}");
        let text = |check: fn(&str) -> Result<(), String>| {
            let text = value
                .as_str()
                .ok_or_else(|| invalid(format!("{field}: expected string")))?;
            check(text).map_err(|reason| invalid(format!("{field}: {reason}")))?;
            Ok::<_, io::Error>(Some(text.to_owned()))
        };
        match key.as_str() {
            NAME => {}
            HOST => target.host = text(check_host)?,
            USER => target.user = text(check_user)?,
            PORT => {
                let port = value
                    .as_integer()
                    .and_then(|port| u16::try_from(port).ok())
                    .filter(|port| *port != 0)
                    .ok_or_else(|| {
                        invalid(format!("{field}: expected an integer from 1 to 65535"))
                    })?;
                target.port = Some(port);
            }
            OPTIONS => target.options = parse_options(&field, value, Scope::Target)?,
            _ if key == Scalar::DropSilent.id() => {
                target.drop_after = Some(parse_drop(&field, &value)?);
            }
            _ => return Err(invalid(format!("{field}: unknown setting"))),
        }
    }
    Ok(target)
}

fn parse_options(field: &str, value: Value, scope: Scope) -> io::Result<Options> {
    let Value::Table(entries) = value else {
        return Err(invalid(format!("{field}: expected table")));
    };
    let mut options = Options::default();
    for (key, value) in entries {
        let field = format!("{field}.{key}");
        if options.first(&key).is_some() {
            return Err(invalid(format!("{field}: the option is set twice")));
        }
        let mut add = |value: &Value, expected: &str| {
            let value = value
                .as_str()
                .ok_or_else(|| invalid(format!("{field}: expected {expected}")))?;
            options
                .add(&key, value, scope)
                .map_err(|reason| invalid(format!("{field}: {reason}")))
        };
        match &value {
            Value::Array(values) if adds_up(&key) && !values.is_empty() => {
                for value in values {
                    add(value, "strings")?;
                }
            }
            value if adds_up(&key) => {
                add(value, "a string or an array of strings")?;
            }
            value => {
                add(value, "a string")?;
            }
        }
    }
    Ok(options)
}

/// Write what changed between `previous`, which `doc` holds, and `draft`.
/// Everything else in the file stays as it is. The general drop time is
/// written with the other numbers.
pub(super) fn serialize(
    doc: &mut DocumentMut,
    previous: &Ssh,
    draft: &Ssh,
    comments: &mut String,
) -> io::Result<()> {
    if previous.options != draft.options {
        let ssh = table_path(doc.as_table_mut(), TABLE)?;
        write_options(ssh, &previous.options, &draft.options, comments)?;
    }
    if previous.targets != draft.targets {
        let ssh = table_path(doc.as_table_mut(), TABLE)?;
        write_targets(ssh, &previous.targets, &draft.targets, comments)?;
    }
    Ok(())
}

/// Write the `options` table in `parent`.
fn write_options(
    parent: &mut dyn TableLike,
    previous: &Options,
    draft: &Options,
    comments: &mut String,
) -> io::Result<()> {
    if draft.settings().is_empty() {
        if let Some(item) = parent.remove(OPTIONS) {
            collect_item(&item, comments);
        }
        return Ok(());
    }
    if !parent.contains_key(OPTIONS) {
        // A list in `parent` that is written as `[[…]]` or `[…]` gets a table
        // of the same kind; within braces it becomes one in braces.
        parent.insert(OPTIONS, Item::Table(toml_edit::Table::new()));
    }
    let options = table(parent, OPTIONS)?;
    for old in previous.settings() {
        // The same letters too: a key can not be renamed in its place.
        if !draft.settings().iter().any(|new| new.key == old.key) {
            remove(options, &old.key, comments);
        }
    }
    for new in draft.settings() {
        if previous.settings().contains(new) {
            continue;
        }
        let value = match &new.values[..] {
            [value] => toml_edit::value(value),
            values => toml_edit::value(values.iter().map(String::as_str).collect::<Array>()),
        };
        change(options, &new.key, value);
    }
    Ok(())
}

/// Which target of `previous` each one of `draft` was. The answer keeps the
/// order of `previous`, so that the tables in the file can keep theirs.
///
/// A name in other letters is the same target. One whose name is new was
/// renamed when nothing was added or removed, and is otherwise a new one.
fn sources(previous: &[Target], draft: &[Target]) -> Vec<Option<usize>> {
    let find = |list: &[Target], name: &str| {
        list.iter()
            .position(|target| target.name.eq_ignore_ascii_case(name))
    };
    let mut next = 0;
    draft
        .iter()
        .enumerate()
        .map(|(index, target)| {
            let source = find(previous, &target.name).or_else(|| {
                (previous.len() == draft.len() && find(draft, &previous[index].name).is_none())
                    .then_some(index)
            });
            let source = source.filter(|source| *source >= next)?;
            next = source + 1;
            Some(source)
        })
        .collect()
}

/// Write the `targets` list in `ssh`.
fn write_targets(
    ssh: &mut dyn TableLike,
    previous: &[Target],
    draft: &[Target],
    comments: &mut String,
) -> io::Result<()> {
    let unexpected = || invalid("ssh.targets: expected editable TOML tables");
    if draft.is_empty() {
        if let Some(item) = ssh.remove(TARGET_LIST) {
            collect_item(&item, comments);
        }
        return Ok(());
    }
    if !ssh.contains_key(TARGET_LIST) {
        ssh.insert(TARGET_LIST, Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let sources = sources(previous, draft);
    let entries = draft.iter().zip(&sources);
    let mut removed = (0..previous.len()).filter(|index| !sources.contains(&Some(*index)));
    match ssh.get_mut(TARGET_LIST).ok_or_else(unexpected)? {
        Item::ArrayOfTables(list) => {
            let old = std::mem::take(list);
            for (target, source) in entries {
                let mut entry = source
                    .map(|index| old.get(index).cloned().ok_or_else(unexpected))
                    .transpose()?
                    .unwrap_or_default();
                let before = source.map(|index| &previous[index]);
                write_target(&mut entry, before, target, comments)?;
                list.push(entry);
            }
            removed
                .try_for_each(|index| {
                    collect_item(&Item::Table(old.get(index)?.clone()), comments);
                    Some(())
                })
                .ok_or_else(unexpected)
        }
        Item::Value(toml_edit::Value::Array(list)) => {
            let old: Vec<_> = list.iter().cloned().collect();
            list.clear();
            for (target, source) in entries {
                let Some(index) = *source else {
                    let mut entry = InlineTable::new();
                    write_target(&mut entry, None, target, comments)?;
                    list.push(entry);
                    continue;
                };
                let mut entry = old.get(index).cloned().ok_or_else(unexpected)?;
                let table = entry.as_inline_table_mut().ok_or_else(unexpected)?;
                write_target(table, Some(&previous[index]), target, comments)?;
                list.push_formatted(entry);
            }
            removed
                .try_for_each(|index| {
                    collect_item(&Item::Value(old.get(index)?.clone()), comments);
                    Some(())
                })
                .ok_or_else(unexpected)
        }
        _ => Err(unexpected()),
    }
}

/// Write what `draft` changes in the table of one target. Without a
/// `previous` one the table is new.
fn write_target(
    entry: &mut dyn TableLike,
    previous: Option<&Target>,
    draft: &Target,
    comments: &mut String,
) -> io::Result<()> {
    let empty = Target::default();
    let previous = previous.unwrap_or(&empty);
    let text = |value: &Option<String>| value.as_deref().map(toml_edit::value);
    let number = |value: Option<u64>| value.map(|value| toml_edit::value(value as i64));
    for (key, before, after) in [
        (
            NAME,
            text(&Some(previous.name.clone())),
            text(&Some(draft.name.clone())),
        ),
        (HOST, text(&previous.host), text(&draft.host)),
        (
            PORT,
            number(previous.port.map(u64::from)),
            number(draft.port.map(u64::from)),
        ),
        (USER, text(&previous.user), text(&draft.user)),
        (
            Scalar::DropSilent.id(),
            number(previous.drop_after),
            number(draft.drop_after),
        ),
    ] {
        let shown = |item: &Option<Item>| item.as_ref().map(ToString::to_string);
        if shown(&before) == shown(&after) {
            continue;
        }
        match after {
            Some(value) => change(entry, key, value),
            None => remove(entry, key, comments),
        }
    }
    if previous.options != draft.options {
        write_options(entry, &previous.options, &draft.options, comments)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::file::{load, parse, serialize};
    use super::*;
    use crate::ssh::options::Slot;
    use std::fs;

    const FULL: &str = r#"# before
[ssh]
drop_silent_after_seconds = 60 # a minute

# for all
[ssh.options]
AddKeysToAgent = "yes" # agent
identityFile = ["~/.ssh/id_work", "~/.ssh/id_ed25519"]

# the first
[[ssh.targets]]
name = "buildbox" # mine
host = "buildbox.lan"
port = 22
user = "rt"
drop_silent_after_seconds = 20

[ssh.targets.options]
IdentityFile = "~/.ssh/id_ed25519"
ProxyJump = "bastion" # via

# the second
[[ssh.targets]]
name = "nas"

[editor]
find_match_rows = 4 # rows
"#;

    /// What the settings read, what they are changed to, and what is saved.
    fn saved(text: &str, change: impl FnOnce(&mut Revision)) -> String {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("config.toml"), text).unwrap();
        let (mut draft, base) = load(root.path()).unwrap();
        change(&mut draft);
        serialize(&base, &draft).unwrap()
    }

    /// C10: every field is read, and written back as it was.
    #[test]
    fn every_field_goes_around() {
        let read = parse(FULL).unwrap();
        assert_eq!(read.values.get(Scalar::DropSilent), 60);
        assert_eq!(read.ssh.options.first("addkeystoagent"), Some("yes"));
        assert_eq!(read.ssh.options.values().count(), 3);
        let target = &read.ssh.targets[0];
        assert_eq!(target.name, "buildbox");
        assert_eq!(target.address(), "rt@buildbox.lan:22");
        assert_eq!(target.drop_after, Some(20));
        assert_eq!(target.options.first("ProxyJump"), Some("bastion"));
        assert_eq!(read.ssh.targets[1].name, "nas");
        assert_eq!(read.ssh.find("NAS"), Some(1));
        assert_eq!(saved(FULL, |_| {}), FULL);
        let config = read.ssh_config();
        assert_eq!(config.drop_after, 60);
        assert_eq!(config.targets.len(), 2);

        // From nothing, and back to nothing.
        let written = saved("", |draft| *draft = read.clone());
        assert_eq!(parse(&written).unwrap(), read);
        assert_eq!(
            saved(&written, |draft| *draft = Revision::default()).trim(),
            "[editor]\n\n[ssh]"
        );
        assert_eq!(
            saved("", |draft| {
                draft.ssh.targets.push(Target {
                    name: "a".into(),
                    port: Some(2222),
                    options: read.ssh.targets[0].options.clone(),
                    ..Target::default()
                });
            }),
            "[[ssh.targets]]\nname = \"a\"\nport = 2222\n\n[ssh.targets.options]\n\
             IdentityFile = \"~/.ssh/id_ed25519\"\nProxyJump = \"bastion\"\n"
        );
    }

    /// C10: a change touches its own line. Comments and other tables stay.
    #[test]
    fn a_change_leaves_the_rest_of_the_file() {
        let read = parse(FULL).unwrap();
        for (from, to, change) in [
            (
                "port = 22\n",
                "port = 2222\n",
                (|ssh| ssh.targets[0].port = Some(2222)) as fn(&mut Ssh),
            ),
            ("user = \"rt\"\n", "", |ssh| ssh.targets[0].user = None),
            ("\"buildbox\" # mine", "\"box\" # mine", |ssh| {
                ssh.targets[0].name = "box".into();
            }),
            (
                "name = \"nas\"\n",
                "name = \"nas\"\nhost = \"n\"\n",
                |ssh| {
                    ssh.targets[1].host = Some("n".into());
                },
            ),
            ("\"bastion\" # via", "\"b\" # via", |ssh| {
                let options = &mut ssh.targets[0].options;
                options.set_first("ProxyJump", Some("b")).unwrap();
            }),
            (
                "[\"~/.ssh/id_work\", \"~/.ssh/id_ed25519\"]",
                "\"~/.ssh/id_ed25519\"",
                |ssh| {
                    ssh.options.remove(Slot {
                        setting: 1,
                        value: 0,
                    });
                },
            ),
        ] {
            assert_eq!(FULL.matches(from).count(), 1, "{from}");
            let expected = FULL.replace(from, to);
            assert_eq!(saved(FULL, |draft| change(&mut draft.ssh)), expected);
        }
        // The new one comes after the last, before what follows in the file.
        let written = saved(FULL, |draft| {
            draft.ssh.targets.push(Target {
                name: "new".into(),
                ..Target::default()
            });
        });
        let expected = FULL.replace(
            "name = \"nas\"\n",
            "name = \"nas\"\n\n[[ssh.targets]]\nname = \"new\"\n",
        );
        assert_eq!(written, expected);
        // A comment of a target that is removed is kept at the end.
        let written = saved(FULL, |draft| {
            draft.ssh.targets.remove(0);
        });
        assert_eq!(parse(&written).unwrap().ssh.targets, read.ssh.targets[1..]);
        assert!(!written.contains("buildbox"));
        for comment in [
            "# before",
            "# for all",
            "# second",
            "# the first",
            "# mine",
            "# via",
        ] {
            let expected = usize::from(comment != "# second");
            assert_eq!(written.matches(comment).count(), expected, "{comment}");
        }
        assert!(written.contains("# the second\n[[ssh.targets]]\nname = \"nas\"\n"));
        // An option in other letters is the same option.
        let written = saved(FULL, |draft| {
            let slot = Slot {
                setting: 0,
                value: 0,
            };
            let options = &mut draft.ssh.options;
            options
                .replace(slot, "addKeysToAgent", "yes", Scope::Global)
                .unwrap();
        });
        assert!(written.contains("addKeysToAgent = \"yes\"\n"), "{written}");
        assert!(written.contains("# agent") && !written.contains("AddKeys"));
    }

    /// C10: several changes at once: one target renamed and changed, one
    /// removed, one added.
    #[test]
    fn many_changes_at_once() {
        let written = saved(FULL, |draft| {
            let targets = &mut draft.ssh.targets;
            targets.remove(0);
            targets[0].name = "NAS".into();
            targets[0].drop_after = Some(5);
            targets.push(Target {
                name: "buildbox".into(),
                ..Target::default()
            });
            draft.ssh.options = Options::default();
            draft.values.set(Scalar::DropSilent, None);
        });
        let read = parse(&written).unwrap();
        let names: Vec<_> = read.ssh.targets.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["NAS", "buildbox"]);
        assert!(!written.contains("[ssh.options]"));
        assert!(written.contains("find_match_rows = 4 # rows"));
        assert!(written.contains("# the second\n[[ssh.targets]]\nname = \"NAS\"\n"));
        // Other names in the same two places are other targets.
        let written = saved(FULL, |draft| {
            let targets = &mut draft.ssh.targets;
            targets.swap(0, 1);
            targets[0].name = "x".into();
        });
        let names: Vec<_> = parse(&written).unwrap().ssh.targets;
        assert_eq!((&*names[0].name, &*names[1].name), ("x", "buildbox"));
        // The general drop time goes into a table of its own, which TOML
        // allows before and after the targets.
        let written = saved("[[ssh.targets]]\nname = \"a\"\n", |draft| {
            draft.values.set(Scalar::DropSilent, Some(9));
        });
        assert_eq!(
            written,
            "[ssh]\ndrop_silent_after_seconds = 9\n[[ssh.targets]]\nname = \"a\"\n"
        );
    }

    /// C10: files that were written by hand in the other forms that TOML has.
    #[test]
    fn other_forms_of_toml_can_be_edited() {
        for text in [
            "ssh = { drop_silent_after_seconds = 9, options = { Compression = \"yes\" }, \
             targets = [{ name = \"a\", options = { IdentityFile = [\"x\"] } }, { name = \"b\" }] }\n",
            "[ssh]\noptions.Compression = \"yes\"\ntargets = [\n  # one\n  { name = \"a\" }, # two\n  \
             { name = \"b\", port = 1 },\n]\n",
            "ssh.options.Compression = \"yes\"\nssh.targets = [{ name = \"a\" }, { name = \"b\" }]\n",
        ] {
            let read = parse(text).unwrap();
            assert_eq!(read.ssh.targets.len(), 2, "{text}");
            assert_eq!(saved(text, |_| {}), text);
            // Every kind of change; `serialize` itself compares what it wrote
            // with the draft.
            for change in [
                (|ssh| ssh.targets[0].port = Some(7)) as fn(&mut Ssh),
                |ssh| ssh.targets[1].name = "c".into(),
                |ssh| ssh.targets[1].options.set_first("MACs", Some("m")).unwrap(),
                |ssh| ssh.targets[0].options = Options::default(),
                |ssh| drop(ssh.targets.remove(0)),
                |ssh| drop(ssh.targets.remove(1)),
                |ssh| ssh.targets.clear(),
                |ssh| {
                    ssh.targets.push(Target {
                        name: "new".into(),
                        options: ssh.options.clone(),
                        ..Target::default()
                    })
                },
                |ssh| ssh.options = Options::default(),
                |ssh| ssh.options.set_first("IdentityFile", Some("k")).unwrap(),
                |ssh| *ssh = Ssh::default(),
            ] {
                let written = saved(text, |draft| change(&mut draft.ssh));
                assert_eq!(
                    written.matches("# one").count(),
                    text.matches("# one").count(),
                    "{written}"
                );
            }
        }
    }

    /// C10: a file that breaks a rule is refused, and the message names the
    /// key.
    #[test]
    fn a_broken_rule_is_named() {
        for (text, expected) in [
            ("ssh = 1", "ssh: expected table"),
            ("[ssh]\nfoo = 1", "ssh.foo: unknown setting"),
            (
                "[ssh]\ndrop_silent_after_seconds = 4",
                "ssh.drop_silent_after_seconds: expected an integer from 5 to 3600",
            ),
            (
                "[ssh]\ndrop_silent_after_seconds = \"45\"",
                "ssh.drop_silent_after_seconds: expected an integer from 5 to 3600",
            ),
            ("[ssh]\noptions = []", "ssh.options: expected table"),
            (
                "[ssh.options]\nPort = 22",
                "ssh.options.Port: expected a string",
            ),
            (
                "[ssh.options]\nCiphers = [\"a\"]",
                "ssh.options.Ciphers: expected a string",
            ),
            (
                "[ssh.options]\nSendEnv = []",
                "ssh.options.SendEnv: expected a string or an array of strings",
            ),
            (
                "[ssh.options]\nSendEnv = [1]",
                "ssh.options.SendEnv: expected strings",
            ),
            (
                "[ssh.options]\nCiphers = \"a\"\nciphers = \"b\"",
                "ssh.options.ciphers: the option is set twice",
            ),
            (
                "[ssh.options]\nremotecommand = \"x\"",
                "ssh.options.remotecommand: ede sets remotecommand itself for its connections.",
            ),
            (
                "[ssh.options]\nCiphers = \"a\\nHost *\"",
                "ssh.options.Ciphers: A value is one line of text",
            ),
            (
                "[ssh.options]\n\"a b\" = \"c\"",
                "ssh.options.a b: The key is an ssh option: a letter, then letters and digits",
            ),
            (
                "[ssh]\ntargets = {}",
                "ssh.targets: expected array of tables",
            ),
            ("[ssh]\ntargets = [1]", "ssh.targets[1]: expected table"),
            (
                "[[ssh.targets]]\nname = \"a\"\n[[ssh.targets]]\nhost = \"b\"",
                "ssh.targets[2].name: expected string",
            ),
            (
                "[[ssh.targets]]\nname = \"-a\"",
                "ssh.targets[1].name: A name has",
            ),
            (
                "[[ssh.targets]]\nname = \"a\"\n[[ssh.targets]]\nname = \"A\"",
                "ssh.targets: the name A is used twice",
            ),
            (
                "[[ssh.targets]]\nname = \"a\"\nport = 0",
                "ssh.targets.a.port: expected an integer from 1 to 65535",
            ),
            (
                "[[ssh.targets]]\nname = \"a\"\nport = 65536",
                "ssh.targets.a.port: expected an integer from 1 to 65535",
            ),
            (
                "[[ssh.targets]]\nname = \"a\"\nhost = 1",
                "ssh.targets.a.host: expected string",
            ),
            (
                "[[ssh.targets]]\nname = \"a\"\nhost = \"[::1]\"",
                "ssh.targets.a.host: A host is",
            ),
            (
                "[[ssh.targets]]\nname = \"a\"\nuser = \"\"",
                "ssh.targets.a.user: A user has",
            ),
            (
                "[[ssh.targets]]\nname = \"a\"\npassword = \"x\"",
                "ssh.targets.a.password: unknown setting",
            ),
            (
                "[[ssh.targets]]\nname = \"a\"\ndrop_silent_after_seconds = 3601",
                "ssh.targets.a.drop_silent_after_seconds: expected an integer from 5 to 3600",
            ),
            (
                "[[ssh.targets]]\nname = \"a\"\n[ssh.targets.options]\nPort = \"1\"",
                "ssh.targets.a.options.Port: Use the Port row of the target.",
            ),
        ] {
            let error = parse(text).unwrap_err().to_string();
            assert!(error.starts_with(expected), "{text:?}: {error}");
        }
        let many = |count| -> String {
            (0..count)
                .map(|index| format!("[[ssh.targets]]\nname = \"t{index}\"\n"))
                .collect()
        };
        assert_eq!(parse(&many(TARGETS)).unwrap().ssh.targets.len(), TARGETS);
        assert_eq!(
            parse(&many(TARGETS + 1)).unwrap_err().to_string(),
            "ssh.targets: at most 256 targets"
        );
    }

    /// The message for the bottom of Settings leads to the row.
    #[test]
    fn a_refusal_names_its_row() {
        let config = parse(FULL).unwrap().ssh_config();
        let text = |target: Option<&str>, part| {
            describe(
                &Refusal {
                    origin: Some(Origin {
                        target: target.map(Into::into),
                        part,
                    }),
                    text: "ssh: no".into(),
                },
                &config,
            )
        };
        let slot = |setting| Part::Option(Slot { setting, value: 0 });
        assert_eq!(
            text(Some("buildbox"), slot(1)),
            "buildbox · ProxyJump: ssh: no"
        );
        assert_eq!(text(Some("nas"), Part::Port), "nas · Port: ssh: no");
        assert_eq!(text(Some("nas"), Part::Whole), "nas: ssh: no");
        assert_eq!(
            text(None, slot(0)),
            "Global Options · AddKeysToAgent: ssh: no"
        );
        let whole = Refusal {
            origin: None,
            text: "ssh: no".into(),
        };
        assert_eq!(describe(&whole, &config), "ssh: no");
    }
}
