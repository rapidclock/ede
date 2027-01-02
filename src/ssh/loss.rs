//! What a file of a server would lose if a new file took its place.
//!
//! A file with more than one name, or with an access list, is more than its
//! text and its permissions, and file transfer does not show it. The server's
//! own `ls` does. Where the login allows no commands, the line that the server
//! sends for the file in the listing of its folder has a part of that.
//!
//! The shell of some servers has other folders than their file transfer, or
//! other files at the same paths. What `ls` says counts only when it is about the
//! same file. Otherwise the login is like one that allows no commands.
//!
//! No clear answer is never taken for a good one. Access lists are the exception
//! where nothing can show them: with a login that allows no commands, and with a
//! BusyBox that has no `getfacl` beside it. There a save drops them.

use super::{
    command::{Busy, Ran, quoted_bytes},
    files::{Attributes, Error, Files, Stop},
};
use std::{os::unix::ffi::OsStrExt, path::Path};

/// How many names of a folder are looked at to find the file.
const NAMES: usize = 50_000;
/// How the command ends when nothing is at the path. `ls` itself ends with 1
/// or 2.
const NOTHING: i32 = 44;
/// Asks for the file `PATH` and ends with [`NOTHING`] when there is none. It prints the
/// name of the system, what is known of [access lists](Lists), and what `ls` says.
///
/// It is one command, because a slow start-up file holds up every one.
///
/// `ls` is to print English and whole bytes, whatever the start-up files there set. On a
/// Mac `-q` keeps a line break in the name from looking like another line, `-e` shows
/// access lists, and `-O` the file flags. The `ls` of BusyBox shows no access lists.
/// `getfacl` does, and prints nothing but `user::`, `group::` and `other::` for a file
/// without one.
const QUESTION: &str = r#"( export LC_ALL=C LS_BLOCK_SIZE=1 BLOCK_SIZE=1
system=$(uname -s) || exit 1
[ -e PATH ] || exit NOTHING
options=-lnd lists=shown
if [ "$system" = Darwin ]; then
  options=-lndeqO
else
  case $(ls --help 2>&1) in *BusyBox*)
    lists=unseen
    if command -v getfacl >/dev/null 2>&1; then
      lists=unclear
      if entries=$(getfacl -cp -- PATH 2>/dev/null); then
        case $entries in
          *user:[!:]* | *group:[!:]* | *mask:*) lists=some ;;
          user::*) lists=none ;;
        esac
      fi
    fi ;;
  esac
fi
printf '%s\n%s\n' "$system" "$lists"
exec ls $options -- PATH )"#;

/// What `ls` says before the names of the owner and the group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Line {
    /// What stands right after the permissions, if anything.
    mark: Option<u8>,
    links: u64,
}

/// What the server can tell about the access list of a file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Lists {
    /// Its `ls` shows whether there is one.
    Shown,
    /// There is one.
    Some,
    /// There is none, or nothing on the server could show it.
    None,
    /// What could show it gave no clear answer.
    Unclear,
}

/// What stands in the way of a new file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Loss {
    None,
    /// The file has other names, which would keep the old text.
    Links,
    /// It has an access list.
    AccessList,
    /// A file flag of macOS is set, such as `hidden`.
    Flags,
    /// The server gave no clear answer.
    Unknown,
}

/// Read the start of a line of `ls -l`: ten characters for the kind and the
/// permissions, at most one more, blanks, and the number of links. The rest of
/// the line comes with it.
fn read(line: &[u8]) -> Option<(Line, &[u8])> {
    let (permissions, rest) = line.split_first_chunk::<10>()?;
    let is_permission = |at: usize, byte: &u8| match at {
        0 => byte.is_ascii_alphabetic() || *byte == b'-',
        _ => b"rwxsStTlL-".contains(byte),
    };
    let mut bytes = permissions.iter().enumerate();
    if !bytes.all(|(at, byte)| is_permission(at, byte)) {
        return None;
    }
    let is_blank = |byte: &u8| matches!(byte, b' ' | b'\t');
    let (mark, rest) = match rest.split_first()? {
        (byte, _) if is_blank(byte) => (None, rest),
        (byte, rest) if byte.is_ascii_graphic() && !byte.is_ascii_digit() => (Some(*byte), rest),
        _ => return None,
    };
    let start = rest.iter().position(|byte| !is_blank(byte))?;
    let length = rest[start..].iter().position(is_blank)?;
    // At least one blank stands before the number, and one after it.
    if start == 0 {
        return None;
    }
    let number = std::str::from_utf8(&rest[start..start + length]).ok()?;
    let is_number = number.bytes().all(|byte| byte.is_ascii_digit());
    let links = is_number.then(|| number.parse().ok()).flatten()?;
    Some((Line { mark, links }, &rest[start + length..]))
}

