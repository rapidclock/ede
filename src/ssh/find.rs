//! Picks the files of a folder on the server that can hold a text, with the
//! server's own `find` and `grep`.
//!
//! What is picked is only a choice of what to read: whether a file holds the
//! text is for the one who reads it to say. So the choice can be too large,
//! and must never be too small.

use super::command::{Allowed, Commands, Heard, Listener, Ran, SHORTLY, quoted, quoted_bytes};
use std::{io, os::unix::ffi::OsStrExt, path::Path};

/// The characters outside ASCII that ede's matcher takes for a letter from A to
/// Z when it ignores case, which `grep` does not do in its simplest setting.
const FOLDED: [(char, char); 2] = [('s', '\u{17f}'), ('k', '\u{212a}')];

/// What `find` leaves out by its name: Git's own files, and with this also
/// everything hidden. The opened folder itself is `.`.
const GIT: &str = r"\( -name .git \) -prune";
const HIDDEN: &str = r"\( -name .git -o -name '.*' ! -name . \) -prune";

/// Says what the programs of the server can do. Each part prints a line when it
/// works, and the last one prints a NUL.
///
/// `/dev/null` is a tree of one entry, with nothing to walk through.
const ABOUT_TOOLS: &str = r#"( LC_ALL=C; export LC_ALL; unset GREP_OPTIONS
  find -L /dev/null \( -name .git -o -name '.*' ! -name . \) -prune -o \
    ! -type f ! -size +32768 -exec echo find {} +
  [ -n "$(echo x | grep -l -F -i -e y -e X)" ] && echo grep
  case $(find --help 2>&1) in *BusyBox*) ;; *) echo loops ;; esac
  echo x | grep --null -l -F -i -e y -e X
  exec true )"#;

/// What the server's `find` and `grep` can do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Tools {
    /// `grep` can write a NUL after a name, and not only a line break.
    has_null: bool,
    /// `find` notices a link that leads back to where it came from. That of
    /// BusyBox goes round and round.
    sees_loops: bool,
}

impl Tools {
    /// By what [`ABOUT_TOOLS`] printed. Nothing when they are of no use.
    fn read(output: &[u8]) -> Option<Self> {
        let has = |line: &str| {
            let mut lines = output.split(|byte| *byte == b'\n');
            lines.any(|other| other == line.as_bytes())
        };
        (has("find /dev/null") && has("grep")).then(|| Self {
            has_null: output.contains(&0),
            sees_loops: has("loops"),
        })
    }
}

/// Which files to pick.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pick<'a> {
    /// The folder, with its full path.
    pub(crate) folder: &'a Path,
    pub(crate) show_hidden: bool,
    /// Larger files are left out.
    pub(crate) largest: u64,
    pub(crate) literal: &'a str,
    pub(crate) match_case: bool,
}

/// How the picking ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Picked {
    /// All names were handed over. `unread` is how many files and folders
    /// could not be looked at.
    All { unread: u64 },
    /// The programs ended before that, for a reason that is not known.
    Part { unread: u64 },
    /// The folder can not be opened.
    NoFolder,
    /// The programs of this server can not do it. No name was handed over.
    Unable,
    /// It was not wanted any more, or the connection ended.
    Stopped,
    /// Whoever takes the names had enough.
    Enough,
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
    let mut patterns = vec![line.to_owned()];
    if !match_case {
        let lower = line.to_ascii_lowercase();
        let folded = FOLDED.iter().filter(|(letter, _)| lower.contains(*letter));
        patterns.extend(folded.map(|(_, other)| other.to_string()));
    }
    Some(patterns)
}

/// A line in which `find` or `grep` says what it could not do. That a loop
/// ended is as it should be.
fn is_complaint(line: &[u8]) -> bool {
    let Some(end) = memchr::memchr(b':', line) else {
        return false;
    };
    let program = line[..end].rsplit(|byte| *byte == b'/').next();
    let holds = |text: &str| memchr::memmem::find(line, text.as_bytes()).is_some();
    matches!(program, Some(b"find" | b"grep"))
        && !holds("loop detected")
        && !holds("is part of a loop")
}

