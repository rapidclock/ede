//! The servers that the window uses: the settings for their connections, and what
//! `ssh` asks while it logs in.

use super::{AppState, Modal, question::About};
use crate::{
    command::Command,
    editor::{Action, TabId, shared::SessionRow},
    ssh::{
        address::Server,
        connections::{Away, News, State},
    },
    ui::Control,
};

/// Why a session on a server can not be used now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Absence {
    /// Nobody has connected it in this window. So many of its tabs have edits
    /// that were kept when ede was quit.
    NotConnected { kept: usize },
    /// It was connected, and is not any more.
    Away(Away),
}

impl Absence {
    /// What stands behind the name of a session.
    pub(crate) fn word(&self) -> &'static str {
        match self {
            Self::NotConnected { .. } => "not connected",
            Self::Away(away) => away.word(),
        }
    }

    /// What is going on, in a few words.
    pub(crate) fn text(&self) -> String {
        match self {
            Self::NotConnected { kept: 0 } => "not connected".into(),
            Self::NotConnected { kept } => format!("not connected · {}", kept_edits(*kept)),
            Self::Away(away) => away.text(),
        }
    }
}

fn kept_edits(count: usize) -> String {
    match count {
        1 => "1 kept edit".into(),
        count => format!("{count} kept edits"),
    }
}

impl AppState {
    /// How many tabs of a session on this computer have edits that ede keeps, which
    /// are there after a crash.
    pub(crate) fn kept_on_this_computer(&self, session: &SessionRow) -> Option<String> {
        let is_here = session.server.is_none() && session.kept != 0;
        is_here.then(|| kept_edits(session.kept))
    }

    /// Why this session, which can be on a server, can not be used now.
    pub(crate) fn absence(&self, session: &SessionRow) -> Option<Absence> {
        let server = session.server.as_ref()?;
        if session.waits {
            let kept = session.kept;
            return Some(Absence::NotConnected { kept });
        }
        self.connections.as_ref()?.away(server).map(Absence::Away)
    }

    /// The same for the session on screen.
    pub(crate) fn session_absence(&self) -> Option<Absence> {
        self.absence(self.screen.session.as_ref()?)
    }

    /// Whether the session on screen waits for the user to connect it, so that
    /// nothing in it can be used.
    pub(crate) fn waits(&self) -> bool {
        self.screen
            .session
            .as_ref()
            .is_some_and(|session| session.waits)
    }

    /// Whether `command` has to wait until the session on screen is connected.
    /// It works on a text, or would add a tab that nobody could see.
    pub(crate) fn is_held_up(&self, command: Command) -> bool {
        self.waits()
            && match command {
                Command::New
                | Command::Find
                | Command::Replace
                | Command::FindNext
                | Command::FindPrevious
                | Command::ReplaceNext
                | Command::ReplaceAll
                | Command::Save
                | Command::SaveAs
                | Command::SaveAll
                | Command::GoTo
                | Command::Language
                | Command::ToggleFollow
                | Command::TogglePoll
                | Command::RefreshRemote
                | Command::RetryFinish
                | Command::RetryRefresh
                | Command::RetryHighlighting
                | Command::ExportRetained => true,
                Command::SaveCopy => !self.can_copy_unconnected(),
                _ => false,
            }
    }

    /// Whether the text of the tab on screen is on this computer, although its
    /// session is not connected.
    fn can_copy_unconnected(&self) -> bool {
        let page = self.screen.unconnected.as_ref();
        let is_scratch = || {
            let mut tabs = self.screen.tabs.iter();
            tabs.any(|tab| Some(tab.id) == self.screen.tab && tab.scratch)
        };
        page.is_some_and(|page| page.has_kept || is_scratch())
    }

    /// Say why a command does nothing in a session that is not connected.
    pub(super) fn say_held_up(&mut self) {
        if let Some(server) = self.session_server() {
            let text = format!("Not connected to {}. Use Reconnect.", server.name);
            self.message(&text);
        }
    }