impl Line {
    fn loss(self) -> Loss {
        match self.links {
            0 => Loss::Unknown,
            1 => Loss::None,
            _ => Loss::Links,
        }
    }
}

/// The command that asks [`QUESTION`] about `path`.
fn question(path: &Path) -> Vec<u8> {
    let word = quoted_bytes(path.as_os_str().as_bytes());
    let question = QUESTION.replace("NOTHING", &NOTHING.to_string());
    let pieces: Vec<_> = question.split("PATH").map(str::as_bytes).collect();
    pieces.join(&*word)
}

/// Understand the answer to [`QUESTION`] about one file, of which file transfer says
/// `found`. Nothing when it is about another file.
fn of_answer(output: &[u8], found: &Attributes) -> Option<Loss> {
    let mut lines = output.splitn(3, |byte| *byte == b'\n');
    let (Some(system), Some(lists), Some(line)) = (lines.next(), lines.next(), lines.next()) else {
        return Some(Loss::Unknown);
    };
    let lists = match lists {
        b"shown" => Lists::Shown,
        b"some" => Lists::Some,
        b"none" | b"unseen" => Lists::None,
        _ => Lists::Unclear,
    };
    of_line(line, system == b"Darwin", lists, found)
}

/// The same for what `ls` says.
fn of_line(output: &[u8], is_mac: bool, lists: Lists, found: &Attributes) -> Option<Loss> {
    let mut lines = output.split(|byte| *byte == b'\n');
    let Some((mut line, rest)) = lines.next().and_then(read) else {
        return Some(Loss::Unknown);
    };
    match lists {
        Lists::Some => line.mark = Some(b'+'),
        // No `ls` has a mark like this.
        Lists::Unclear => line.mark = Some(b'?'),
        Lists::Shown | Lists::None => {}
    }
    let mut fields = rest
        .split(u8::is_ascii_whitespace)
        .filter(|field| !field.is_empty())
        .map(|field| std::str::from_utf8(field).unwrap_or_default());
    let mut number = || fields.next()?.parse::<u64>().ok();
    let owner = number().zip(number());
    let flags = is_mac.then(|| fields.next()).flatten();
    let size = fields.next().and_then(|field| field.parse().ok());
    let (Some((user, group)), Some(size)) = (owner, size) else {
        return Some(Loss::Unknown);
    };
    let is_of_owner = found
        .owner
        .is_none_or(|(of, by)| (u64::from(of), u64::from(by)) == (user, group));
    if !is_of_owner {
        return None;
    }
    if found.size.is_some_and(|found| found != size) {
        // Some set `ls` up to print other sizes. It is asked not to, and an access
        // list is not overlooked for that in any case.
        return (line.mark == Some(b'+')).then_some(Loss::AccessList);
    }
    if line.loss() != Loss::None {
        return Some(line.loss());
    }
    Some(match line.mark {
        // `ls -e` prints each entry of an access list on a line of its own. A
        // mark for other things can take the place of the one for that.
        _ if is_mac && lines.any(|line| !line.is_empty()) => Loss::AccessList,
        Some(b'+') => Loss::AccessList,
        Some(b'@') if !is_mac => Loss::Unknown,
        // After a dot there is a security label, which is not looked at.
        None | Some(b'.' | b'@') if flags.is_some_and(|flags| flags != "-") => Loss::Flags,
        None | Some(b'.' | b'@') => Loss::None,
        Some(_) => Loss::Unknown,
    })
}

impl Files {
    /// What the file `path` would lose. It is no link.
    pub(crate) fn loss(&self, path: &Path, stop: Stop) -> Result<Loss, Error> {
        self.in_turn(|| self.loss_now(path, stop), stop)
    }