/// Takes the output of `grep` apart.
struct Names<'a> {
    /// What ends a name.
    end: u8,
    /// The start of a name that is not whole yet.
    rest: Vec<u8>,
    take: &'a mut dyn FnMut(&[u8]) -> bool,
}

impl Names<'_> {
    /// False when nobody wants more names.
    fn read(&mut self, bytes: &[u8]) -> bool {
        self.rest.extend_from_slice(bytes);
        let mut start = 0;
        for end in memchr::memchr_iter(self.end, &self.rest) {
            let name = &self.rest[start..end];
            start = end + 1;
            // Anything else is the rest of a name with a line break.
            if let Some(name) = name.strip_prefix(b"./")
                && !(self.take)(name)
            {
                return false;
            }
        }
        self.rest.drain(..start);
        true
    }
}

impl Commands {
    /// What the server's `find` and `grep` can do, or `None` when they are of
    /// no use or the login allows no commands. This is asked once for each
    /// connection.
    pub(crate) fn tools(&self, stop: &dyn Fn() -> bool) -> io::Result<Option<Tools>> {
        let known = &self.0.tools;
        if known.get().is_none() {
            let tools = match self.are_allowed_until(stop) {
                Some(Allowed::Yes) => match self.run_shortly(ABOUT_TOOLS, SHORTLY, stop)? {
                    Ran::Done { status: 0, output } => Tools::read(&output),
                    Ran::Done { .. } | Ran::NoAnswer(_) => None,
                    Ran::Stopped => return Ok(None),
                },
                Some(Allowed::No | Allowed::NoAnswer) => None,
                None => return Ok(None),
            };
            // Whoever asked at the same time has the same answer.
            let _ = known.set(tools);
        }
        Ok(known.get().copied().flatten())
    }

    /// Hand the names of the files to `take` that can hold the text, relative
    /// to the folder and in no order, until it says false.
    pub(crate) fn pick(
        &self,
        tools: Tools,
        what: &Pick,
        take: &mut dyn FnMut(&[u8]) -> bool,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Picked> {
        let Some(patterns) = patterns(what.literal, what.match_case) else {
            return Ok(Picked::Unable);
        };
        let start = [
            b"( LC_ALL=C; export LC_ALL; unset GREP_OPTIONS\n  cd -- ",
            &*quoted_bytes(what.folder.as_os_str().as_bytes()),
            b" || exit 3\n",
        ]
        .concat();
        let left_out = if what.show_hidden { GIT } else { HIDDEN };

        if !tools.sees_loops {
            // It can walk only where no link leads into a folder.
            let links = format!(
                "  exec find . {left_out} -o -type l -exec test -d {{}} \\; -exec echo {{}} \\; )"
            );
            let mut listener = Listener {
                take: &mut |_| false,
                is_complaint: &|_| false,
            };
            match self.listen([&start, links.as_bytes()].concat(), &mut listener, stop)? {
                Heard::Done { status: 3, .. } => return Ok(Picked::NoFolder),
                Heard::Done { status: 0 | 1, .. } => {}
                Heard::Stopped => return Ok(Picked::Stopped),
                Heard::Enough | Heard::Done { .. } | Heard::NoAnswer(_) => {
                    return Ok(Picked::Unable);
                }
            }
        }

        let null = if tools.has_null { " --null" } else { "" };
        let case = if what.match_case { "" } else { " -i" };
        let patterns: String = patterns
            .iter()
            .map(|pattern| format!(" -e {}", quoted(pattern)))
            .collect();
        let command = format!(
            "  exec find -L . {left_out} -o -type f ! -size +{} \
             -exec grep{null} -l -F{case}{patterns} -- {{}} + )",
            what.largest / 512,
        );
        let mut names = Names {
            end: if tools.has_null { 0 } else { b'\n' },
            rest: Vec::new(),
            take,
        };
        let mut listener = Listener {
            take: &mut |bytes| names.read(bytes),
            is_complaint: &is_complaint,
        };
        let heard = self.listen([&start, command.as_bytes()].concat(), &mut listener, stop)?;
        Ok(match heard {
            // A file without the text makes it 1, as does one that can not be
            // read.
            Heard::Done {
                status: 0 | 1,
                complaints,
            } => Picked::All { unread: complaints },
            Heard::Done { status: 3, .. } => Picked::NoFolder,
            Heard::Done { complaints, .. } => Picked::Part { unread: complaints },
            Heard::NoAnswer(_) => Picked::Unable,
            Heard::Stopped => Picked::Stopped,
            Heard::Enough => Picked::Enough,
        })
    }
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
    }

