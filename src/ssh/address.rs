//! Servers as the user names them, and the addresses of files on them:
//! `ssh://[USER@]SERVER[:PORT][/PATH]`.

use super::{
    connect::Destination,
    hosts::Host,
    options::{self, Config},
    secret::Owner,
};
use std::{ffi::OsStr, fmt, net::Ipv6Addr, os::unix::ffi::OsStrExt, path::PathBuf, str::from_utf8};

const SCHEME: &[u8] = b"ssh://";

/// What the name of a server was when it was used first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    /// A target in ede's settings.
    Target,
    /// A host that the ssh config has an entry for.
    Host,
    /// Any other name or address.
    Other,
}

/// The server that a Session is tied to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Server {
    /// The name that `ssh` is given.
    pub name: String,
    /// The user that was typed with it.
    pub user: Option<String>,
    /// The port that was typed with it.
    pub port: Option<u16>,
    pub kind: Kind,
}

impl Server {
    /// The server that was picked from the list of a dialog.
    pub(crate) fn picked(name: &str, kind: Kind) -> Self {
        Self {
            name: name.into(),
            user: None,
            port: None,
            kind,
        }
    }

    /// Whether both are the same for the user: the name, and what was typed
    /// with it.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        (&self.name, &self.user, self.port) == (&other.name, &other.user, other.port)
    }

    /// Whether one connection can serve both. When a target is taken out of the
    /// settings, its name can still be that of another computer: who meant the
    /// target must not get that one.
    pub(crate) fn has_same_login(&self, other: &Self) -> bool {
        let is_target = |server: &Self| server.kind == Kind::Target;
        self.is_same(other) && is_target(self) == is_target(other)
    }

    /// What to log in to with these settings. Nothing when this was a target
    /// of the settings and is none any more: `ssh` would take the name for one
    /// of a computer and could reach another server.
    pub(crate) fn destination(&self, config: &Config) -> Option<Destination> {
        let is_target = is_target(&self.name, config);
        (is_target || self.kind != Kind::Target).then(|| Destination {
            owner: Owner {
                name: self.name.clone(),
                is_target,
            },
            user: self.user.clone(),
            port: self.port,
        })
    }

    /// Check what was stored.
    pub(crate) fn is_valid(&self) -> bool {
        let user = self.user.as_deref();
        options::check_host(&self.name).is_ok()
            && user.is_none_or(|user| options::check_user(user).is_ok())
            && self.port != Some(0)
    }
}

/// `[USER@]NAME[:PORT]`
impl fmt::Display for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let user = self.user.as_deref();
        f.write_str(&options::address(user, Some(&self.name), self.port))
    }
}

fn is_target(name: &str, config: &Config) -> bool {
    config.targets.iter().any(|target| target.name == name)
}

/// What a name is now.
pub(crate) fn kind(name: &str, config: &Config, hosts: &[Host]) -> Kind {
    if is_target(name, config) {
        Kind::Target
    } else if hosts.iter().any(|host| host.name == name) {
        Kind::Host
    } else {
        Kind::Other
    }
}

/// An address as it was typed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Address {
    pub user: Option<String>,
    pub name: String,
    pub port: Option<u16>,
    /// The path from the top of the server, byte for byte.
    pub path: Option<PathBuf>,
}

/// Its server, as it was typed.
impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.server(Kind::Other).fmt(f)
    }
}

/// What an address without a path gets.
pub(crate) const NO_PATH: &str = "No path given. Opening a server folder comes in a later version.";

impl Address {
    pub(crate) fn server(&self, kind: Kind) -> Server {
        Server {
            name: self.name.clone(),
            user: self.user.clone(),
            port: self.port,
            kind,
        }
    }
}

/// Whether a text is meant to be an address of this form.
pub(crate) fn is_address(text: &OsStr) -> bool {
    let start = text.as_bytes().get(..SCHEME.len());
    start.is_some_and(|start| start.eq_ignore_ascii_case(SCHEME))
}

const NO_NAME: &str = "no server name";
const NAME: &str = "the server name has a character ede does not allow";
const PORT: &str = "the port must be 1 to 65535";
const USER: &str = "the user name has a character ede does not allow";