    /// The same for somebody who has something to do before they wait for their turn.
    /// The server can allow no command beside those that run.
    pub(crate) fn loss_now(&self, path: &Path, stop: Stop) -> Result<Result<Loss, Busy>, Error> {
        match self.loss_by_command(path, stop)? {
            Ok(Some(loss)) => Ok(Ok(loss)),
            Ok(None) => self.loss_by_listing(path, stop).map(Ok),
            Err(busy) => Ok(Err(busy)),
        }
    }

    /// Wait until one of the commands has ended that kept another one from running.
    pub(crate) fn wait_for_turn(&self, busy: Busy, stop: Stop) -> Result<(), Error> {
        match self.commands().wait_for_turn(busy, stop) {
            true => Ok(()),
            false => Err(self.stopped(stop)),
        }
    }

    /// Do `ask` until the server has room for its command.
    fn in_turn<T>(
        &self,
        ask: impl Fn() -> Result<Result<T, Busy>, Error>,
        stop: Stop,
    ) -> Result<T, Error> {
        loop {
            match ask()? {
                Ok(answer) => return Ok(answer),
                Err(busy) => self.wait_for_turn(busy, stop)?,
            }
        }
    }

    /// What a new file has got from its folder: an access list, or nothing. A
    /// login that allows no commands, or whose commands see other files, does not
    /// show it.
    pub(crate) fn inherited(&self, path: &Path, stop: Stop) -> Result<Loss, Error> {
        let loss = self.in_turn(|| self.loss_by_command(path, stop), stop)?;
        Ok(match loss {
            // The old file has its own flags.
            None | Some(Loss::Flags) => Loss::None,
            Some(loss) => loss,
        })
    }

    /// Nothing when the login allows no commands, or when they do not see this file.
    fn loss_by_command(
        &self,
        path: &Path,
        stop: Stop,
    ) -> Result<Result<Option<Loss>, Busy>, Error> {
        let ran = match self.commands().ask(&question(path), stop)? {
            Ok(Some(ran)) => ran,
            Ok(None) => return Ok(Ok(None)),
            Err(busy) => return Ok(Err(busy)),
        };
        let (status, output) = match ran {
            Ran::Done { status, output } => (status, output),
            Ran::NoAnswer(_) => return self.no_answer(path, stop).map(|loss| Ok(Some(loss))),
            Ran::Stopped => return Err(self.stopped(stop)),
        };
        // The end of a connection can end a command with any status.
        Ok(Ok(match self.look(path, stop) {
            Ok(_) if status == NOTHING => None,
            Ok(found) if status == 0 => of_answer(&output, &found),
            Err(error @ (Error::Gone | Error::Stopped)) => return Err(error),
            Ok(_) | Err(_) => Some(Loss::Unknown),
        }))
    }

    /// A command gave no answer, or failed. That says something about the server only
    /// when it is still there: the end of a connection ends the commands on it, and
    /// can do so before anybody has noticed it. The next question about a file tells.
    fn no_answer(&self, path: &Path, stop: Stop) -> Result<Loss, Error> {
        match self.look(path, stop) {
            Err(error @ (Error::Gone | Error::Stopped)) => Err(error),
            Ok(_) | Err(_) => Ok(Loss::Unknown),
        }
    }

    /// Why a command was stopped.
    fn stopped(&self, stop: Stop) -> Error {
        if stop() { Error::Stopped } else { Error::Gone }
    }