    #[test]
    fn complaints_are_told_from_other_lines() {
        for line in [
            "find: './x': Permission denied",
            "grep: ./x: Permission denied",
            "/usr/bin/find: ./loop: Too many levels of symbolic links",
        ] {
            assert!(is_complaint(line.as_bytes()), "{line}");
        }
        for line in [
            "",
            "find",
            "bash: warning: setlocale: LC_ALL",
            "find: File system loop detected; './a' is part of the same file system loop as '.'.",
            "find: './a': loop detected",
        ] {
            assert!(!is_complaint(line.as_bytes()), "{line}");
        }
    }

    #[test]
    fn names_come_in_pieces() {
        let output = b"./a\0./b\nc\0./d/e\0";
        for size in [1, 4, 100] {
            let mut found = Vec::new();
            let mut names = Names {
                end: 0,
                rest: Vec::new(),
                take: &mut |name| {
                    found.push(name.to_vec());
                    found.len() < 3
                },
            };
            let ends: Vec<_> = output.chunks(size).map(|piece| names.read(piece)).collect();
            assert!(!ends.last().unwrap());
            assert_eq!(found, [&b"a"[..], b"b\nc", b"d/e"]);
        }
        let mut found = Vec::new();
        let mut names = Names {
            end: b'\n',
            rest: Vec::new(),
            take: &mut |name| {
                found.push(name.to_vec());
                true
            },
        };
        assert!(names.read(b"./a\n./b\nc\n"));
        assert_eq!(found, [b"a", b"b"]);
    }

    /// A tree on the server, and what is picked of it.
    struct Tree {
        shell: Shell,
        folder: PathBuf,
    }

    impl Tree {
        fn new() -> Option<Self> {
            let shell = Shell::new("", "Welcome\n")?;
            let folder = shell.fixture.root().join("it's $(touch x) here");
            fs::create_dir(&folder).unwrap();
            Some(Self { shell, folder })
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.folder.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn tools(&self) -> Option<Tools> {
            let commands = self.shell.connection.commands();
            commands.tools(&|| false).unwrap()
        }

        fn pick(&self, tools: Tools, literal: &str, match_case: bool) -> (Vec<String>, Picked) {
            let mut found = Vec::new();
            let what = Pick {
                folder: &self.folder,
                show_hidden: false,
                largest: 16 << 20,
                literal,
                match_case,
            };
            let mut take = |name: &[u8]| {
                found.push(String::from_utf8(name.to_vec()).unwrap());
                true
            };
            let commands = self.shell.connection.commands();
            let picked = commands.pick(tools, &what, &mut take, &|| false).unwrap();
            found.sort();
            (found, picked)
        }

        /// Use the programs of BusyBox. False when it is missing.
        fn use_busybox(&self) -> bool {
            let places = ["/bin/busybox", "/usr/bin/busybox"];
            let Some(program) = places.into_iter().find(|path| fs::exists(path).unwrap()) else {
                eprintln!("Skipped: busybox is missing");
                return false;
            };
            for name in ["find", "grep", "test"] {
                symlink(program, self.shell.programs.join(name)).unwrap();
            }
            true
        }
    }

    const ALL: Picked = Picked::All { unread: 0 };

