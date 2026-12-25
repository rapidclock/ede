//! The names of the hosts in the user's ssh config, for lists to pick from.
//!
//! ede reads only as much of the file as it needs for the names, and splits
//! lines the way `ssh` does. What an option means is never decided here: every
//! question about values goes to `ssh -G`.

use super::options;
use nix::{fcntl::OFlag, libc, unistd::User};
use std::{
    ffi::{CStr, CString, OsStr},
    fs::OpenOptions,
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

/// The most hosts that are listed.
const HOSTS: usize = 1000;
/// The most files that are read. Files can include each other many times over.
const FILES: usize = 1000;
/// The most bytes that are read of one file.
const FILE_BYTES: u64 = 1024 * 1024;
/// How deep an `Include` in an included file is followed, as in `ssh`.
const DEPTH: usize = 16;

/// A host that has an entry of its own in the ssh config.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Host {
    /// The name to give `ssh`.
    pub name: String,
    /// `HostName` as written in the host's own entries.
    pub host: Option<String>,
    /// `Port`, as above.
    pub port: Option<String>,
    /// `User`, as above.
    pub user: Option<String>,
}

impl Host {
    /// `[user@]host[:port]` as far as the entry says it. A reminder for the
    /// user, not the values in effect.
    pub(crate) fn address(&self) -> String {
        let mut text = options::address(self.user.as_deref(), self.host.as_deref(), None);
        if let Some(port) = &self.port {
            text.push(':');
            text.push_str(port);
        }
        text
    }
}

/// List the hosts of the ssh config `file`, in the order `ssh` reads them.
///
/// These are the patterns on `Host` lines that stand for one name. Relative
/// paths of `Include` lines are under `home`'s `.ssh`. What can not be read
/// gives no names and no error.
pub(crate) fn read(file: &Path, home: &Path) -> Vec<Host> {
    let mut reader = Reader {
        home,
        hosts: Vec::new(),
        files: 0,
        open: Vec::new(),
    };
    reader.file(file, 0, &[]);
    reader.hosts
}

struct Reader<'a> {
    home: &'a Path,
    hosts: Vec<Host>,
    files: usize,
    /// The files that are being read, from the outermost: device and inode.
    open: Vec<(u64, u64)>,
}