    /// The server of the session of `tab`, when ede is not connected to it: a
    /// save would have to wait.
    pub(crate) fn unconnected_server(&self, tab: Option<TabId>) -> Option<&Server> {
        self.tab_server(tab)
            .filter(|server| !matches!(self.state_of(server), State::LoggedIn(..)))
    }

    fn state_of(&self, server: &Server) -> State {
        let connections = self.connections.as_ref();
        let hold = connections.and_then(|connections| connections.find(server));
        hold.map_or(State::New, |hold| hold.state())
    }

    /// Whether Disconnect or Reconnect can do something now.
    pub(crate) fn is_offered(&self, command: Command) -> bool {
        let Some(server) = self.session_server() else {
            return false;
        };
        if self.waits() {
            return command == Command::ReconnectServer;
        }
        match self.state_of(server) {
            State::LoggedIn(..) => command == Command::DisconnectServer,
            State::New | State::Down(_) | State::Away(Away::Disconnected) => {
                command == Command::ReconnectServer
            }
            State::LoggingIn | State::Away(_) => true,
        }
    }

    /// Carry out Disconnect from Server or Reconnect to Server.
    pub(super) fn server_command(&mut self, command: Command) -> Option<Action> {
        let session = self.screen.session.as_ref();
        let session = session.and_then(|session| Some((session.id, session.server.clone()?)));
        let Some((session, server)) = session else {
            self.message("This Session is not on a server");
            return None;
        };
        if self.focus == Some(Control::Reconnect) {
            // The button goes, and the next letters are for the text.
            self.focus = Some(Control::Content);
        }
        let name = &server.name;
        match (self.is_offered(command), command) {
            (true, Command::DisconnectServer) => Some(Action::Disconnect(server)),
            (true, _) => Some(Action::Reconnect(session)),
            (false, Command::DisconnectServer) => {
                self.message(&format!("Not connected to {name}"));
                None
            }
            (false, _) => {
                self.message(&format!("Connected to {name}"));
                None
            }
        }
    }

    /// What the open pane says of the sessions in it that can not be used now.
    fn rows_away(&self) -> Vec<String> {
        let Some(Modal::Sessions(dialog)) = &self.modal else {
            return Vec::new();
        };
        let absent = dialog.rows.iter().filter_map(|row| self.absence(row));
        absent.map(|absence| absence.text()).collect()
    }

    /// Draw what is new about the connections, and what passes with the time.
    fn follow_connections(&mut self, changes: u64) {
        // The editor can have taken in a change first.
        self.dirty |= self.connections_seen != changes;
        self.connections_seen = changes;
        let rows = self.rows_away();
        self.dirty |= self.rows_away != rows;
        self.rows_away = rows;
        // Its button has gone.
        if let (Some(Control::SessionReconnect(id)), Some(Modal::Sessions(dialog))) =
            (self.focus, &self.modal)
        {
            let row = dialog.rows.iter().find(|row| row.id == id);
            if row.and_then(|row| self.absence(row)).is_none() {
                self.focus = Some(Control::SessionList);
            }
        }
    }

    /// Keep the connections in step with the settings, and show the questions of
    /// logins and the hosts for Open Remote.
    pub(crate) fn poll_servers(&mut self) {
        self.poll_open_remote();
        let Some(connections) = self.connections.clone() else {
            return;
        };
        let generation = Some(self.settings_generation);
        if let Some(unread) = self.settings.unread {
            connections.has_no_settings(unread);
        } else if !self.settings.starting && self.configured != generation {
            connections.configure(&self.settings.applied.ssh_config());
            self.configured = generation;
        }
        self.dirty |= connections.poll();
        self.hear_connections();
        self.follow_connections(connections.changes());
    }

    /// Show what the connections have for the user.
    pub(crate) fn hear_connections(&mut self) {
        let Some(connections) = self.connections.clone() else {
            return;
        };
        while let Some(news) = connections.news() {
            match news {
                News::Asked(question) => self.ask(About::Question(question)),
                News::KeyChanged { name, changed } => {
                    self.ask(About::KeyChanged { name, changed });
                }
                News::Told(text) => self.connection_message(&text),
            }
        }
    }
}
