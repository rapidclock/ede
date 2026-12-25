//! What the tests of `ssh` need beside a server: settings that lead to it.

pub(crate) use crate::test_support::sshd::{Server, make_key, make_program, user};

use super::options::{Config, Scope, Target};
use std::path::Path;

impl Server {
    /// A target for this server that uses the accepted key and keeps the
    /// server's keys in `known`.
    pub(crate) fn target(&self, name: &str, known: &Path) -> Target {
        let mut target = Target {
            name: name.into(),
            host: Some("127.0.0.1".into()),
            port: Some(self.port()),
            ..Target::default()
        };
        for (key, value) in [
            ("IdentityFile", self.key().as_str()),
            ("IdentitiesOnly", "yes"),
            ("IdentityAgent", "none"),
            ("UserKnownHostsFile", &known.display().to_string()),
        ] {
            target.options.add(key, value, Scope::Target).unwrap();
        }
        target
    }
}

/// The settings with these targets.
pub(crate) fn config(targets: impl Into<Vec<Target>>) -> Config {
    Config {
        targets: targets.into(),
        drop_after: 45,
        ..Config::default()
    }
}