impl Reader<'_> {
    /// Read one file. `entry` holds the hosts whose entry the `Include` line
    /// is in: what comes before the file's first `Host` line belongs to them.
    fn file(&mut self, path: &Path, depth: usize, entry: &[usize]) {
        if self.files == FILES {
            return;
        }
        self.files += 1;
        // A pipe or a device must not hold up the list.
        let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(OFlag::O_NONBLOCK.bits())
            .open(path)
        else {
            return;
        };
        let Some(identity) = file
            .metadata()
            .ok()
            .filter(|meta| meta.is_file())
            .map(|meta| (meta.dev(), meta.ino()))
        else {
            return;
        };
        // `ssh` gives up on a file that includes itself.
        if self.open.contains(&identity) {
            return;
        }
        let mut bytes = Vec::new();
        if file.take(FILE_BYTES).read_to_end(&mut bytes).is_err() {
            return;
        }
        self.open.push(identity);
        let mut entry = entry.to_vec();
        for line in bytes.split(|byte| *byte == b'\n') {
            let Some((keyword, words)) = split(line) else {
                continue;
            };
            match keyword.as_slice() {
                b"host" => entry = words.iter().filter_map(|word| self.host(word)).collect(),
                b"match" => entry.clear(),
                b"include" if depth < DEPTH => {
                    for word in &words {
                        for path in self.included(word) {
                            self.file(&path, depth + 1, &entry);
                        }
                    }
                }
                b"hostname" | b"port" | b"user" => {
                    let Some(value) = words
                        .first()
                        .and_then(|word| std::str::from_utf8(word).ok())
                    else {
                        continue;
                    };
                    for index in &entry {
                        let host = &mut self.hosts[*index];
                        let field = match keyword.as_slice() {
                            b"hostname" => &mut host.host,
                            b"port" => &mut host.port,
                            _ => &mut host.user,
                        };
                        // As in `ssh`, the first value counts.
                        field.get_or_insert_with(|| value.to_owned());
                    }
                }
                _ => {}
            }
        }
        self.open.pop();
    }

    /// The host that a pattern of a `Host` line stands for, when it is one
    /// name that ede can use.
    fn host(&mut self, pattern: &[u8]) -> Option<usize> {
        let name = std::str::from_utf8(pattern)
            .ok()
            .filter(|name| options::check_name(name).is_ok())?;
        if let Some(index) = self.hosts.iter().position(|host| host.name == name) {
            return Some(index);
        }
        if self.hosts.len() == HOSTS {
            return None;
        }
        self.hosts.push(Host {
            name: name.to_owned(),
            ..Host::default()
        });
        Some(self.hosts.len() - 1)
    }

    /// The files that one word of an `Include` line names, in `ssh`'s order.
    fn included(&self, word: &[u8]) -> Vec<PathBuf> {
        let path = Path::new(OsStr::from_bytes(word));
        let pattern = if path.is_absolute() {
            path.to_owned()
        } else if let Some(rest) = word.strip_prefix(b"~") {
            let (user, rest) = match rest.iter().position(|byte| *byte == b'/') {
                Some(slash) => (&rest[..slash], &rest[slash + 1..]),
                None => (rest, &b""[..]),
            };
            let home = if user.is_empty() {
                Some(self.home.to_owned())
            } else {
                std::str::from_utf8(user)
                    .ok()
                    .and_then(|user| User::from_name(user).ok()?)
                    .map(|user| user.dir)
            };
            let Some(home) = home else {
                return Vec::new();
            };
            home.join(OsStr::from_bytes(rest))
        } else {
            self.home.join(".ssh").join(path)
        };
        expand(&pattern)
    }
}

/// The files that fit `pattern`, sorted. `ssh` uses the same function of the
/// system, so both find the same files.
fn expand(pattern: &Path) -> Vec<PathBuf> {
    let Ok(pattern) = CString::new(pattern.as_os_str().as_bytes()) else {
        return Vec::new();
    };
    // SAFETY: `glob_t` is a C struct for which all zeros is a valid value, and
    // `glob` fills it in.
    let mut found: libc::glob_t = unsafe { std::mem::zeroed() };
    // SAFETY: `pattern` ends with a NUL and `found` outlives the call. There
    // is no error function.
    let status = unsafe { libc::glob(pattern.as_ptr(), 0, None, &mut found) };
    let mut paths = Vec::new();
    if status == 0 {
        for index in 0..found.gl_pathc as usize {
            // SAFETY: after a success `gl_pathv` holds `gl_pathc` pointers to
            // strings that end with a NUL, until `globfree`.
            let path = unsafe { CStr::from_ptr(*found.gl_pathv.add(index)) };
            paths.push(PathBuf::from(OsStr::from_bytes(path.to_bytes())));
        }
    }
    // SAFETY: `found` was filled in by `glob`, or is all zeros.
    unsafe { libc::globfree(&mut found) };
    paths
}

