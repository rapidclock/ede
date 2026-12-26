//! The servers that the window uses: the settings for their connections, and what
//! `ssh` asks while it logs in.

use super::{AppState, question::About};
use crate::ssh::connections::News;

impl AppState {
    /// Keep the connections in step with the settings, and show the questions of
    /// logins and the hosts for Open Remote.
    pub(crate) fn poll_servers(&mut self) {
        self.poll_open_remote();
        let Some(connections) = self.connections.clone() else {
            return;
        };
        let generation = Some(self.settings_generation);
        if !self.settings.starting && self.configured != generation {
            connections.configure(&self.settings.applied.ssh_config());
            self.configured = generation;
        }
        self.dirty |= connections.poll();
        while let Some(news) = connections.news() {
            match news {
                News::Asked(question) => self.ask(About::Question(question)),
                News::KeyChanged { name, changed } => {
                    self.ask(About::KeyChanged { name, changed });
                }
                News::Told(text) => self.message(&text),
            }
        }
    }
}
