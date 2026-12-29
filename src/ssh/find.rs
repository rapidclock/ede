//! Picks the files of folders on the server that can hold a text, with the
//! server's own `find` and `grep`.
//!
//! What is picked is only a choice of what to read: whether a file holds the
//! text is for the one who reads it to say. So the choice can be too large,
//! and must never be too small.
//!
//! `find` follows no links. A `find` that does comes to a folder once for each
//! way that leads there, and links between folders make these too many. It
//! names the links, and whoever asks says which other folders to walk.

use super::command::{Allowed, Commands, Heard, Listener, Ran, SHORTLY, quoted, quoted_bytes};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    ffi::{OsStr, OsString},
    hash::{DefaultHasher, Hash, Hasher},
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// The characters outside ASCII that ede's matcher takes for a letter from A to
/// Z when it ignores case, which `grep` does not do in its simplest setting.
const FOLDED: [(char, char); 2] = [('s', '\u{17f}'), ('k', '\u{212a}')];

/// What `find` leaves out by its name: Git's own files, and with this also
/// everything hidden. The name of a folder that is walked is `.`, because its
/// path is given with `/.` at the end.
const GIT: &str = r"\( -name .git \) -prune";
const HIDDEN: &str = r"\( -name .git -o -name '.*' ! -name . \) -prune";
/// Files that a system makes while they are read, and that have no end, or none
/// before something happens: in `/proc` the messages of the system and the
/// memory of each program, in `/sys` what AppArmor and the kernel's own records
/// tell. A file of no bytes holds no text anywhere else. They are told as a
/// `grep` would that can not read them, but not an ordinary `revision`.
const ENDLESS: &str = r#"-type f -size 0 \( -name kmsg -o -name pagemap -o -name revision -o -name 'trace_pipe*' \) \
    -exec sh -c 'for f do case $f in
      /sys/*|/./sys/*|*/kmsg|*/pagemap|*/trace_pipe*) printf "grep: %s: Not read\n" "$f" >&2;;
    esac; done' sh {} +"#;

/// The most bytes that the programs may print, and the most that one part of
/// that can have. No path is nearly as long.
const OUTPUT: usize = 64 << 20;
const PART: usize = 1 << 20;
/// The most bytes of a text that `grep` looks for. That of GNU gets ready for a
/// text of 40,000 bytes in five seconds, and for a longer one in the square of
/// that.
const TEXT: usize = 1000;

/// Says what the programs of the server can do. Each line comes from what works.
///
/// `/dev/null` is a tree of one entry, with nothing to walk through.
const ABOUT_TOOLS: &str = r#"( LC_ALL=C; export LC_ALL; unset GREP_OPTIONS
  cd -P -- /. && echo "cd $PWD"
  find /dev/null \( -name .git -o -name '.*' ! -name . \) -prune -o \
    -type l -exec sh -c 'echo "$0" "$@"' link {} + -o \
    ! -type f ! -size +32768 -exec sh -c 'echo "$0" "$@"' find {} +
  find -L /dev/null -prune ! -type f ! -size +32768 -exec sh -c 'echo "$0" "$@"' through {} +
  [ -n "$(echo x | grep -l -F -i -e y -e X)" ] && echo grep
  exec true )"#;

/// Whether the programs that printed this are of use.
fn can_pick(output: &[u8]) -> bool {
    let lines: Vec<_> = output.split(|byte| *byte == b'\n').collect();
    ["cd /", "find /dev/null", "through /dev/null", "grep"]
        .iter()
        .all(|line| lines.contains(&line.as_bytes()))
}

/// Which files to pick.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pick<'a> {
    /// The opened folder. Nothing is picked when it can not be entered.
    pub(crate) folder: &'a Path,
    /// Some of the names that the file transfer shows in it. When most of them
    /// are not there for the programs, this is another folder for them.
    pub(crate) names: &'a [OsString],
    pub(crate) show_hidden: bool,
    /// Larger files are left out.
    pub(crate) largest: u64,
    pub(crate) literal: &'a str,
    pub(crate) match_case: bool,
}

/// How a walk ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Picked {
    /// Everything was handed over.
    All,
    /// The programs ended before that, or one did not do all it had to, for a
    /// reason that is not known.
    Part,
    /// The programs of this server can not do it, or do not come to the opened
    /// folder. What was handed over is not all, and is of no use.
    Unable,
    /// It was not wanted any more, or the connection ended.
    Stopped,
    /// Whoever takes it had enough, or the programs printed too much.
    Enough,
}

/// Something in a folder that was walked: the full path of that folder, and
/// the path from there.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Spot<'a> {
    pub(crate) root: &'a Path,
    pub(crate) name: &'a Path,
}