/// Split a line into its keyword, in small letters, and its words, as `ssh`
/// does. `None` for an empty line, a comment, and a line that `ssh` refuses.
fn split(line: &[u8]) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
    let is_blank = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\r');
    let line = line.trim_ascii();
    let (keyword, mut rest) = match line.strip_prefix(b"\"") {
        // The keyword itself can be in quotes.
        Some(quoted) => {
            let end = quoted.iter().position(|byte| *byte == b'"')?;
            (&quoted[..end], quoted[end + 1..].trim_ascii_start())
        }
        None => {
            let end = line
                .iter()
                .position(|byte| is_blank(byte) || matches!(byte, b'=' | b'"'))
                .unwrap_or(line.len());
            let rest = line[end..].trim_ascii_start();
            // One `=` between the keyword and its value counts as a blank.
            let rest = rest.strip_prefix(b"=").unwrap_or(rest);
            (&line[..end], rest.trim_ascii_start())
        }
    };
    if keyword.is_empty() || keyword.starts_with(b"#") {
        return None;
    }
    let mut words = Vec::new();
    while let Some(first) = rest.first() {
        if is_blank(first) {
            rest = &rest[1..];
            continue;
        }
        if *first == b'#' {
            break;
        }
        let (word, after) = next_word(rest)?;
        words.push(word);
        rest = after;
    }
    Some((keyword.to_ascii_lowercase(), words))
}

