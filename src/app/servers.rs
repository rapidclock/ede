//! The servers that the window uses: the settings for their connections, and what
//! `ssh` asks while it logs in.

use super::{AppState, Modal, question::About};
use crate::{
    command::Command,
    editor::{Action, TabId},
    ssh::{
        address::Server,
        connections::{Away, News, State},
    },
    ui::Control,
};

impl AppState {
    /// How it stands with a server that ede was connected to and is not now.
    pub(crate) fn away(&self, server: &Server) -> Option<Away> {
        self.connections.as_ref()?.away(server)
    }

    /// How that stands for the server of the session on screen.
    pub(crate) fn session_away(&self) -> Option<Away> {
        self.away(self.session_server()?)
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
        let Some(server) = self.session_server().cloned() else {
            self.message("This Session is not on a server");
            return None;
        };
        let name = &server.name;
        match (self.is_offered(command), command) {
            (true, Command::DisconnectServer) => Some(Action::Disconnect(server)),
            (true, _) => Some(Action::Reconnect(server)),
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

    /// The servers of the sessions in the open pane, each with what the pane
    /// says of it.
    fn rows_away(&self) -> Vec<String> {
        let Some(Modal::Sessions(dialog)) = &self.modal else {
            return Vec::new();
        };
        let servers = dialog.rows.iter().filter_map(|row| row.server.as_ref());
        let away = servers.filter_map(|server| self.away(server));
        away.map(|away| away.text()).collect()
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
            let server = row.and_then(|row| row.server.as_ref());
            if server.is_none_or(|server| self.away(server).is_none()) {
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
        if !self.settings.starting && self.configured != generation {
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