/// What a link leads to that leads to a folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Target<'a> {
    /// The full path of the folder.
    pub(crate) real: &'a Path,
    /// The lowest folder above it that can not be listed, so that a walk that
    /// starts there or above does not come to it.
    pub(crate) closed: Option<&'a Path>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Found<'a> {
    /// A file that can hold the text, or a link to one.
    File(Spot<'a>),
    /// A link to a folder. Nothing walks through it.
    Link(Spot<'a>, Target<'a>),
}

/// What `grep` is to look for so that no file is missed that holds the text.
/// Nothing when `grep` can not be asked.
fn patterns(literal: &str, match_case: bool) -> Option<Vec<String>> {
    if !match_case && !literal.is_ascii() {
        return None;
    }
    // `grep` looks at each line for itself. A text of several lines is in no
    // file without its longest one.
    let line = literal
        .split('\n')
        .max_by_key(|line| line.len())
        .expect("a text has at least one line");
    // Nor without the start of it.
    let line = &line[..line.floor_char_boundary(TEXT)];
    let mut patterns = vec![line.to_owned()];
    if !match_case {
        let lower = line.to_ascii_lowercase();
        let folded = FOLDED.iter().filter(|(letter, _)| lower.contains(*letter));
        patterns.extend(folded.map(|(_, other)| other.to_string()));
    }
    Some(patterns)
}

/// What a line of the error output says.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Said<'a> {
    /// It is not from `find` or `grep`, or of no concern.
    Nothing,
    /// This one file or folder could not be read.
    Unread(&'a [u8]),
    /// It gave another program more names than the system lets through. The
    /// `find` of BusyBox leaves no room for a large environment.
    Crowded,
    /// The program could not go on.
    Failed,
}

fn said(line: &[u8]) -> Said<'_> {
    let Some(end) = memchr::memchr(b':', line) else {
        return Said::Nothing;
    };
    let program = line[..end].rsplit(|byte| *byte == b'/').next();
    if !matches!(program, Some(b"find" | b"grep")) {
        return Said::Nothing;
    }
    let about = line[end + 1..].trim_ascii_start();
    let end = memchr::memmem::rfind(about, b": ").unwrap_or(about.len());
    let (path, reason) = about.split_at(end);
    // Some put the path in quotes.
    let quoted = path.strip_prefix(b"'").or(path.strip_prefix(b"`"));
    let quoted = quoted.map(|path| path.strip_suffix(b"'").unwrap_or(path));
    let path = quoted.unwrap_or(path);
    if reason.ends_with(b"Argument list too long") {
        Said::Crowded
    } else if !path.starts_with(b"/") {
        Said::Failed
    } else if reason.ends_with(b"No such file or directory") {
        // It has gone meanwhile.
        Said::Nothing
    } else {
        Said::Unread(path)
    }
}

/// Takes the output of a walk apart. It has these parts, each with a NUL at its
/// end:
///
/// - `//f` and `//l`: a `grep` starts to name files, or links to files. Each
///   name ends with a line break.
/// - `//w`: links are looked at.
/// - `//d`, and then a link to a folder, the full path of the folder, which is
///   empty when it can not be entered, and the folder above it that can not be
///   listed, if there is one.
/// - `//e`: what was started last has done all of its work.
///
/// No path has two slashes in a row, and only that of a walked folder is
/// followed by `/./`. So a name with a line break is told from two names.
struct Reader<'a> {
    /// The full paths of the folders that are walked, without the slash that
    /// is all of `/`.
    roots: HashSet<&'a [u8]>,
    /// The longest one of these.
    longest: usize,
    /// The start of a part that is not whole yet.
    rest: Vec<u8>,
    /// Where the end of it is looked for next.
    seen: usize,
    /// Whether names of files are read.
    is_naming: bool,
    /// How many of the programs that were started have not said that they did
    /// their work.
    open: usize,
    is_broken: bool,
    /// The hashes of the links to a folder that can not be entered.
    closed: Vec<u64>,
}

impl<'a> Reader<'a> {
    fn new(roots: &'a [PathBuf]) -> Self {
        let roots: HashSet<_> = roots.iter().map(|root| without_slash(root)).collect();
        Self {
            longest: roots.iter().map(|root| root.len()).max().unwrap_or(0),
            roots,
            rest: Vec::new(),
            seen: 0,
            is_naming: false,
            open: 0,
            is_broken: false,
            closed: Vec::new(),
        }
    }

    /// Whether all programs did their work.
    fn is_whole(&self) -> bool {
        !self.is_broken && self.open == 0 && self.rest.is_empty()
    }

    /// False when nobody wants more, or when it makes no sense any more.
    fn read(&mut self, bytes: &[u8], take: &mut dyn FnMut(Found) -> bool) -> bool {
        let mut rest = std::mem::take(&mut self.rest);
        rest.extend_from_slice(bytes);
        let mut start = 0;
        while let Some(length) = self.length(&rest[start..]) {
            let part = &rest[start..start + length];
            start += length;
            self.seen = 0;
            match self.found(part) {
                Ok(Some(found)) if !take(found) => return false,
                Ok(_) => {}
                Err(Broken) => {
                    self.is_broken = true;
                    return false;
                }
            }
        }
        rest.drain(..start);
        self.is_broken = rest.len() > PART;
        self.rest = rest;
        !self.is_broken
    }

    /// How long the part is that `text` starts with, once that is known.
    fn length(&mut self, text: &[u8]) -> Option<usize> {
        if text.starts_with(b"//") {
            // That of a link to a folder has three more.
            let ends = if text.get(2)? == &b'd' { 4 } else { 1 };
            let end = memchr::memchr_iter(0, text).nth(ends - 1)?;
            return Some(end + 1);
        }
        while let Some(end) = memchr::memchr(b'\n', &text[self.seen..]) {
            let end = self.seen + end + 1;
            if self.is_start(&text[end..])? {
                return Some(end);
            }
            // The line break belongs to the name.
            self.seen = end;
        }
        self.seen = text.len();
        None
    }

