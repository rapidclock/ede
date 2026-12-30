//! What a file of a server would lose if a new file took its place.
//!
//! A file with more than one name, or with an access list, is more than its
//! text and its permissions, and file transfer does not show it. The server's
//! own `ls` does. Where the login allows no commands, the line that the server
//! sends for the file in the listing of its folder has a part of that.
//!
//! No clear answer is never taken for a good one.

use super::{
    command::{Allowed, Ran, SHORTLY, quoted_bytes},
    files::{Error, Files, Stop},
};
use std::{os::unix::ffi::OsStrExt, path::Path};

/// How many names of a folder are looked at to find the file.
const NAMES: usize = 50_000;

/// What `ls` says before the names of the owner and the group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Line {
    /// What stands right after the permissions, if anything.
    mark: Option<u8>,
    links: u64,
}

/// What stands in the way of a new file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Loss {
    None,
    /// The file has other names, which would keep the old text.
    Links,
    /// It has an access list.
    AccessList,
    /// The server gave no clear answer.
    Unknown,
}

/// Read the start of a line of `ls -l`: ten characters for the kind and the
/// permissions, at most one more, blanks, and the number of links.
fn read(line: &[u8]) -> Option<Line> {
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
    Some(Line { mark, links })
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

/// Understand the output of `ls` for one file.
fn of_command(output: &[u8], is_mac: bool) -> Loss {
    let mut lines = output.split(|byte| *byte == b'\n');
    let Some(line) = lines.next().and_then(read) else {
        return Loss::Unknown;
    };
    if line.loss() != Loss::None {
        return line.loss();
    }
    match line.mark {
        // `ls -e` prints each entry of an access list on a line of its own. A
        // mark for other things can take the place of the one for that.
        _ if is_mac && lines.any(|line| !line.is_empty()) => Loss::AccessList,
        Some(b'+') => Loss::AccessList,
        Some(b'@') if is_mac => Loss::None,
        // A security label, which is not looked at.
        None | Some(b'.') => Loss::None,
        Some(_) => Loss::Unknown,
    }
}

impl Files {
    /// What the file `path` would lose. It is no link.
    pub(crate) fn loss(&self, path: &Path, stop: Stop) -> Result<Loss, Error> {
        match self.commands().are_allowed().ok_or(Error::Gone)? {
            Allowed::Yes => self.loss_by_command(path, stop),
            Allowed::No | Allowed::NoAnswer => self.loss_by_listing(path, stop),
        }
    }

    /// What a new file has got from its folder: an access list, or nothing. A
    /// login that allows no commands does not show it.
    pub(crate) fn inherited(&self, path: &Path, stop: Stop) -> Result<Loss, Error> {
        match self.commands().are_allowed().ok_or(Error::Gone)? {
            Allowed::Yes => self.loss_by_command(path, stop),
            Allowed::No | Allowed::NoAnswer => Ok(Loss::None),
        }
    }

    fn loss_by_command(&self, path: &Path, stop: Stop) -> Result<Loss, Error> {
        let Some(is_mac) = self.is_mac(stop)? else {
            return self.no_answer(path, stop);
        };
        // `-q` keeps a line break in the name from looking like another line.
        let options = if is_mac { "-lndeq" } else { "-lnd" };
        let mut command = format!("LC_ALL=C ls {options} -- ").into_bytes();
        command.extend(quoted_bytes(path.as_os_str().as_bytes()));
        match self.commands().run_shortly(&command, SHORTLY, stop)? {
            Ran::Done { status: 0, output } => Ok(of_command(&output, is_mac)),
            Ran::Done { .. } | Ran::NoAnswer(_) => self.no_answer(path, stop),
            Ran::Stopped => Err(self.stopped(stop)),
        }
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

    /// Whether the server is a Mac. Asked once for a connection.
    fn is_mac(&self, stop: Stop) -> Result<Option<bool>, Error> {
        let known = &self.0.is_mac;
        if known.get().is_none() {
            match self.commands().run_shortly(b"uname -s", SHORTLY, stop)? {
                Ran::Done { status: 0, output } => {
                    let _ = known.set(output.trim_ascii() == b"Darwin");
                }
                Ran::Done { .. } | Ran::NoAnswer(_) => {}
                Ran::Stopped => return Err(self.stopped(stop)),
            }
        }
        Ok(known.get().copied())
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
                    found = read(&entry.line).map_or(Loss::Unknown, Line::loss);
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
    use super::super::files::tests::Remote;
    use super::*;
    use std::{fs, process::Command};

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
            assert_eq!(read(text.as_bytes()), expected, "{text}");
        }
    }

    #[test]
    fn an_access_list_is_seen() {
        let loss = |text: &str, is_mac: bool| of_command(text.as_bytes(), is_mac);
        let usual = "-rw-r--r-- 1 0 0 5 Jan 1 12:00 /a\n";
        for is_mac in [false, true] {
            assert_eq!(loss(usual, is_mac), Loss::None);
            assert_eq!(loss("", is_mac), Loss::Unknown);
            assert_eq!(loss("\n", is_mac), Loss::Unknown);
            assert_eq!(loss(&usual.replace(" 1 0", " 0 0"), is_mac), Loss::Unknown);
            assert_eq!(loss(&usual.replace(" 1 0", " 2 0"), is_mac), Loss::Links);
            assert_eq!(
                loss(&usual.replace("- 1", "-+ 1"), is_mac),
                Loss::AccessList
            );
            assert_eq!(loss(&usual.replace("- 1", "-. 1"), is_mac), Loss::None);
            assert_eq!(loss(&usual.replace("- 1", "-? 1"), is_mac), Loss::Unknown);
        }
        let marked = usual.replace("- 1", "-@ 1");
        assert_eq!(
            loss(&marked, false),
            Loss::Unknown,
            "it means nothing there"
        );
        assert_eq!(loss(&marked, true), Loss::None);
        let listed = format!("{marked} 0: group:everyone deny write\n");
        assert_eq!(loss(&listed, true), Loss::AccessList);
        // A name with a line break.
        assert_eq!(loss(&format!("{usual}b\n"), false), Loss::None);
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
             echo '-rw-r--r-- 1 0 0 5 Jan 1 12:00 /a'",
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
            let path = remote.path(&name);
            assert_eq!(files.loss(&path, ON).unwrap(), Loss::None, "{name}");
            let words = fs::read(&words).unwrap();
            let options = if cfg!(target_os = "macos") {
                "<-lndeq>"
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