    fn loss_by_listing(&self, path: &Path, stop: Stop) -> Result<Loss, Error> {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(Loss::Unknown);
        };
        let mut found = Loss::Unknown;
        let mut left = NAMES;
        self.list(
            folder,
            &mut |entry| {
                left -= 1;
                if entry.name == name {
                    found = read(&entry.line).map_or(Loss::Unknown, |(line, _)| line.loss());
                    return false;
                }
                left > 0
            },
            stop,
        )?;
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        command::{Allowed, SHORTLY, tests::LIMITS},
        files::tests::Remote,
    };
    use super::*;
    use std::{fs, process::Command, time::Duration};

    const ON: Stop = &|| false;

    #[test]
    fn the_start_of_a_line_is_read() {
        let line = |mark: Option<u8>, links: u64| Some(Line { mark, links });
        for (text, expected) in [
            // GNU.
            ("-rw-r--r-- 1 0 0 5 Jan  1 12:00 /a b", line(None, 1)),
            ("-rw-r-----+ 1 0 0 5 Jan  1 12:00 /a", line(Some(b'+'), 1)),
            ("-rw-r--r--. 12 0 0 5 Jan  1 12:00 /a", line(Some(b'.'), 12)),
            ("-rwsr-Sr-t 1 0 0 5 Jan  1 12:00 /a", line(None, 1)),
            // BusyBox.
            (
                "-rw-r--r--    2 0        0                5 Jan  1 12:00 /a",
                line(None, 2),
            ),
            // macOS and FreeBSD.
            ("-rw-r--r--  1 501  20  5 Jan  1 12:00 /a", line(None, 1)),
            (
                "-rw-r--r--@ 3 501  20  5 Jan  1 12:00 /a",
                line(Some(b'@'), 3),
            ),
            // The file transfer of OpenSSH.
            (
                "-rw-r--r--    1 rt       staff           5 Jan  1 12:00 a",
                line(None, 1),
            ),
            ("", None),
            ("a", None),
            ("-rw-r--r--", None),
            ("-rw-r--r-- ", None),
            ("-rw-r--r-- 1", None),
            ("-rw-r--r--1 1 0", None),
            ("-rw-r--r--+1 0 0", None),
            ("-rw-r--r--++ 1 0", None),
            ("-rw-r--r-- x 0 0", None),
            ("-rw-r--r-- -1 0 0", None),
            ("-rw-r--r-- +1 0 0", None),
            ("-rw-r--r-- 99999999999999999999999 0 0", None),
            ("ls: /a: No such file", None),
            ("total 1 0 0 0 0 0", None),
        ] {
            let line = read(text.as_bytes()).map(|(line, _)| line);
            assert_eq!(line, expected, "{text}");
        }
    }

    #[test]
    fn an_access_list_is_seen() {
        let found = Attributes {
            size: Some(5),
            owner: Some((501, 20)),
            ..Attributes::default()
        };
        let loss =
            |text: &str, is_mac: bool| of_line(text.as_bytes(), is_mac, Lists::Shown, &found);
        for is_mac in [false, true] {
            let flags = if is_mac { "- " } else { "" };
            let usual = format!("-rw-r--r--  1 501 20  {flags}5 Jan  1 12:00 /a\n");
            let with = |old: &str, new: &str| loss(&usual.replacen(old, new, 1), is_mac);
            assert_eq!(loss(&usual, is_mac), Some(Loss::None));
            for unclear in [
                "",
                "\n",
                "-rw-r--r-- 1 501 20\n",
                "-rw-r--r-- 1 rt staff 5 J\n",
            ] {
                assert_eq!(loss(unclear, is_mac), Some(Loss::Unknown), "{unclear}");
            }
            assert_eq!(with(" 1 5", " 0 5"), Some(Loss::Unknown));
            assert_eq!(with(" 1 5", " 2 5"), Some(Loss::Links));
            assert_eq!(with("-  1", "-+ 1"), Some(Loss::AccessList));
            assert_eq!(with("-  1", "-. 1"), Some(Loss::None));
            assert_eq!(with("-  1", "-? 1"), Some(Loss::Unknown));
            // Another file, whatever else there is about it.
            for (old, new) in [("5 Jan", "6 Jan"), ("501", "0"), ("20", "0")] {
                assert_eq!(with(old, new), None);
                let other = usual.replacen(old, new, 1).replacen("-  1", "-+ 2", 1);
                let listed = (old == "5 Jan").then_some(Loss::AccessList);
                assert_eq!(loss(&other, is_mac), listed);
            }
            // A name with a line break. On a Mac there is none in the output.
            if !is_mac {
                assert_eq!(loss(&format!("{usual}b\n"), false), Some(Loss::None));
            }
        }
        let usual = "-rw-r--r--  1 501 20  - 5 Jan  1 12:00 /a\n";
        let marked = usual.replacen("-  1", "-@ 1", 1);
        let elsewhere = marked.replacen("- 5", "5", 1);
        assert_eq!(loss(&elsewhere, false), Some(Loss::Unknown), "no such mark");
        assert_eq!(loss(&marked, true), Some(Loss::None));
        let listed = format!("{marked} 0: group:everyone deny write\n");
        assert_eq!(loss(&listed, true), Some(Loss::AccessList));
        for usual in [usual, &marked] {
            let flags = usual.replacen("- 5", "hidden,nodump 5", 1);
            assert_eq!(loss(&flags, true), Some(Loss::Flags));
        }
        // A server does not have to say everything.
        let silent = Attributes::default();
        let other = of_line(usual.as_bytes(), true, Lists::Shown, &silent);
        assert_eq!(other, Some(Loss::None));
    }

    const FILE_TRANSFER_ONLY: &str = "Subsystem sftp internal-sftp\nForceCommand internal-sftp\n";

    /// Files of a real server. Both ways see the names of a file.
    #[test]
    fn a_second_name_is_seen_with_and_without_commands() {
        for options in ["Subsystem sftp internal-sftp\n", FILE_TRANSFER_ONLY] {
            let Some(remote) = Remote::with(|_| options.into()) else {
                return;
            };
            let files = remote.connection.files();
            let path = remote.path("file");
            fs::write(&path, "text").unwrap();
            assert_eq!(files.loss(&path, ON).unwrap(), Loss::None);
            fs::hard_link(&path, remote.path("other")).unwrap();
            assert_eq!(files.loss(&path, ON).unwrap(), Loss::Links);
            let missing = files.loss(&remote.path("missing"), ON).unwrap();
            assert_eq!(missing, Loss::Unknown);
        }
    }

    /// Give `path` an access list, where the computer can do that.
    fn give_access_list(path: &Path) -> bool {
        let made = if cfg!(target_os = "macos") {
            Command::new("chmod")
                .args(["+a", "everyone deny delete"])
                .arg(path)
                .status()
        } else {
            Command::new("setfacl")
                .args(["-m", "u:12345:r"])
                .arg(path)
                .status()
        };
        let is_made = made.is_ok_and(|status| status.success());
        assert!(
            is_made || std::env::var_os("CI").is_none(),
            "no access list"
        );
        is_made
    }

    #[test]
    fn an_access_list_of_a_real_file_is_seen_by_commands_only() {
        for (options, expected) in [
            ("Subsystem sftp internal-sftp\n", Loss::AccessList),
            (FILE_TRANSFER_ONLY, Loss::None),
        ] {
            let Some(remote) = Remote::with(|_| options.into()) else {
                return;
            };
            let files = remote.connection.files();
            let path = remote.path("file");
            fs::write(&path, "text").unwrap();
            #[cfg(target_os = "macos")]
            for attribute in ["user.one", "com.example.two"] {
                let set = Command::new("xattr")
                    .args(["-w", attribute, "x"])
                    .arg(&path)
                    .status();
                assert!(set.unwrap().success());
            }
            assert_eq!(files.loss(&path, ON).unwrap(), Loss::None);
            if !give_access_list(&path) {
                eprintln!("Skipped: no access lists here");
                return;
            }
            assert_eq!(files.loss(&path, ON).unwrap(), expected);
        }
    }

    /// A start-up file that takes longer than a search waits. The access list is seen
    /// all the same.
    #[test]
    fn an_access_list_is_seen_on_a_slow_login() {
        let Some(remote) = Remote::with_programs() else {
            return;
        };
        let path = remote.write("file", b"text");
        if !give_access_list(&path) {
            eprintln!("Skipped: no access lists here");
            return;
        }
        remote.program("sh", "sleep 1; exec /bin/sh");
        let limits = (Duration::from_millis(200), SHORTLY);
        LIMITS.set(Some(limits));
        let allowed = remote.connection.commands().are_allowed();
        assert_eq!(allowed, Some(Allowed::NoAnswer));
        let files = remote.connection.files();
        assert_eq!(files.loss(&path, ON).unwrap(), Loss::AccessList);
        LIMITS.set(None);
    }

    /// The `ls` of BusyBox shows no access list. `getfacl` does, where there is one.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_access_list_is_seen_with_busybox() {
        let Some(remote) = Remote::with_programs() else {
            return;
        };
        let (plain, listed) = (
            remote.write("plain", b"text"),
            remote.write("file", b"text"),
        );
        if !give_access_list(&listed) {
            eprintln!("Skipped: no access lists here");
            return;
        }
        let files = remote.connection.files();
        let losses = || [&plain, &listed].map(|path| files.loss(path, ON).unwrap());
        // As it says and shows it, where there is no real one.
        let stand_in = "case $1 in\n\
            --help) echo 'BusyBox v1.36.1 (Ubuntu) multi-call binary.' >&2; exit 1;;\n\
            esac\n\
            /bin/ls \"$@\" | sed 's/^\\(..........\\)+/\\1 /'";
        let real = ["/bin/busybox", "/usr/bin/busybox"]
            .into_iter()
            .find(|path| fs::exists(path).unwrap())
            .map(|path| format!("exec {path} ls \"$@\""));
        for ls in real.as_deref().into_iter().chain([stand_in]) {
            remote.program("ls", ls);
            let _ = fs::remove_file(remote.fixture.root().join("programs/getfacl"));
            assert_eq!(losses(), [Loss::None, Loss::AccessList], "{ls}");
            fs::hard_link(&plain, remote.path("other")).unwrap();
            assert_eq!(losses(), [Loss::Links, Loss::AccessList], "{ls}");
            fs::remove_file(remote.path("other")).unwrap();
            // One that fails, and one that says something else.
            for getfacl in ["exit 1", "echo 'usage: getfacl FILE'"] {
                remote.program("getfacl", getfacl);
                assert_eq!(losses(), [Loss::Unknown; 2], "{ls}: {getfacl}");
            }
        }
        // Without it, nothing there can tell.
        let tools = remote.fixture.root().join("tools");
        fs::create_dir(&tools).unwrap();
        for tool in ["awk", "cat", "ps", "sed", "uname"] {
            let places = ["/usr/bin", "/bin"].map(|folder| Path::new(folder).join(tool));
            let place = places.iter().find(|path| path.exists()).unwrap();
            std::os::unix::fs::symlink(place, tools.join(tool)).unwrap();
        }
        fs::remove_file(remote.fixture.root().join("programs/getfacl")).unwrap();
        let programs = remote.fixture.root().join("programs");
        let places = format!("{}:{}", programs.display(), tools.display());
        remote.program("sh", &format!("PATH='{places}' exec /bin/sh"));
        assert_eq!(losses(), [Loss::None; 2]);
    }

    /// A start-up file can have `ls` count in larger units.
    #[test]
    fn a_size_is_asked_for_in_bytes() {
        let options = "Subsystem sftp internal-sftp\nSetEnv BLOCK_SIZE=1K LS_BLOCK_SIZE=1K\n";
        let Some(remote) = Remote::with(|_| options.into()) else {
            return;
        };
        let files = remote.connection.files();
        let path = remote.write("file", b"text");
        let by_command = files.loss_by_command(&path, ON).unwrap();
        assert_eq!(by_command.unwrap(), Some(Loss::None));
    }

    /// The commands of a server with other folders than its file transfer, and a shell
    /// that holds everything back until its input ends, so that no command has an answer.
    #[test]
    fn a_shell_with_other_files_says_nothing_about_a_file() {
        let at_once = if cfg!(target_os = "macos") {
            "-l"
        } else {
            "-u"
        };
        // The shell ends before this `sed` does.
        let at_once = format!(
            "pipe=$0.$$; mkfifo \"$pipe\"; exec 3<&0\n\
             sed {at_once} 's|/files/|/other/|g' <&3 >\"$pipe\" 2>/dev/null 3<&- &\n\
             exec /bin/sh <\"$pipe\" 3<&-"
        );
        let held_back = "sed 's|/files/|/other/|g' | exec /bin/sh";
        for (shell, answers) in [(&*at_once, true), (held_back, false)] {
            let Some(remote) = Remote::with_programs() else {
                return;
            };
            remote.program("sh", shell);
            if !answers {
                // One command that nobody answers is enough to know it.
                LIMITS.set(Some((Duration::from_secs(1), Duration::from_secs(1))));
            }
            let files = remote.connection.files();
            let path = remote.write("file", b"text");
            let other = remote.fixture.root().join("other");
            let is_both = |loss: Loss| {
                assert_eq!(files.loss(&path, ON).unwrap(), loss);
                assert_eq!(files.inherited(&path, ON).unwrap(), Loss::None);
            };
            is_both(Loss::None);
            let allowed = remote.connection.commands().are_allowed();
            assert_eq!(allowed == Some(Allowed::Yes), answers, "{allowed:?}");
            fs::create_dir(&other).unwrap();
            is_both(Loss::None);
            // Another file with the same path there.
            fs::write(other.join("file"), "longer").unwrap();
            fs::hard_link(other.join("file"), other.join("more")).unwrap();
            is_both(Loss::None);
            fs::hard_link(&path, remote.path("more")).unwrap();
            is_both(Loss::Links);
            // Nor is there an answer about a file that is nowhere.
            let missing = files.loss(&remote.path("missing"), ON).unwrap();
            assert_eq!(missing, Loss::Unknown);
            LIMITS.set(None);
        }
    }

    /// On a Mac a file can be hidden, or left out of backups.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_flag_is_seen() {
        let Some(remote) = Remote::new() else {
            return;
        };
        let files = remote.files();
        let path = remote.write("file", b"text");
        for (flag, loss) in [
            ("hidden", Loss::Flags),
            ("nohidden", Loss::None),
            ("nodump", Loss::Flags),
        ] {
            let set = Command::new("chflags").arg(flag).arg(&path).status();
            assert!(set.unwrap().success());
            assert_eq!(files.loss(&path, ON).unwrap(), loss, "{flag}");
            assert_eq!(files.inherited(&path, ON).unwrap(), Loss::None);
        }
    }

    /// The server ends the connection while it is asked.
    #[test]
    fn a_connection_that_ends_says_nothing_about_a_file() {
        for program in ["uname", "ls"] {
            let Some(remote) = Remote::with_programs() else {
                return;
            };
            // The `sshd` that this program runs under.
            let ends = "id=$$\n\
                while [ \"$id\" -gt 1 ]; do\n\
                case $(ps -o comm= -p \"$id\") in *sshd*) kill -9 \"$id\"; exit;; esac\n\
                id=$(ps -o ppid= -p \"$id\" | tr -d ' ')\n\
                done";
            remote.program(program, ends);
            let path = remote.write("file", b"text");
            let loss = remote.connection.files().loss(&path, ON);
            assert!(matches!(loss, Err(Error::Gone)), "{program}: {loss:?}");
        }
    }

    #[test]
    fn an_answer_of_another_form_is_no_answer() {
        for script in [
            "",
            "echo 'file: 5 bytes'",
            "echo '-rw-r--r-- 1 0 0 5 Jan 1 12:00 /a'; exit 1",
            "exit 1",
        ] {
            let Some(remote) = Remote::with_ls(script) else {
                return;
            };
            let files = remote.connection.files();
            let path = remote.path("file");
            fs::write(&path, "text").unwrap();
            assert_eq!(files.loss(&path, ON).unwrap(), Loss::Unknown, "{script}");
        }
    }

    /// Whatever is in a path, `ls` gets it as one word, and nothing of it runs.
    #[test]
    fn a_path_is_only_a_path() {
        let Some(remote) = Remote::with_ls(
            "for word; do printf '<%s>' \"$word\"; done >\"$0.words\"\n\
             exec /bin/ls \"$@\"",
        ) else {
            return;
        };
        let words = remote.fixture.root().join("programs/ls.words");
        let files = remote.connection.files();
        let ran = remote.path("ran");
        for name in [
            "a b".to_owned(),
            "it's \"it\"".into(),
            r"back\slash".into(),
            format!("$(touch {})", ran.display()).replace('/', "\u{2215}"),
            "$(touch ran)`touch ran`; touch ran".into(),
            "line\nbreak' ; touch ran; '".into(),
            "-rf".into(),
        ] {
            let path = remote.write(&name, b"text");
            assert_eq!(files.loss(&path, ON).unwrap(), Loss::None, "{name}");
            let words = fs::read(&words).unwrap();
            let options = if cfg!(target_os = "macos") {
                "<-lndeqO>"
            } else {
                "<-lnd>"
            };
            let expected = format!("{options}<--><{}>", path.display());
            assert_eq!(String::from_utf8(words).unwrap(), expected);
        }
        assert!(!ran.exists() && !Path::new("ran").exists());
        assert!(!remote.fixture.home.join("ran").exists());
    }
}