    /// Whether a part starts here, once that is known.
    fn is_start(&self, text: &[u8]) -> Option<bool> {
        if *text.first()? != b'/' {
            return Some(false);
        }
        if text.starts_with(b"//") {
            return Some(true);
        }
        // As long as the longest folder and what follows it.
        let start = &text[..text.len().min(self.longest + SEPARATOR.len())];
        let end = memchr::memmem::find(start, SEPARATOR);
        let before = &start[..end.unwrap_or(start.len())];
        // Two slashes start the next mark, so that nothing was said after this.
        if memchr::memmem::find(before, b"//").is_some() {
            return Some(false);
        }
        match end {
            Some(_) => Some(self.roots.contains(before)),
            None => (start.len() == self.longest + SEPARATOR.len()).then_some(false),
        }
    }

    /// What this part says.
    fn found<'b>(&mut self, part: &'b [u8]) -> Result<Option<Found<'b>>, Broken> {
        let text = &part[..part.len() - 1];
        let Some(mark) = text.strip_prefix(b"//") else {
            // A name that was cut off goes on with the next mark.
            let is_name = self.is_naming && memchr::memmem::find(text, b"//").is_none();
            let spot = self.spot(text).filter(|_| is_name);
            return spot.map(|spot| Some(Found::File(spot))).ok_or(Broken);
        };
        self.is_naming = matches!(mark, b"f" | b"l");
        match mark {
            b"f" | b"l" | b"w" => self.open += 1,
            b"e" => self.open = self.open.checked_sub(1).ok_or(Broken)?,
            _ => {
                let parts: Vec<_> = mark.split(|byte| *byte == 0).collect();
                let [b"d", link, real, closed] = parts[..] else {
                    return Err(Broken);
                };
                let spot = self.spot(link).ok_or(Broken)?;
                if memchr::memmem::find(real, b"//").is_some() {
                    return Err(Broken);
                }
                if real.is_empty() {
                    self.closed.push(hash(link));
                    return Ok(None);
                }
                let closed = (!closed.is_empty()).then(|| path(closed));
                let real = path(real);
                return Ok(Some(Found::Link(spot, Target { real, closed })));
            }
        }
        Ok(None)
    }

    /// Where something is that has this path.
    fn spot<'b>(&self, text: &'b [u8]) -> Option<Spot<'b>> {
        let end = memchr::memmem::find(text, SEPARATOR)?;
        self.roots.contains(&text[..end]).then(|| Spot {
            root: path(&text[..end.max(1)]),
            name: path(&text[end + SEPARATOR.len()..]),
        })
    }
}

/// The output is not what the programs print when they do their work.
struct Broken;

/// What is between the path of a walked folder and the name of something in it.
const SEPARATOR: &[u8] = b"/./";

fn path(bytes: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(bytes))
}

impl Commands {
    /// Whether the server's `find` and `grep` are of use. They are not when the
    /// login allows no commands. This is asked once for each connection.
    pub(crate) fn can_pick(&self, stop: &dyn Fn() -> bool) -> io::Result<bool> {
        let known = &self.0.can_pick;
        if known.get().is_none() {
            let can = match self.are_allowed_until(stop) {
                Some(Allowed::Yes) => match self.run_shortly(ABOUT_TOOLS, SHORTLY, stop)? {
                    Ran::Done { status: 0, output } => can_pick(&output),
                    Ran::Done { .. } | Ran::NoAnswer(_) => false,
                    Ran::Stopped => return Ok(false),
                },
                Some(Allowed::No | Allowed::NoAnswer) => false,
                None => return Ok(false),
            };
            // Whoever asked at the same time has the same answer.
            let _ = known.set(can);
        }
        Ok(known.get().copied().unwrap_or(false))
    }