    #[test]
    fn files_are_picked_by_the_server() {
        let Some(tree) = Tree::new() else {
            return;
        };
        tree.write("a/one", "a needle\n");
        tree.write("a/two", "nothing\n");
        tree.write("b\nc", "needle");
        tree.write("fold", "\u{212a}\u{17f}");
        tree.write("quote", r"it's $(touch x) \n here");
        tree.write(".hidden/x", "needle");
        tree.write(".git/x", "needle");
        symlink("..", tree.folder.join("a/up")).unwrap();
        fs::write(tree.folder.join("large"), vec![b'x'; (16 << 20) + 1]).unwrap();
        fs::write(tree.folder.join("full"), vec![b'x'; 16 << 20]).unwrap();
        let tools = tree.tools().unwrap();
        assert!(tools.has_null && tools.sees_loops);
        assert_eq!(
            tree.shell.connection.commands().0.tools.get(),
            Some(&Some(tools))
        );

        let of = |names: &[&str]| {
            names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        };
        let pick = |literal, match_case| tree.pick(tools, literal, match_case);
        assert_eq!(pick("needle", true), (of(&["a/one", "b\nc"]), ALL));
        assert_eq!(pick("NEEDLE", true), (vec![], ALL));
        assert_eq!(pick("NEEDLE", false), (of(&["a/one", "b\nc"]), ALL));
        assert_eq!(pick("ks", false).0, of(&["fold"]));
        assert_eq!(pick("xxx", true), (of(&["full"]), ALL));
        for text in ["it's", "$(touch x)", r"\n", "-e"] {
            let expected: &[_] = if text == "-e" { &[] } else { &["quote"] };
            assert_eq!(pick(text, true), (of(expected), ALL), "{text}");
        }
        assert_eq!(pick("é", false), (vec![], Picked::Unable));
        assert!(!fs::exists("x").unwrap() && !tree.folder.join("x").exists());

        // Without the NUL, a line break in a name can not be told.
        let plain = Tools {
            has_null: false,
            ..tools
        };
        assert_eq!(tree.pick(plain, "needle", true), (of(&["a/one", "b"]), ALL));

        let commands = tree.shell.connection.commands();
        let mut what = Pick {
            folder: &tree.folder,
            show_hidden: true,
            largest: 16 << 20,
            literal: "needle",
            match_case: true,
        };
        let mut names = 0;
        let mut count = |_: &[u8]| {
            names += 1;
            true
        };
        assert_eq!(
            commands.pick(tools, &what, &mut count, &|| false).unwrap(),
            ALL
        );
        assert_eq!(names, 3, "the hidden one, too");
        let enough = commands.pick(tools, &what, &mut |_| false, &|| false);
        assert_eq!(enough.unwrap(), Picked::Enough);
        what.folder = Path::new("/no/such/folder");
        let missing = commands.pick(tools, &what, &mut |_| true, &|| false);
        assert_eq!(missing.unwrap(), Picked::NoFolder);
    }

    /// A `find` that does not see loops is used only where there are none.
    #[test]
    fn busybox_is_kept_out_of_loops() {
        let Some(tree) = Tree::new() else {
            return;
        };
        if !tree.use_busybox() {
            return;
        }
        tree.write("a/one", "needle\n");
        tree.write("two", "nothing\n");
        symlink("a/one", tree.folder.join("link")).unwrap();
        let tools = tree.tools().unwrap();
        assert!(!tools.sees_loops && !tools.has_null);
        let found = vec!["a/one".to_owned(), "link".to_owned()];
        assert_eq!(tree.pick(tools, "needle", true), (found, ALL));
        symlink("..", tree.folder.join("a/up")).unwrap();
        assert_eq!(tree.pick(tools, "needle", true), (vec![], Picked::Unable));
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
            assert_eq!(tree.tools(), None, "{name}");
        }
    }

    #[test]
    fn a_program_that_is_killed_gives_a_part() {
        let Some(tree) = Tree::new() else {
            return;
        };
        let tools = tree.tools().unwrap();
        let find = "#!/bin/sh\nprintf './a\\0'; echo 'find: ./b: Permission denied' >&2; kill $$\n";
        tree.shell.fixture.program("programs/find", find);
        let part = Picked::Part { unread: 1 };
        assert_eq!(tree.pick(tools, "x", true), (vec!["a".into()], part));
        // One that has only met something that it may not read goes on.
        let find = find.replace("kill $$", "exit 1");
        tree.shell.fixture.program("programs/find", &find);
        let all = Picked::All { unread: 1 };
        assert_eq!(tree.pick(tools, "x", true), (vec!["a".into()], all));
    }
}