/// Take one word off `text`, which starts with it. `None` when a quote is not
/// closed.
fn next_word(text: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut word = Vec::new();
    let mut quote = None;
    let mut index = 0;
    while let Some(&byte) = text.get(index) {
        let next = text.get(index + 1);
        match byte {
            b'\\'
                if next.is_some_and(|next| {
                    matches!(next, b'\'' | b'"' | b'\\') || quote.is_none() && *next == b' '
                }) =>
            {
                index += 1;
                word.push(text[index]);
            }
            b' ' | b'\t' | b'\r' if quote.is_none() => break,
            b'"' | b'\'' if quote.is_none() => quote = Some(byte),
            _ if quote == Some(byte) => quote = None,
            _ => word.push(byte),
        }
        index += 1;
    }
    quote.is_none().then(|| (word, &text[index..]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A home folder with an ssh config of this text.
    fn home(config: &str) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(".ssh")).unwrap();
        fs::write(home.path().join(".ssh/config"), config).unwrap();
        home
    }

    fn names(home: &tempfile::TempDir) -> Vec<String> {
        read(&home.path().join(".ssh/config"), home.path())
            .into_iter()
            .map(|host| host.name)
            .collect()
    }

    /// C1: which words of a file are names of hosts.
    #[test]
    fn hosts_are_the_patterns_for_one_name() {
        for (config, expected) in [
            ("", &[][..]),
            ("Host web1", &["web1"]),
            ("Host a b\tc\nHost d", &["a", "b", "c", "d"]),
            ("Host *.example.com web? !db web1 *", &["web1"]),
            (
                "Host=a\nHost = b\nHost =c\n  host\td",
                &["a", "b", "c", "d"],
            ),
            ("HOST a\nhOsT b", &["a", "b"]),
            ("Host \"a\" 'b'\n\"Host\" c", &["a", "b", "c"]),
            ("# Host a\n  # Host b\nHost c # d\nHost e#f g", &["c", "g"]),
            ("Host a\r\nHost b\r\n", &["a", "b"]),
            ("Match host a\nMatch all\nHost b", &["b"]),
            ("Host a a\nHost b\nHost a", &["a", "b"]),
            ("Hostname x\nHostKeyAlias y\nHost", &[]),
            // `ssh` stops at an open quote; the lines after it still count.
            ("Host \"a b\nHost c", &["c"]),
            // Names that ede could not give to `ssh`.
            ("Host \"a b\" -x a:b .c d@e f/g ok", &["ok"]),
        ] {
            assert_eq!(names(&home(config)), expected, "{config:?}");
        }
    }

    /// The text beside a name comes from the host's own entries.
    #[test]
    fn a_host_is_shown_with_what_its_entry_says() {
        let home = home(
            "User nobody
Host web1 web2
    HostName web.example.com
    hostname second.example.com
    User rt
Host db
    Port=2222
Host web2
    Port 22
Match all
    User everyone
Host *
    User other
Host plain",
        );
        let hosts = read(&home.path().join(".ssh/config"), home.path());
        let shown: Vec<_> = hosts
            .iter()
            .map(|host| (host.name.as_str(), host.address()))
            .collect();
        assert_eq!(
            shown,
            [
                ("web1", "rt@web.example.com".into()),
                ("web2", "rt@web.example.com:22".into()),
                ("db", ":2222".into()),
                ("plain", String::new()),
            ]
        );
    }

    /// C1: files that a file includes are read in its place.
    #[test]
    fn included_files_are_read_in_place() {
        let home = home(
            "Host first
    Include entry
    User after
Include more/*.conf missing ~/tilde \"with blank\"
Include /nonexistent/x ~nobody-here/x
INCLUDE=own
Host last",
        );
        let ssh = home.path().join(".ssh");
        fs::create_dir(ssh.join("more")).unwrap();
        // The start of an included file belongs to the entry around it.
        fs::write(ssh.join("entry"), "Port 1\nHost inner\nPort 2\n").unwrap();
        fs::write(ssh.join("more/b.conf"), "Host b").unwrap();
        fs::write(ssh.join("more/a.conf"), "Host a\nInclude nested").unwrap();
        fs::write(ssh.join("more/c.txt"), "Host no").unwrap();
        fs::write(ssh.join("nested"), "Host nested").unwrap();
        fs::write(ssh.join("with blank"), "Host blank").unwrap();
        fs::write(ssh.join("own"), "Host own").unwrap();
        fs::write(home.path().join("tilde"), "Host tilde").unwrap();
        let hosts = read(&ssh.join("config"), home.path());
        let shown: Vec<_> = hosts
            .iter()
            .map(|host| format!("{} {}", host.name, host.address()))
            .collect();
        assert_eq!(
            shown,
            [
                "first after@:1",
                "inner :2",
                "a ",
                "nested ",
                "b ",
                "tilde ",
                "blank ",
                "own ",
                "last ",
            ]
        );
    }

    /// C1: a file that includes itself ends, and so does a chain of 17.
    #[test]
    fn includes_end_somewhere() {
        let home = home("Host a\nInclude config\nHost b");
        assert_eq!(names(&home), ["a", "b"]);

        let ssh = home.path().join(".ssh");
        fs::write(ssh.join("config"), "Host level0\nInclude 1").unwrap();
        for level in 1..=17 {
            let text = format!("Host level{level}\nInclude {}", level + 1);
            fs::write(ssh.join(level.to_string()), text).unwrap();
        }
        let expected: Vec<_> = (0..=16).map(|level| format!("level{level}")).collect();
        assert_eq!(names(&home), expected);

        // Each file includes the next one twice: 2^16 reads without a limit.
        for level in 1..=16 {
            let text = format!("Include {0} {0}", level + 1);
            fs::write(ssh.join(level.to_string()), text).unwrap();
        }
        assert_eq!(names(&home), ["level0"]);
    }

    /// C1: 1,000 hosts and 1 MiB of a file.
    #[test]
    fn lists_and_files_have_a_limit() {
        let many: String = (0..1005).map(|n| format!("Host h{n}\n")).collect();
        let listed = names(&home(&many));
        assert_eq!(listed.len(), HOSTS);
        assert_eq!(listed.last().unwrap(), "h999");

        let filler = "#".repeat(1023) + "\n";
        let long = "Host a\n".to_owned() + &filler.repeat(1024) + "Host b\n";
        assert_eq!(names(&home(&long)), ["a"]);
    }

    /// What can not be read gives no names, and never holds up the list.
    #[test]
    fn what_is_no_file_gives_no_names() {
        let missing = tempfile::tempdir().unwrap();
        assert_eq!(names(&missing), [""; 0]);
        let home = home("Include pipe folder\nHost a");
        let ssh = home.path().join(".ssh");
        fs::create_dir(ssh.join("folder")).unwrap();
        nix::unistd::mkfifo(&ssh.join("pipe"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        assert_eq!(names(&home), ["a"]);
    }
}