    /// Whoever picks files by the text. Nothing when `grep` can not be asked
    /// for it.
    pub(crate) fn picker(&self, what: &Pick) -> Option<Picker> {
        let case = if what.match_case { "" } else { " -i" };
        let patterns: String = patterns(what.literal, what.match_case)?
            .iter()
            .map(|pattern| format!(" -e {}", quoted(pattern)))
            .collect();
        let left_out = if what.show_hidden { GIT } else { HIDDEN };
        let size = format!("-type f ! -size +{}", what.largest / 512);
        // The programs of `find` come in the environment, because it puts names
        // in the place of every `{}` in an argument, and the text can hold one.
        // They take themselves out of there, so that a command that is as long
        // as it may be has room for the options.
        let grep = format!(
            r#"unset ede_grep
printf '//%s\0' "$0"
grep -l -F{case}{patterns} -- "$@"
[ $? -gt 2 ] || printf '//e\0'"#
        );
        let links = format!(
            r#"unset ede_links
printf '//w\0'
k=
( for l do
    [ -d "$l" ] || continue
    if cd -P -- "$l"; then
      c=$PWD
      while c=${{c%/*}}; [ -n "$c" ] && [ -r "$c" ]; do :; done
      printf '//d\0%s\0%s\0%s\0' "$l" "$PWD" "$c"
    else
      printf '//d\0%s\0\0\0' "$l"
    fi
  done
  exit 0 ) 2>/dev/null || k=1
find -L "$@" -prune {size} -exec sh -c 'eval "$ede_grep"' l {{}} +
[ $? -gt 1 ] || [ "$k" ] || printf '//e\0'"#
        );
        let (grep, links) = (quoted(&grep), quoted(&links));
        let names = what.names.iter();
        let names = names.map(|name| [b" ", &*quoted_bytes(name.as_bytes())].concat());
        let names: Vec<_> = names.flatten().collect();
        let most_missing = (what.names.len() / 2).to_string();
        let start = [
            b"( LC_ALL=C; export LC_ALL; unset GREP_OPTIONS\n  cd -- ",
            &*quoted_bytes(what.folder.as_os_str().as_bytes()),
            b" || exit 3\n",
        ];
        let comparison = [
            b"  n=0; for f in",
            &*names,
            b"; do\n    [ -e \"./$f\" ] || [ -L \"./$f\" ] || n=$((n+1))\n  done\n  [ $n -le ",
            most_missing.as_bytes(),
            b" ] || exit 3\n",
        ];
        let programs = [
            b"  ede_grep=",
            grep.as_bytes(),
            b"\n  ede_links=",
            links.as_bytes(),
            b"\n  export ede_grep ede_links\n  exec find",
        ];
        let end = format!(
            r#" {left_out} -o {ENDLESS} -o -type l -exec sh -c 'eval "$ede_links"' sh {{}} + -o {size} -exec sh -c 'eval "$ede_grep"' f {{}} + )"#
        );
        Some(Picker {
            commands: self.clone(),
            start: start.concat(),
            comparison: comparison.concat(),
            programs: programs.concat(),
            end,
            unread: HashSet::new(),
            room: OUTPUT,
        })
    }
}

/// Picks files with the programs of the server, one group of folders after the
/// other.
pub(crate) struct Picker {
    commands: Commands,
    /// The command before and after the folders to walk. The first one also
    /// compares what is in the opened folder.
    start: Vec<u8>,
    comparison: Vec<u8>,
    programs: Vec<u8>,
    end: String,
    /// What the programs said that they could not read, as hashes. A folder can
    /// be walked twice, when a link leads to one above it.
    unread: HashSet<u64>,
    /// How many bytes the programs may still print.
    room: usize,
}

impl Picker {
    /// How many files and folders could not be read so far.
    pub(crate) fn unread(&self) -> u64 {
        self.unread.len() as u64
    }

    /// Hand what there is in these folders, whose full paths are given, to
    /// `take`, in no order, until it says false.
    pub(crate) fn walk(
        &mut self,
        roots: &[PathBuf],
        take: &mut dyn FnMut(Found) -> bool,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Picked> {
        let mut command = self.start.clone();
        command.append(&mut self.comparison);
        command.extend_from_slice(&self.programs);
        for root in roots {
            command.push(b' ');
            command.extend(quoted_bytes(&[without_slash(root), b"/."].concat()));
        }
        command.extend_from_slice(self.end.as_bytes());

        let mut reader = Reader::new(roots);
        let (has_failed, is_crowded) = (Cell::new(false), Cell::new(false));
        let unread = RefCell::new(&mut self.unread);
        let room = &mut self.room;
        let mut listener = Listener {
            take: &mut |bytes| {
                *room = room.saturating_sub(bytes.len());
                *room > 0 && reader.read(bytes, take)
            },
            is_complaint: &|line| {
                match said(line) {
                    Said::Nothing => {}
                    Said::Unread(path) => return unread.borrow_mut().insert(hash(path)),
                    Said::Crowded => is_crowded.set(true),
                    Said::Failed => has_failed.set(true),
                }
                false
            },
        };
        let heard = self.commands.listen(command, &mut listener, stop)?;
        self.unread.extend(&reader.closed);
        Ok(match heard {
            Heard::Stopped => Picked::Stopped,
            _ if is_crowded.get() => Picked::Unable,
            _ if reader.is_broken => Picked::Part,
            // A file without the text makes it 1, as does one that can not be
            // read.
            Heard::Done { status: 0 | 1, .. } if reader.is_whole() && !has_failed.get() => {
                Picked::All
            }
            Heard::Done { status: 3, .. } | Heard::NoAnswer(_) => Picked::Unable,
            Heard::Done { .. } => Picked::Part,
            Heard::Enough => Picked::Enough,
        })
    }
}

/// The full path of a folder so that a slash and a name can follow it.
fn without_slash(folder: &Path) -> &[u8] {
    let path = folder.as_os_str().as_bytes();
    path.strip_suffix(b"/").unwrap_or(path)
}

/// The same for the same path, whichever folder the walk that came to it
/// started in.
fn hash(path: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    match memchr::memmem::find(path, SEPARATOR) {
        Some(at) => [&path[..at], &path[at + 2..]].concat().hash(&mut hasher),
        None => path.hash(&mut hasher),
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::{super::command::tests::Shell, *};
    use crate::search::Query;
    use std::{collections::BTreeSet, fs, os::unix::fs::symlink, path::PathBuf};

    /// By ede's own matcher, for every letter: what else is that letter when
    /// case is ignored.
    #[test]
    fn every_other_form_of_a_letter_is_known() {
        let beyond: String = (0x80..=u32::from(char::MAX))
            .filter_map(char::from_u32)
            .collect();
        let mut found = Vec::new();
        for byte in 0..128u8 {
            if byte == 0 {
                continue;
            }
            let query = Query {
                literal: char::from(byte).into(),
                match_case: false,
                whole_word: false,
            };
            let literal = query.compile().unwrap();
            literal
                .find_in(&beyond, &Default::default(), |range| {
                    let letter = char::from(byte).to_ascii_lowercase();
                    found.push((letter, beyond[range].chars().next().unwrap()));
                    true
                })
                .unwrap();
        }
        let found: BTreeSet<_> = found.into_iter().collect();
        assert_eq!(found, FOLDED.into_iter().collect());
    }

    #[test]
    fn what_grep_looks_for_misses_nothing() {
        let some = |list: &[&str]| Some(list.iter().map(|text| (*text).to_owned()).collect());
        assert_eq!(patterns("Risk", true), some(&["Risk"]));
        assert_eq!(patterns("Risk", false), some(&["Risk", "ſ", "\u{212a}"]));
        assert_eq!(patterns("KIT", false), some(&["KIT", "\u{212a}"]));
        assert_eq!(patterns("add", false), some(&["add"]));
        assert_eq!(patterns("É", true), some(&["É"]));
        assert_eq!(patterns("É", false), None);
        // Only one of its lines is in a line of the file.
        assert_eq!(patterns("s\nlonger\nx", false), some(&["longer"]));
        assert_eq!(patterns("\n", true), some(&[""]));
        // Of a long one, the start, and only what that can be instead.
        let long = format!("a{}s", "é".repeat(TEXT));
        assert_eq!(patterns(&long, true), some(&[&long[..TEXT - 1]]));
        let long = format!("{}s", "a".repeat(TEXT));
        assert_eq!(patterns(&long, false), some(&[&long[..TEXT]]));
    }

    #[test]
    fn complaints_are_told_from_other_lines() {
        let unread = Said::Unread(b"/a/./x");
        for (line, expected) in [
            ("find: '/a/./x': Permission denied", unread),
            ("find: `/a/./x': Permission denied", unread),
            ("grep: /a/./x: Permission denied", unread),
            (
                "/usr/bin/find: /a/./x: Too many levels of symbolic links",
                unread,
            ),
            ("grep: /a: b: Permission denied", Said::Unread(b"/a: b")),
            ("find: '/a/./x': No such file or directory", Said::Nothing),
            ("", Said::Nothing),
            ("find", Said::Nothing),
            ("bash: warning: setlocale: LC_ALL", Said::Nothing),
            ("grep: memory exhausted", Said::Failed),
            ("find: 'sh' terminated by signal 9", Said::Failed),
            ("find: sh: Argument list too long", Said::Crowded),
            ("find: 'sh': Argument list too long", Said::Crowded),
            ("find: sh: No such file or directory", Said::Failed),
        ] {
            assert_eq!(said(line.as_bytes()), expected, "{line}");
        }
    }

    /// What a reader makes of some output that comes in pieces of this size.
    fn read(output: &[u8], size: usize) -> (Vec<String>, bool, usize) {
        let roots = ["/", "/a", "/a\nb/c", "/x"].map(PathBuf::from);
        let mut reader = Reader::new(&roots);
        let mut found = Vec::new();
        let mut take = |it: Found| {
            found.push(match it {
                Found::File(Spot { root, name }) => {
                    format!("{} {}", root.display(), name.display())
                }
                Found::Link(Spot { root, name }, Target { real, closed }) => format!(
                    "{} {} > {} {closed:?}",
                    root.display(),
                    name.display(),
                    real.display()
                ),
            });
            true
        };
        let mut pieces = output.chunks(size);
        while let Some(piece) = pieces.next()
            && reader.read(piece, &mut take)
        {}
        (found, reader.is_whole(), reader.closed.len())
    }

    #[test]
    fn output_is_taken_apart_wherever_it_is_cut() {
        let output = b"//w\0//d\0/a/./l\nk\0/x/y\0\0//d\0/./m\0/x\0/q\0//d\0/a/./n\0\0\0\
            //l\0/a/./o\n//e\0//e\0//f\0/a/./p\nq\n/a\nb/c/./r/s\n/./t\n/u\n/a/./v\n\n//e\0\
            //f\0//e\0//f\0/a/./f\n/g\n//e\0";
        let expected = [
            "/a l\nk > /x/y None",
            "/ m > /x Some(\"/q\")",
            "/a o",
            "/a p\nq",
            "/a\nb/c r/s",
            "/ t\n/u",
            "/a v\n",
            "/a f\n/g",
        ]
        .map(String::from);
        for size in [1, 2, 3, 7, 1000] {
            assert_eq!(read(output, size), (expected.to_vec(), true, 1), "{size}");
        }
    }

    #[test]
    fn a_program_that_did_not_end_its_work_is_noticed() {
        for (output, names) in [
            // Killed before, between and in the names.
            (&b"//f\0//f\0/a/./b\n//e\0"[..], 1),
            (b"//f\0/a/./b\n//f\0/a/./c\n//e\0", 2),
            (b"//f\0/a/./b//f\0/a/./c\n//e\0", 0),
            (b"//w\0//f\0/a/./c\n//e\0", 1),
            (b"//f\0/a/./b\n", 0),
            (b"//f\0/a/./b", 0),
            // Nothing that these programs print.
            (b"//e\0", 0),
            (b"//x\0", 0),
            (b"//d\0/a/./b\0/c\n//e\0//e\0//e\0", 0),
            (b"/a/./b\n//f\0//e\0", 0),
            (b"//f\0/b/./b\n//e\0", 0),
            (b"text\n//f\0//e\0", 0),
        ] {
            for size in [1, 1000] {
                let (found, is_whole, _) = read(output, size);
                let output = String::from_utf8_lossy(output);
                assert!(!is_whole, "{output}");
                assert_eq!(found.len(), names, "{output}");
            }
        }
        let endless = vec![b'x'; 3 << 20];
        for start in ["//f\0/a/./", "//d\0/a/./", "", "//f\0/a/./x\n/"] {
            let output = [start.as_bytes(), &endless].concat();
            let roots = [PathBuf::from("/a")];
            let mut reader = Reader::new(&roots);
            let mut pieces = output.chunks(64 << 10);
            assert!(!pieces.all(|piece| reader.read(piece, &mut |_| true)));
            assert!(reader.is_broken && reader.rest.len() <= PART + (64 << 10));
        }
    }

    /// A tree on the server, and what is picked of it.
    struct Tree {
        shell: Shell,
        folder: PathBuf,
    }

    /// How a walk is told to a test: the files, the links and where they lead,
    /// and how it ended.
    type Walked = (Vec<String>, Vec<String>, Picked, u64);

    impl Tree {
        fn new() -> Option<Self> {
            let shell = Shell::new("", "Welcome\n")?;
            let folder = fs::canonicalize(shell.fixture.root()).unwrap();
            let folder = folder.join("it's {} $(touch x) here");
            fs::create_dir(&folder).unwrap();
            Some(Self { shell, folder })
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.folder.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn can_pick(&self) -> bool {
            let commands = self.shell.connection.commands();
            commands.can_pick(&|| false).unwrap()
        }

        fn picker(&self, literal: &str, match_case: bool, show_hidden: bool) -> Option<Picker> {
            self.shell.connection.commands().picker(&Pick {
                folder: &self.folder,
                names: &[],
                show_hidden,
                largest: 16 << 20,
                literal,
                match_case,
            })
        }

        fn walk(&self, picker: &mut Picker, roots: &[&str]) -> Walked {
            let roots: Vec<_> = roots.iter().map(|root| self.folder.join(root)).collect();
            let (mut files, mut links) = (Vec::new(), Vec::new());
            let show = |path: &Path| {
                let path = path.strip_prefix(&self.folder).unwrap_or(path);
                path.to_str().unwrap().to_owned()
            };
            let mut take = |found: Found| {
                match found {
                    Found::File(spot) => files.push(show(&spot.root.join(spot.name))),
                    Found::Link(spot, target) => {
                        let closed = target.closed.map(|path| format!(" below {}", show(path)));
                        links.push(format!(
                            "{} > {}{}",
                            show(&spot.root.join(spot.name)),
                            show(target.real),
                            closed.unwrap_or_default()
                        ));
                    }
                }
                true
            };
            let picked = picker.walk(&roots, &mut take, &|| false).unwrap();
            files.sort();
            links.sort();
            (files, links, picked, picker.unread())
        }

        fn pick(&self, literal: &str, match_case: bool) -> (Vec<String>, Picked) {
            let mut picker = self.picker(literal, match_case, false).unwrap();
            let (files, _, picked, _) = self.walk(&mut picker, &[""]);
            (files, picked)
        }

        /// Use the programs of BusyBox. False when it is missing.
        fn use_busybox(&self) -> bool {
            let places = ["/bin/busybox", "/usr/bin/busybox"];
            let Some(program) = places.into_iter().find(|path| fs::exists(path).unwrap()) else {
                eprintln!("Skipped: busybox is missing");
                return false;
            };
            for name in ["find", "grep", "sh"] {
                symlink(program, self.shell.programs.join(name)).unwrap();
            }
            true
        }
    }

    fn some(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn pick_everything(is_busybox: bool) {
        let Some(tree) = Tree::new() else {
            return;
        };
        if is_busybox && !tree.use_busybox() {
            return;
        }
        tree.write("a/one", "a needle\n");
        tree.write("a/two", "nothing\n");
        tree.write("b\nc", "needle");
        tree.write("d\n/e", "needle");
        tree.write("z/f\n/x", "needle");
        tree.write("fold", "\u{212a}\u{17f}");
        tree.write("quote", r"it's {} $(touch x) \n here");
        tree.write(".hidden/x", "needle");
        tree.write(".git/x", "needle");
        fs::write(tree.folder.join("large"), vec![b'x'; (16 << 20) + 1]).unwrap();
        fs::write(tree.folder.join("full"), vec![b'x'; 16 << 20]).unwrap();
        for (target, link) in [
            ("..", "a/up"),
            (".hidden", "to\nhidden"),
            ("large", "z-large"),
            ("a/one", "z-one"),
            ("a/two", "z-two"),
            (".hidden/x", "z-x"),
            ("missing", "z-missing"),
            ("/dev/null", "z-null"),
        ] {
            symlink(target, tree.folder.join(link)).unwrap();
        }
        assert!(tree.can_pick());

        let needles = some(&["a/one", "b\nc", "d\n/e", "z-one", "z-x", "z/f\n/x"]);
        let links = some(&["a/up > ", "to\nhidden > .hidden"]);
        let mut picker = tree.picker("needle", true, false).unwrap();
        let all = Picked::All;
        let walked = tree.walk(&mut picker, &[""]);
        assert_eq!(walked, (needles.clone(), links.clone(), all, 0));
        // Little comes after a name that could be two.
        let walked = tree.walk(&mut picker, &["z"]);
        assert_eq!(walked, (some(&["z/f\n/x"]), vec![], all, 0));
        // Some folders at once, one of them hidden and one of them twice.
        let walked = tree.walk(&mut picker, &[".hidden", "a", "a/../a"]);
        let twice = some(&[".hidden/x", "a/../a/one", "a/one"]);
        assert_eq!(walked, (twice, some(&["a/../a/up > ", "a/up > "]), all, 0));
        // And the hidden ones, but never those of Git.
        let mut picker = tree.picker("needle", true, true).unwrap();
        let walked = tree.walk(&mut picker, &[""]);
        let with_hidden = [&[".hidden/x".to_owned()], &*needles].concat();
        assert_eq!(walked, (with_hidden, links, all, 0));

        assert_eq!(tree.pick("NEEDLE", true), (vec![], all));
        assert_eq!(tree.pick("NEEDLE", false), (needles, all));
        assert_eq!(tree.pick("ks", false), (some(&["fold"]), all));
        assert_eq!(tree.pick("xxx", true), (some(&["full"]), all));
        for text in ["it's", "$(touch x)", r"\n", "{}", " {} $"] {
            assert_eq!(tree.pick(text, true), (some(&["quote"]), all), "{text}");
        }
        assert_eq!(tree.pick("-e", true), (vec![], all));
        assert!(tree.picker("é", false, false).is_none());
        assert!(!fs::exists("x").unwrap() && !tree.folder.join("x").exists());

        let mut picker = tree.picker("needle", true, false).unwrap();
        let roots = [tree.folder.clone()];
        let enough = picker.walk(&roots, &mut |_| false, &|| false);
        assert_eq!(enough.unwrap(), Picked::Enough);
        picker.room = 100;
        let much = picker.walk(&roots, &mut |_| true, &|| false);
        assert_eq!(much.unwrap(), Picked::Enough);
        fs::remove_dir_all(&tree.folder).unwrap();
        let mut picker = tree.picker("needle", true, false).unwrap();
        let missing = picker.walk(&roots, &mut |_| true, &|| false);
        assert_eq!(missing.unwrap(), Picked::Unable);
    }

    #[test]
    fn files_are_picked_by_the_server() {
        pick_everything(false);
    }

    #[test]
    fn busybox_picks_the_same_files() {
        pick_everything(true);
    }

    /// The programs get the longest command that is allowed, and `grep` gets
    /// some options more.
    #[test]
    fn a_long_text_in_many_files_is_found() {
        let Some(tree) = Tree::new() else {
            return;
        };
        let text = "long ".repeat(TEXT);
        let names: Vec<_> = (0..3000)
            .map(|at| format!("{at:04}{}", "x".repeat(100)))
            .collect();
        for name in &names {
            tree.write(name, &text);
        }
        assert_eq!(tree.pick(&text, true), (names, Picked::All));
    }

    /// What `find` is not allowed to list. (The superuser can list everything.)
    #[test]
    fn a_folder_below_one_that_can_not_be_listed_is_told() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let Some(tree) = Tree::new() else {
            return;
        };
        tree.write("half/open/x", "needle");
        tree.write("shut/x", "needle");
        symlink("half/open", tree.folder.join("link")).unwrap();
        symlink("shut", tree.folder.join("no")).unwrap();
        let allow = |name: &str, mode| {
            let mode = fs::Permissions::from_mode(mode);
            fs::set_permissions(tree.folder.join(name), mode).unwrap();
        };
        allow("half", 0o311);
        allow("shut", 0);
        let mut picker = tree.picker("needle", true, false).unwrap();
        for _ in 0..2 {
            // What was told once is not counted again, also when it was told
            // by two programs.
            assert_eq!(
                tree.walk(&mut picker, &[""]),
                (
                    vec![],
                    some(&["link > half/open below half"]),
                    Picked::All,
                    3
                )
            );
        }
        allow("half", 0o755);
        allow("shut", 0o755);
    }

    #[test]
    fn programs_that_are_of_no_use_are_noticed() {
        let refusing = "#!/bin/sh\necho \"${0##*/}: bad option\" >&2; exit 2\n";
        for (name, text) in [("find", refusing), ("grep", refusing), ("grep", "")] {
            let Some(tree) = Tree::new() else {
                return;
            };
            tree.shell
                .fixture
                .program(&format!("programs/{name}"), text);
            assert!(!tree.can_pick(), "{name}");
        }
    }

    #[test]
    fn a_program_that_is_killed_or_fails_gives_a_part() {
        let Some(tree) = Tree::new() else {
            return;
        };
        tree.write("a", "needle");
        tree.write("b", "needle");
        symlink("a", tree.folder.join("l")).unwrap();
        let part = |files: &[&str]| (some(files), Picked::Part, 0);
        let is_crowded = "echo 'find: sh: Argument list too long' >&2; exit 1";
        for (program, does, expected) in [
            // One could not start the other.
            ("find", is_crowded, (vec![], Picked::Unable, 0)),
            // `grep` is killed, for files and for links.
            ("grep", "case $* in */b*) kill -9 $$;; esac", part(&["l"])),
            (
                "grep",
                "case $* in */l*) kill -9 $$;; esac",
                part(&["a", "b"]),
            ),
            // It says why it did not go on.
            (
                "grep",
                "echo 'grep: memory exhausted' >&2; exit 2",
                part(&[]),
            ),
            // `find` is killed, and the one that looks through links.
            ("find", "kill -9 $$", part(&[])),
            (
                "find",
                "case $1 in -L) kill -9 $$;; esac",
                part(&["a", "b"]),
            ),
            // One that has only met something that it may not read goes on. Two
            // walks, and two programs, can come to the same file.
            (
                "grep",
                "printf '%s: Permission denied\\n' 'grep: /x/./y/z' 'grep: /x/y/./z' \
                 \"find: '/x/./y/w'\" 'grep: /x/./y/w' >&2",
                (some(&["a", "b", "l"]), Picked::All, 2),
            ),
        ] {
            let script = format!("#!/bin/sh\n{does}\nexec /usr/bin/{program} \"$@\"\n");
            let path = format!("programs/{program}");
            tree.shell.fixture.program(&path, &script);
            let mut picker = tree.picker("needle", true, false).unwrap();
            let (files, _, picked, unread) = tree.walk(&mut picker, &[""]);
            assert_eq!((files, picked, unread), expected, "{does}");
            fs::remove_file(tree.shell.fixture.root().join(path)).unwrap();
        }

        // What looks where the links lead is killed. Any `bash` that starts from
        // here has this function, whatever name it has.
        let kill = "case $3 in *here*) sh -c \"kill -9 \\$PPID\";; esac; command cd \"$@\"";
        tree.shell.fixture.program(
            "programs/sh",
            &format!(
                "#!/bin/sh\nexec /bin/bash -c 'cd() {{ {kill}; }}; export -f cd; \
                 exec /bin/bash \"$@\"' bash \"$@\"\n"
            ),
        );
        tree.write("c/file", "none");
        symlink("c", tree.folder.join("d")).unwrap();
        assert_eq!(
            tree.pick("needle", true),
            (some(&["a", "b", "l"]), Picked::Part)
        );
    }

    /// Some names in the folder can be gone, but not most of them.
    #[test]
    fn a_folder_that_is_another_one_for_the_programs_is_noticed() {
        let Some(tree) = Tree::new() else {
            return;
        };
        for name in ["a", ".b", "it's\n{}"] {
            tree.write(name, "needle");
        }
        symlink("missing", tree.folder.join("-link")).unwrap();
        for (names, expected) in [
            (&["a", ".b", "it's\n{}", "-link"][..], Picked::All),
            (&["x", "a", ".b", "y"], Picked::All),
            (&["x", "a", "y"], Picked::Unable),
            (&["x"], Picked::Unable),
            (&[], Picked::All),
        ] {
            let names: Vec<_> = names.iter().map(OsString::from).collect();
            let picker = tree.shell.connection.commands().picker(&Pick {
                folder: &tree.folder,
                names: &names,
                show_hidden: false,
                largest: 1 << 20,
                literal: "needle",
                match_case: true,
            });
            let (_, _, picked, _) = tree.walk(&mut picker.unwrap(), &[""]);
            assert_eq!(picked, expected, "{names:?}");
        }
    }

    /// Such as `/proc/kmsg`. Nothing has to be read to know that an empty file
    /// holds no text.
    #[test]
    fn files_without_an_end_are_not_read() {
        for is_busybox in [false, true] {
            let Some(tree) = Tree::new() else {
                return;
            };
            if is_busybox && !tree.use_busybox() {
                return;
            }
            for name in ["kmsg", "pagemap", "revision", "a/trace_pipe_raw"] {
                tree.write(name, "");
            }
            for name in ["b/kmsg", "pagemap2", "empty"] {
                tree.write(name, if name == "empty" { "" } else { "needle" });
            }
            let read = tree.shell.fixture.root().join("read");
            if !is_busybox {
                // That one runs a `grep` of its own.
                let real = format!(
                    "#!/bin/sh\necho \"$@\" >>'{}'; exec /usr/bin/grep \"$@\"\n",
                    read.display()
                );
                tree.shell.fixture.program("programs/grep", &real);
            }
            let mut picker = tree.picker("needle", true, false).unwrap();
            assert_eq!(
                tree.walk(&mut picker, &[""]),
                (some(&["b/kmsg", "pagemap2"]), vec![], Picked::All, 3)
            );
            if is_busybox {
                continue;
            }
            let read = fs::read_to_string(read).unwrap();
            assert!(
                read.contains("/empty") && read.contains("/b/kmsg"),
                "{read}"
            );
            for name in ["/./kmsg", "/pagemap ", "revision", "trace_pipe"] {
                assert!(!read.contains(name), "{read}");
            }
        }
    }
}