/// Read an address. The error is a sentence for the user.
pub(crate) fn parse(text: &OsStr) -> Result<Address, String> {
    let text = text.as_bytes().get(SCHEME.len()..).unwrap_or_default();
    let end = text.iter().position(|byte| *byte == b'/');
    let (server, path) = text.split_at(end.unwrap_or(text.len()));
    let (user, name, port) =
        parse_server(server).map_err(|reason| format!("Not an ssh:// address: {reason}"))?;
    if path == b"/~" || path.starts_with(b"/~/") {
        return Err("An address needs the full path from the top of the server, not ~.".into());
    }
    let path = (!path.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(path)));
    Ok(Address {
        user,
        name,
        port,
        path,
    })
}

type Parts = (Option<String>, String, Option<u16>);

fn parse_server(server: &[u8]) -> Result<Parts, &'static str> {
    // A user name can contain an @, a server name can not.
    let (user, server) = match server.iter().rposition(|byte| *byte == b'@') {
        Some(at) => (Some(&server[..at]), &server[at + 1..]),
        None => (None, server),
    };
    let user = match user {
        Some(user) => Some(
            from_utf8(user)
                .ok()
                .filter(|user| options::check_user(user).is_ok())
                .ok_or(USER)?,
        ),
        None => None,
    };
    let server = from_utf8(server).map_err(|_| NAME)?;
    let (name, port) = if let Some(rest) = server.strip_prefix('[') {
        let (name, port) = rest.split_once(']').ok_or(NAME)?;
        name.parse::<Ipv6Addr>().map_err(|_| NAME)?;
        match port.strip_prefix(':') {
            None if !port.is_empty() => return Err(NAME),
            port => (name, port),
        }
    } else {
        match server.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (server, None),
        }
    };
    if name.is_empty() {
        return Err(NO_NAME);
    }
    options::check_host(name).map_err(|_| NAME)?;
    let port = port.map(options::parse_port).transpose();
    let port = port.map_err(|_| PORT)?;
    Ok((user.map(str::to_owned), name.into(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Address, String> {
        assert!(is_address(OsStr::new(text)));
        parse(OsStr::new(text))
    }

    #[test]
    fn an_address_is_taken_as_it_is_typed() {
        type Expected<'a> = (
            Option<&'a str>,
            &'a str,
            Option<u16>,
            Option<&'a str>,
            &'a str,
        );
        let cases: [(&str, Expected); 12] = [
            ("ssh://web1", (None, "web1", None, None, "web1")),
            ("ssh://web1/", (None, "web1", None, Some("/"), "web1")),
            ("SSH://web1/a", (None, "web1", None, Some("/a"), "web1")),
            (
                "ssh://web1/srv/data/report.csv",
                (None, "web1", None, Some("/srv/data/report.csv"), "web1"),
            ),
            (
                "ssh://rt@files.example.net:2222/srv/x",
                (
                    Some("rt"),
                    "files.example.net",
                    Some(2222),
                    Some("/srv/x"),
                    "rt@files.example.net:2222",
                ),
            ),
            (
                "ssh://rt@corp.example@web1/x",
                (
                    Some("rt@corp.example"),
                    "web1",
                    None,
                    Some("/x"),
                    "rt@corp.example@web1",
                ),
            ),
            (
                "ssh://[2001:db8::1]:22/x",
                (
                    None,
                    "2001:db8::1",
                    Some(22),
                    Some("/x"),
                    "[2001:db8::1]:22",
                ),
            ),
            ("ssh://[::1]/x", (None, "::1", None, Some("/x"), "::1")),
            (
                "ssh://10.0.0.1:65535/x",
                (None, "10.0.0.1", Some(65535), Some("/x"), "10.0.0.1:65535"),
            ),
            (
                "ssh://web1/a%20b?c#d e//f/../g/",
                (None, "web1", None, Some("/a%20b?c#d e//f/../g/"), "web1"),
            ),
            (
                "ssh://web1/a@b:c/[d]",
                (None, "web1", None, Some("/a@b:c/[d]"), "web1"),
            ),
            (
                "ssh://web1/~user/x",
                (None, "web1", None, Some("/~user/x"), "web1"),
            ),
        ];
        for (text, (user, name, port, path, shown)) in cases {
            let address = read(text).unwrap();
            assert_eq!(address.user.as_deref(), user, "{text}");
            assert_eq!(address.name, name, "{text}");
            assert_eq!(address.port, port, "{text}");
            // Paths compare by their parts, so compare the bytes.
            let read = address.path.as_ref().map(|path| path.as_os_str());
            assert_eq!(read, path.map(OsStr::new), "{text}");
            let server = address.server(Kind::Other);
            assert_eq!(server.to_string(), shown, "{text}");
            assert!(server.is_valid());
        }
        let odd = OsStr::from_bytes(b"ssh://web1/caf\xe9");
        let path = parse(odd).unwrap().path.unwrap();
        assert_eq!(path.as_os_str().as_bytes(), b"/caf\xe9");
    }

    #[test]
    fn what_is_wrong_with_an_address_is_said() {
        for (text, reason) in [
            ("ssh://", NO_NAME),
            ("ssh:///etc/hosts", NO_NAME),
            ("ssh://rt@/x", NO_NAME),
            ("ssh://:22/x", NO_NAME),
            ("ssh://-oProxyCommand=x/x", NAME),
            ("ssh://-web1/x", NAME),
            ("ssh://web 1/x", NAME),
            ("ssh://web1?x", NAME),
            ("ssh://web%31/x", NAME),
            ("ssh://wéb/x", NAME),
            ("ssh://[::1/x", NAME),
            ("ssh://[::1]x/x", NAME),
            ("ssh://[web1]/x", NAME),
            ("ssh://[]/x", NAME),
            ("ssh://web1:0/x", PORT),
            ("ssh://web1:/x", PORT),
            ("ssh://web1:65536/x", PORT),
            ("ssh://web1:+22/x", PORT),
            ("ssh://web1:ssh/x", PORT),
            ("ssh://[::1]:/x", PORT),
            ("ssh://@web1/x", USER),
            ("ssh://-l@web1/x", USER),
            ("ssh://r t@web1/x", USER),
            ("ssh://rt:secret@web1/x", USER),
        ] {
            let expected = format!("Not an ssh:// address: {reason}");
            assert_eq!(read(text), Err(expected), "{text}");
        }
        for text in ["ssh://web1/~", "ssh://web1/~/notes.txt"] {
            let expected = "An address needs the full path from the top of the server, not ~.";
            assert_eq!(read(text), Err(expected.into()));
        }
        for text in ["", "ssh", "ssh:/web1/x", "sshd://x", "https://x", "web1:/x"] {
            assert!(!is_address(OsStr::new(text)), "{text}");
        }
    }

    #[test]
    fn a_target_that_is_gone_gives_nothing_to_log_in_to() {
        let mut config = Config::default();
        config.targets.push(options::Target {
            name: "web1".into(),
            ..options::Target::default()
        });
        let hosts = [Host {
            name: "db1".into(),
            ..Host::default()
        }];
        for (name, expected) in [
            ("web1", Kind::Target),
            ("db1", Kind::Host),
            ("files.example.net", Kind::Other),
        ] {
            assert_eq!(kind(name, &config, &hosts), expected);
            let server = Server::picked(name, expected);
            let to = server.destination(&config).unwrap();
            assert_eq!(to.owner.name, name);
            assert_eq!(to.owner.is_target, expected == Kind::Target);
            let after = server.destination(&Config::default());
            assert_eq!(after.is_none(), expected == Kind::Target, "{name}");
        }
        // A name that became a target since is used as one.
        let server = Server::picked("web1", Kind::Host);
        assert!(server.destination(&config).unwrap().owner.is_target);
    }

    #[test]
    fn servers_are_the_same_by_what_was_typed() {
        let web1 = Server::picked("web1", Kind::Target);
        assert!(web1.is_same(&Server::picked("web1", Kind::Host)));
        for other in [
            Server::picked("web2", Kind::Target),
            Server {
                user: Some("rt".into()),
                ..web1.clone()
            },
            Server {
                port: Some(22),
                ..web1.clone()
            },
        ] {
            assert!(!web1.is_same(&other), "{other}");
        }
    }
}
