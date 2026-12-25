//! The SSH pages as a user meets them: keys and clicks go in, and the drawn
//! page and the settings file are looked at.

use super::*;
use crate::{
    command::Command, input::Input, runtime::reconcile_layout, settings::Location,
    ssh::tests::Fixture,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect, style::Color};
use std::{
    fs,
    time::{Duration, Instant},
};

const WIDE_AREA: Rect = Rect::new(0, 0, 100, 30);
const USUAL_AREA: Rect = Rect::new(0, 0, 80, 24);
const SMALL_AREA: Rect = Rect::new(0, 0, 40, 8);

/// Settings with the SSH section open.
struct Panel {
    app: AppState,
    area: Rect,
    /// The layout on the screen. As in the program, a new one is made only
    /// when the state says that it changed.
    shown: LayoutSnapshot,
    config: tempfile::TempDir,
}

impl Panel {
    /// With `text` in the settings file.
    fn new(ssh: Option<Ssh>, text: &str) -> Self {
        let config = tempfile::tempdir().unwrap();
        fs::write(config.path().join("config.toml"), text).unwrap();
        let mut app = AppState::new();
        app.config_location = Location::isolated(config.path().to_owned());
        app.settings.startup(&app.config_location);
        app.ssh = ssh;
        let mut panel = Self {
            shown: LayoutSnapshot::for_app(WIDE_AREA, &app, 1),
            app,
            area: WIDE_AREA,
            config,
        };
        panel.until(|panel| !panel.app.settings.starting);
        assert_eq!(panel.app.settings.diagnostic, None);
        panel.show();
        panel
    }

    /// Open Settings at the SSH section.
    fn show(&mut self) {
        self.app.open_settings();
        let layout = self.layout();
        self.app.settings_section(Section::Ssh, &layout);
        self.app.focus = Some(self.draft().focus());
        self.until(|panel| panel.draft().ssh.read && panel.draft().ssh.asked.computer.is_none());
    }

    fn draft(&self) -> &Draft {
        self.app.settings_ui.as_deref().expect("Settings is open")
    }

    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + crate::test_support::timeout();
        loop {
            self.app.poll_settings(None);
            if done(self) {
                return;
            }
            assert!(Instant::now() < end, "{}", self.screen().join("\n"));
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn layout(&mut self) -> LayoutSnapshot {
        reconcile_layout(self.area, &mut self.app, &mut self.shown);
        self.shown.clone()
    }

    fn draw(&mut self) -> Buffer {
        let layout = self.layout();
        let focus = self.app.focus.expect("a focus");
        assert!(layout.contains(focus), "{focus:?} is not on the screen");
        let backend = TestBackend::new(self.area.width, self.area.height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, &self.app, &layout))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn screen(&mut self) -> Vec<String> {
        let buffer = self.draw();
        let line = |y| (0..buffer.area.width).map(move |x| (x, y));
        (0..buffer.area.height)
            .map(|y| line(y).map(|place| buffer[place].symbol()).collect())
            .collect()
    }

    /// The lines of the page, without the ones after its last text.
    fn page(&mut self) -> Vec<String> {
        let screen = self.screen();
        let layout = self.layout();
        let pane = layout.overlay.unwrap();
        let compact = crate::ui::settings_compact(pane);
        let left = usize::from(pane.x) + if compact { 1 } else { 23 };
        let lines = usize::from(pane.y) + 1 + usize::from(compact)..usize::from(pane.bottom()) - 2;
        let inside = usize::from(pane.width) - 2 - if compact { 0 } else { 22 };
        let mut page: Vec<String> = screen[lines]
            .iter()
            .map(|line| line.chars().skip(left).take(inside).collect::<String>())
            .map(|line| line.trim_end().to_owned())
            .collect();
        while page.last().is_some_and(String::is_empty) {
            page.pop();
        }
        page
    }

    fn title(&mut self) -> String {
        let title = self
            .screen()
            .remove(self.layout().overlay.unwrap().y.into());
        title.trim_matches(['┌', '─', '┐', ' ']).to_owned()
    }

    /// The last line of the pane, where messages are.
    fn message(&mut self) -> String {
        let bottom = self.layout().overlay.unwrap().bottom() - 1;
        let line = self.screen().remove(bottom.into());
        line.trim_matches(['└', '─', '┘', ' ']).to_owned()
    }

    fn footer(&mut self) -> String {
        let bottom = self.layout().overlay.unwrap().bottom() - 2;
        let line = self.screen().remove(bottom.into());
        line.trim_matches(['│', ' ']).to_owned()
    }

    fn press(&mut self, code: KeyCode) {
        let layout = self.layout();
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        self.app.input(Input::Key(key), &layout);
        self.layout();
    }

    fn keys(&mut self, codes: &[KeyCode]) {
        for code in codes {
            self.press(*code);
        }
    }

    fn text(&mut self, text: &str) {
        for ch in text.chars() {
            self.press(KeyCode::Char(ch));
        }
    }

    /// Replace what the open field holds.
    fn replace(&mut self, text: &str) {
        while !self.draft().field.is_empty() {
            self.press(KeyCode::Backspace);
        }
        self.text(text);
    }

    fn click(&mut self, control: Control) {
        let layout = self.layout();
        let area = layout
            .target_area(control)
            .unwrap_or_else(|| panic!("{control:?} is not on the screen"));
        self.click_at(area.x + area.width.min(3) / 2, area.y);
    }

    fn click_at(&mut self, column: u16, row: u16) {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            self.mouse(kind, (column, row));
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) {
        let layout = self.layout();
        let mouse = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        self.app.input(Input::Pointer(mouse), &layout);
    }

    /// Put the cursor on `spot` and press Enter.
    fn enter(&mut self, spot: Spot) {
        let draft = self.app.settings_ui.as_deref_mut().unwrap();
        draft.ssh.cursor = spot;
        draft.ssh.removing = false;
        draft.generation += 1;
        self.app.focus = Some(draft.focus());
        self.press(KeyCode::Enter);
    }

    /// Show another page of the sidebar.
    fn group(&mut self, page: SshPage) {
        self.app.settings_group(Group::Ssh(page));
        self.app.focus = Some(self.draft().focus());
    }

    /// Save, and wait for what comes of it.
    fn save(&mut self) {
        self.command(Command::SaveSettings);
        self.until(|panel| {
            let draft = panel.app.settings_ui.as_deref();
            draft.is_none_or(|draft| !matches!(draft.page, Page::Writing { .. }))
        });
    }

    fn command(&mut self, command: Command) {
        let layout = self.layout();
        self.app.input(Input::Command(command), &layout);
    }

    fn file(&self) -> String {
        fs::read_to_string(self.config.path().join("config.toml")).unwrap()
    }

    /// Whether `text` is on the page in red.
    fn is_red(&mut self, text: &str) -> bool {
        let lines = self.screen();
        let row = lines.iter().position(|line| line.contains(text));
        let row = row.unwrap_or_else(|| panic!("no {text}: {}", lines.join("\n")));
        let column = lines[row].split(text).next().unwrap().chars().count();
        self.draw()[(column as u16, row as u16)].fg == Color::Red
    }
}

const TWO_TARGETS: &str = "\
[[ssh.targets]]
name = \"buildbox\"
host = \"buildbox.lan\"
user = \"rt\"

[[ssh.targets]]
name = \"nas\"
host = \"192.168.1.20\"
port = 2222
user = \"admin\"
";

const HOSTS: &str = "\
Host web1
  HostName web1.example.com
  User rt
Host nas
  Port 22
Host db-staging
  HostName 10.0.4.17
  Port 2222
  User deploy
Host *
  User nobody
";

/// C11: SSH is between Remote and Keyboard Shortcuts, its pages are listed
/// under it, and they follow each other with the arrow keys.
#[test]
fn ssh_has_three_pages_in_the_sidebar() {
    let mut panel = Panel::new(None, "");
    let screen = panel.screen().join("\n");
    let sidebar: Vec<String> = (screen.lines())
        .map(|line| line.chars().skip(1).take(21).collect::<String>())
        .map(|line| line.trim_end().to_owned())
        .collect();
    let at = sidebar.iter().position(|line| line == "[SSH]").unwrap();
    assert_eq!(
        sidebar[at - 1..at + 5],
        [
            "[Remote]",
            "[SSH]",
            "  Targets",
            "  Global Options",
            "  Connection",
            "[Keyboard Shortcuts]"
        ]
    );
    assert!(panel.title().starts_with("Settings · SSH › Targets · "));
    panel.app.focus = Some(Control::SettingsSection(Section::Ssh));
    let group = |page| Some(Control::SettingsGroup(Group::Ssh(page)));
    for (page, title) in [
        (SshPage::Targets, "Settings · SSH › Targets · "),
        (SshPage::Options, "Settings · SSH › Global Options · "),
        (SshPage::Connection, "Settings · SSH › Connection · "),
    ] {
        panel.press(KeyCode::Down);
        assert_eq!(panel.app.focus, group(page));
        assert!(panel.title().starts_with(title), "{}", panel.title());
    }
    panel.press(KeyCode::Down);
    assert_eq!(panel.draft().section(), Section::Keyboard);
    panel.press(KeyCode::Up);
    assert_eq!(panel.draft().section(), Section::Ssh);
}

/// C11: a narrow pane shows the section in its header and the pages in a
/// selector, down to the smallest window.
#[test]
fn a_narrow_pane_selects_the_pages_above_the_rows() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    panel.area = Rect::new(0, 0, 60, 16);
    assert!(panel.screen().join("\n").contains("[Remote] [SSH] [Keys]"));
    assert_eq!(
        panel.page()[..5],
        [
            "[‹] [Targets]        [›]",
            "Targets stored by ede",
            "> + <",
            "[ - ] buildbox      rt@buildbox.lan                      ›",
            "[ - ] nas           admin@192.168.1.20:2222              ›"
        ]
    );
    panel.press(KeyCode::Up);
    let targets = Control::SettingsGroup(Group::Ssh(SshPage::Targets));
    assert_eq!(panel.app.focus, Some(targets));
    panel.press(KeyCode::Right);
    assert!(panel.title().contains("SSH › Global Options"));
    panel.press(KeyCode::Left);

    panel.area = SMALL_AREA;
    panel.press(KeyCode::Down);
    for _ in 0..3 {
        // The row with the focus is always drawn.
        panel.screen();
        panel.press(KeyCode::Down);
    }
    assert!(
        panel
            .page()
            .iter()
            .any(|line| line.starts_with("[ - ] nas"))
    );
    // A target's page has no selector, and the way back is a button.
    panel.press(KeyCode::Enter);
    assert!(panel.page()[0].starts_with("Server"), "{:?}", panel.page());
    assert!(panel.screen().join("\n").contains("[Back]"));
    for _ in 0..FIELDS.iter().map(|(_, fields)| fields.len()).sum::<usize>() + 2 {
        panel.screen();
        panel.press(KeyCode::Down);
    }
    assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::Effect)));
    // Up on the first row leads to the section.
    panel.keys(&[KeyCode::Home, KeyCode::Up]);
    let section = Control::SettingsSection(Section::Ssh);
    assert_eq!(panel.app.focus, Some(section));
}

/// C11: both lists, with a host that is in both listed once.
#[test]
fn targets_come_before_the_hosts_of_the_ssh_config() {
    let fixture = Fixture::script("OpenSSH_9.6p1", "exit 1\n");
    fixture.user(HOSTS);
    let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
    let row = |text: &str| format!("{text:<75}›");
    assert_eq!(
        panel.page(),
        [
            "Targets stored by ede".to_owned(),
            "> + <".to_owned(),
            row("[ - ] buildbox      rt@buildbox.lan"),
            row("[ - ] nas           admin@192.168.1.20:2222 · also in ssh config"),
            "Hosts from your ssh config".to_owned(),
            row("      web1          rt@web1.example.com"),
            row("      db-staging    deploy@10.0.4.17:2222"),
        ]
    );
    let buffer = panel.draw();
    let add = panel.layout();
    let add = add
        .target_area(Control::SettingsSsh(Spot::AddTarget))
        .unwrap();
    assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::AddTarget)));
    assert_eq!(buffer[(add.x, add.y)].symbol(), ">");
    // Down goes through both lists.
    let mut visited = Vec::new();
    for _ in 0..5 {
        panel.press(KeyCode::Down);
        visited.push(panel.draft().ssh.cursor);
    }
    let last = Spot::Host(2);
    let (targets, hosts) = ([Spot::Target(0), Spot::Target(1)], [Spot::Host(0), last]);
    assert_eq!(visited, [&targets[..], &hosts, &[last]].concat());

    // Names are compared as `ssh` does: `Web1` is not `web1` to it.
    let mut other = Panel::new(Some(fixture.ssh()), "[[ssh.targets]]\nname = \"Web1\"\n");
    let page = other.page();
    assert_eq!(page[2], row("[ - ] Web1"));
    assert_eq!(page[4], row("      web1          rt@web1.example.com"));
}

/// C11: without hosts and targets the page says so.
#[test]
fn an_empty_list_of_hosts_is_named() {
    let fixture = Fixture::script("OpenSSH_9.6p1", "exit 1\n");
    let mut panel = Panel::new(Some(fixture.ssh()), "");
    let empty = [
        "Targets stored by ede",
        "> + <",
        "Hosts from your ssh config",
        " No hosts found in ~/.ssh/config",
    ];
    assert_eq!(panel.page(), empty);
    // Hosts that only have a target of ede are not listed, but found.
    fixture.user("Host nas\n");
    let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
    assert_eq!(panel.page().last().unwrap(), "Hosts from your ssh config");
}

/// C11, C12: a target is added by its name, and its rows are edited in place.
/// The settings file holds what was typed.
#[test]
fn a_target_is_added_and_edited_in_place() {
    let mut panel = Panel::new(None, "");
    panel.press(KeyCode::Enter);
    assert_eq!(panel.app.focus, Some(Control::SettingsField));
    let row = panel.page().remove(1);
    assert!(row.ends_with("[Add] [Cancel]"), "{row}");
    panel.text(" buildbox ");
    assert!(panel.title().ends_with("*"), "{}", panel.title());
    panel.press(KeyCode::Enter);
    assert!(
        panel
            .title()
            .starts_with("Settings · SSH › Targets › buildbox · ")
    );
    let field = |field| Some(Control::SettingsSsh(Spot::Field(field)));
    assert_eq!(panel.app.focus, field(Field::Host));
    assert_eq!(
        panel.page(),
        [
            "Server",
            " Name                      buildbox",
            ">Host                      (not set)",
            " Port                      22 (default)",
            " User                      (not set)",
            "Keys and identity",
            " Key file                  (not set)",
            " Jump host                 (not set)",
            " UserKnownHostsFile        (not set)",
            " StrictHostKeyChecking     (not set)",
            "Algorithms",
            " Ciphers                   (not set)",
            " KexAlgorithms             (not set)",
            " HostKeyAlgorithms         (not set)",
            " MACs                      (not set)",
            " PubkeyAcceptedAlgorithms  (not set)",
            "Connection",
            " Drop a silent connection after (s)  (not set)",
            "Other",
            " More options (0) ›",
            " Values in effect ›",
        ]
    );
    assert!(panel.footer().starts_with("[Back]"), "{}", panel.footer());
    assert!(!panel.footer().contains("Reload"));

    // Host, Port, User, the key file and the drop time.
    let down = [KeyCode::Down];
    panel.press(KeyCode::Enter);
    let row = panel.page().remove(2);
    assert!(
        row.starts_with(">Host") && row.ends_with("[Save] [Cancel]"),
        "{row}"
    );
    panel.text("buildbox.lan");
    panel.press(KeyCode::Enter);
    assert_eq!(panel.app.focus, field(Field::Host));
    panel.keys(&down);
    panel.press(KeyCode::Enter);
    panel.text("70000");
    panel.press(KeyCode::Enter);
    assert_eq!(
        panel.app.focus,
        Some(Control::SettingsField),
        "it stays open"
    );
    assert!(
        panel.is_red("Enter a whole number from 1 to 65,535"),
        "{:?}",
        panel.page()
    );
    panel.replace("2222");
    panel.press(KeyCode::Enter);
    panel.keys(&down);
    panel.press(KeyCode::Enter);
    panel.text("rt");
    panel.press(KeyCode::Enter);
    panel.keys(&down);
    panel.press(KeyCode::Enter);
    panel.text("~/.ssh/id_ed25519");
    panel.press(KeyCode::Enter);
    panel.enter(Spot::Field(Field::DropAfter));
    panel.text("4");
    panel.press(KeyCode::Enter);
    assert!(panel.is_red("Enter a whole number from 5 to 3,600"));
    panel.replace("20");
    panel.press(KeyCode::Enter);
    let page = panel.page();
    assert_eq!(page[2], " Host                      buildbox.lan");
    assert_eq!(page[3], " Port                      2222");
    assert_eq!(page[6], " Key file                  ~/.ssh/id_ed25519");
    assert_eq!(page[17], ">Drop a silent connection after (s)  20");

    panel.save();
    assert!(!panel.title().contains('*'), "{}", panel.title());
    assert!(panel.title().contains("› buildbox"), "the page stays open");
    assert_eq!(
        panel.file(),
        "[[ssh.targets]]\nname = \"buildbox\"\nhost = \"buildbox.lan\"\nport = 2222\n\
         user = \"rt\"\ndrop_silent_after_seconds = 20\n\n[ssh.targets.options]\n\
         IdentityFile = \"~/.ssh/id_ed25519\"\n"
    );

    // An empty value is one that is not set.
    for field in [
        Field::Host,
        Field::Port,
        Field::User,
        Field::Option(KEY_FILE),
        Field::DropAfter,
    ] {
        panel.enter(Spot::Field(field));
        panel.replace("  ");
        panel.press(KeyCode::Enter);
    }
    panel.save();
    assert_eq!(panel.file(), "[[ssh.targets]]\nname = \"buildbox\"\n");
    // Back leads to the row of the target.
    panel.press(KeyCode::Esc);
    let target = Control::SettingsSsh(Spot::Target(0));
    assert_eq!(panel.app.focus, Some(target));
    assert!(panel.title().starts_with("Settings · SSH › Targets · "));
}

/// C5: a name is checked, used once, and never changes the target it belongs
/// to when it is refused.
#[test]
fn a_name_is_used_once() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    for (name, reason) in [
        ("BuildBox", "buildbox is already listed"),
        ("-x", "A name has 1 to 64 letters, digits, dots, _ and -"),
        ("a b", "A name has 1 to 64 letters, digits, dots, _ and -"),
    ] {
        panel.enter(Spot::AddTarget);
        panel.text(name);
        panel.press(KeyCode::Enter);
        assert!(panel.is_red(reason), "{name}: {:?}", panel.page());
        assert_eq!(panel.message(), "", "said once");
        panel.press(KeyCode::Esc);
        assert_eq!(panel.draft().revision.ssh.targets.len(), 2);
        assert!(!panel.page().join("\n").contains(reason));
    }
    // Nothing typed is no target.
    panel.keys(&[KeyCode::Enter, KeyCode::Enter]);
    assert_eq!(panel.draft().revision.ssh.targets.len(), 2);
    assert!(!panel.draft().dirty());

    panel.enter(Spot::Target(1));
    panel.enter(Spot::Field(Field::Name));
    panel.replace("BUILDBOX");
    panel.press(KeyCode::Enter);
    assert!(panel.is_red("buildbox is already listed"));
    panel.replace("NAS");
    panel.press(KeyCode::Enter);
    assert!(panel.title().contains("Targets › NAS"), "{}", panel.title());
    // An empty name is refused, too.
    panel.enter(Spot::Field(Field::Name));
    panel.replace("");
    panel.press(KeyCode::Enter);
    assert_eq!(panel.app.focus, Some(Control::SettingsField));
    assert_eq!(panel.draft().revision.ssh.targets[1].name, "NAS");
}

/// C5: there is room for 256 targets.
#[test]
fn the_number_of_targets_has_a_limit() {
    let targets: String = (0..TARGETS)
        .map(|index| format!("[[ssh.targets]]\nname = \"t{index}\"\n"))
        .collect();
    let mut panel = Panel::new(None, &targets);
    panel.enter(Spot::AddTarget);
    panel.text("one-more");
    panel.press(KeyCode::Enter);
    assert!(panel.is_red("At most 256 targets"));
}

/// C11: `[ - ]` and Delete ask first, and the focus goes to the next row.
#[test]
fn a_target_is_deleted_after_a_question() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    panel.keys(&[KeyCode::Down, KeyCode::Left]);
    let remove = Control::SettingsSshRemove(Spot::Target(0));
    assert_eq!(panel.app.focus, Some(remove));
    // Up and down keep to the buttons, right goes back to the text.
    panel.press(KeyCode::Down);
    let next = Control::SettingsSshRemove(Spot::Target(1));
    assert_eq!(panel.app.focus, Some(next));
    panel.keys(&[KeyCode::Up, KeyCode::Right]);
    let text = Control::SettingsSsh(Spot::Target(0));
    assert_eq!(panel.app.focus, Some(text));
    panel.keys(&[KeyCode::Left, KeyCode::Enter]);
    let row = panel.page().remove(2);
    assert_eq!(
        row,
        format!(
            "{:<59}[Delete] >Cancel<",
            "      buildbox      rt@buildbox.lan"
        )
    );
    panel.press(KeyCode::Enter);
    assert_eq!(
        panel.draft().revision.ssh.targets.len(),
        2,
        "Cancel is chosen"
    );

    // A click on the page in the sidebar is no answer. The question goes.
    panel.press(KeyCode::Delete);
    panel.click(Control::SettingsGroup(Group::Ssh(SshPage::Targets)));
    assert_eq!(panel.draft().page, Page::List);
    assert_eq!(panel.draft().revision.ssh.targets.len(), 2);

    panel.enter(Spot::AddTarget);
    panel.keys(&[KeyCode::Esc, KeyCode::Down, KeyCode::Delete]);
    assert_eq!(panel.draft().page, Page::SshDelete(Spot::Target(0)));
    panel.click(Control::SettingsButton(Button::RowDelete));
    assert_eq!(
        panel.app.focus,
        Some(text),
        "the next target took its place"
    );
    assert_eq!(panel.draft().revision.ssh.targets[0].name, "nas");
    panel.press(KeyCode::Delete);
    panel.click(Control::SettingsButton(Button::RowDelete));
    assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::AddTarget)));
    panel.save();
    assert_eq!(panel.file(), "");
}

/// C11: an option has a field for its name and one for its value.
#[test]
fn options_are_added_edited_and_deleted() {
    let mut panel = Panel::new(None, "");
    panel.group(SshPage::Options);
    let note = " Used for every SSH connection unless the target or your ssh config sets the";
    assert_eq!(
        panel.page(),
        [note, " option", ">+<"].map(|line| line.replace(">+<", "> + <"))
    );
    panel.press(KeyCode::Enter);
    let row = panel.page().remove(2);
    assert_eq!(
        row,
        format!("{:<32}{:<30}[Add] [Cancel]", "      Key", "Value"),
        "empty fields say what belongs in them"
    );
    panel.text("AddKeysToAgent");
    // The value is missing: Enter goes there.
    panel.press(KeyCode::Enter);
    assert_eq!(panel.draft().ssh.other, "AddKeysToAgent");
    panel.text("yes");
    panel.press(KeyCode::Enter);
    let option = |setting, value| Spot::Option(Slot { setting, value });
    assert_eq!(panel.app.focus, Some(Control::SettingsSsh(option(0, 0))));
    assert_eq!(panel.page()[3], "[ - ] AddKeysToAgent            yes");

    // Tab and Shift+Tab go through both fields and the buttons.
    panel.enter(Spot::AddOption);
    panel.text("IdentityFile");
    panel.press(KeyCode::Tab);
    panel.text("~/.ssh/id_ed25519");
    panel.press(KeyCode::BackTab);
    assert_eq!(panel.draft().field, "IdentityFile");
    panel.keys(&[KeyCode::Tab, KeyCode::Tab]);
    let add = Control::SettingsButton(Button::RowAdd);
    assert_eq!(panel.app.focus, Some(add));
    panel.press(KeyCode::Enter);
    assert_eq!(
        panel.page()[4],
        "[ - ] IdentityFile              ~/.ssh/id_ed25519"
    );
    // An option that adds up can have a second value; another one not.
    panel.enter(Spot::AddOption);
    panel.text("identityfile");
    panel.press(KeyCode::Tab);
    panel.text("~/.ssh/id_work");
    panel.press(KeyCode::Enter);
    assert_eq!(panel.app.focus, Some(Control::SettingsSsh(option(1, 1))));
    panel.enter(Spot::AddOption);
    panel.text("addkeystoagent");
    panel.press(KeyCode::Tab);
    panel.text("no");
    panel.press(KeyCode::Enter);
    assert!(
        panel.is_red("addkeystoagent is already set"),
        "{:?}",
        panel.page()
    );
    panel.press(KeyCode::Esc);

    // Enter on a row edits its value; its name is a click or Shift+Tab away.
    panel.enter(option(0, 0));
    assert_eq!(panel.draft().field, "yes");
    let row = panel.page().remove(3);
    assert!(
        row.starts_with("      AddKeysToAgent            yes"),
        "{row}"
    );
    assert!(row.ends_with("[Save] [Cancel]"), "{row}");
    panel.click(Control::SettingsSshCell);
    assert_eq!(panel.draft().field, "AddKeysToAgent");
    assert_eq!(panel.app.focus, Some(Control::SettingsField));
    panel.replace("Compression");
    panel.press(KeyCode::Enter);
    panel.save();
    assert_eq!(
        panel.file(),
        "[ssh.options]\nCompression = \"yes\"\n\
         IdentityFile = [\"~/.ssh/id_ed25519\", \"~/.ssh/id_work\"]\n"
    );
    panel.app.focus = Some(panel.draft().focus());
    panel.enter(option(1, 0));
    panel.press(KeyCode::Esc);
    panel.press(KeyCode::Delete);
    panel.click(Control::SettingsButton(Button::RowDelete));
    panel.save();
    assert!(!panel.file().contains("id_ed25519"), "{}", panel.file());
}

/// C5: what an option can not be, each with its reason under the row.
#[test]
fn a_refused_option_says_why_under_its_row() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    let refused = |panel: &mut Panel, key: &str, reason: &str| {
        panel.enter(Spot::AddOption);
        panel.text(key);
        panel.press(KeyCode::Tab);
        panel.text("x");
        panel.press(KeyCode::Enter);
        assert!(panel.is_red(reason), "{key}: {:?}", panel.page());
        panel.press(KeyCode::Esc);
    };
    panel.group(SshPage::Options);
    let drop = "Use \"Drop a silent connection after\" instead.";
    refused(
        &mut panel,
        "Host",
        "Host is not an option. Add a target instead.",
    );
    refused(&mut panel, "ServerAliveInterval", drop);
    refused(
        &mut panel,
        "RemoteCommand",
        "ede sets RemoteCommand itself for its connections.",
    );
    panel.group(SshPage::Targets);
    panel.enter(Spot::Target(0));
    panel.enter(Spot::More);
    assert!(panel.title().contains("buildbox › More options"));
    refused(&mut panel, "user", "Use the User row of the target.");
    refused(&mut panel, "HostName", "Use the Host row of the target.");
    assert!(!panel.draft().dirty());
}

/// C11: an option with a row on the target's page is shown there however it was
/// entered, and only its further values are among the others.
#[test]
fn an_option_with_a_row_of_its_own_is_shown_there() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    panel.enter(Spot::Target(0));
    panel.enter(Spot::More);
    let mut add = |key: &str, value: &str| {
        panel.enter(Spot::AddOption);
        panel.text(key);
        panel.press(KeyCode::Tab);
        panel.text(value);
        panel.press(KeyCode::Enter);
        (panel.page(), panel.message())
    };
    let (page, message) = add("proxyjump", "bastion");
    assert_eq!(page, ["> + <"]);
    assert_eq!(
        message,
        "Jump host has a row of its own on the target's page"
    );
    let (page, message) = add("Compression", "yes");
    assert_eq!(page, ["[ + ]", "[ - ] Compression               yes"]);
    assert_eq!(message, "");
    add("IdentityFile", "~/.ssh/a");
    let (page, _) = add("IdentityFile", "~/.ssh/b");
    assert_eq!(page[2], "[ - ] IdentityFile              ~/.ssh/b");
    panel.press(KeyCode::Esc);
    let page = panel.page();
    assert!(page.contains(&" Key file                  ~/.ssh/a".to_owned()));
    assert!(page.contains(&" Jump host                 bastion".to_owned()));
    assert!(page.contains(&">More options (2) ›".to_owned()), "{page:?}");
}

/// C11, C3: the general drop time has its page, with its range and what it does.
#[test]
fn the_connection_page_sets_the_general_drop_time() {
    let mut panel = Panel::new(None, "");
    panel.group(SshPage::Connection);
    assert_eq!(
        panel.page(),
        [
            "Dropped connections",
            ">Drop a silent connection after (s)  45 (default)   5–3,600",
            " ede asks the server for a sign of life and drops the connection when none",
            " arrives in this time. Your ssh config and a target's own value come first.",
        ]
    );
    panel.press(KeyCode::Enter);
    assert_eq!(panel.draft().field, "45");
    assert!(!panel.draft().dirty());
    panel.replace("3601");
    panel.press(KeyCode::Enter);
    assert!(panel.is_red("Enter a whole number from 5 to 3,600"));
    panel.replace("1200");
    panel.press(KeyCode::Enter);
    let row = " Drop a silent connection after (s)  1,200   5–3,600".replacen(' ', ">", 1);
    assert_eq!(panel.page()[1], row);
    panel.save();
    assert_eq!(panel.file(), "[ssh]\ndrop_silent_after_seconds = 1200\n");
}

/// C10: Restore Defaults keeps the targets and says so.
#[test]
fn restoring_the_defaults_keeps_the_targets() {
    let text = format!(
        "[ssh]\ndrop_silent_after_seconds = 9\n\n[ssh.options]\nCompression = \"yes\"\n\n{TWO_TARGETS}"
    );
    let mut panel = Panel::new(None, &text);
    panel.group(SshPage::Options);
    panel.command(Command::RestoreDefaults);
    assert_eq!(panel.message(), "Targets stored by ede are kept.");
    assert_eq!(panel.page().last().unwrap(), "> + <");
    panel.save();
    assert_eq!(panel.file(), format!("[ssh]\n\n{TWO_TARGETS}"));
    // Without targets there is nothing to say.
    let mut panel = Panel::new(None, "[ssh]\ndrop_silent_after_seconds = 9\n");
    panel.command(Command::RestoreDefaults);
    assert_eq!(panel.message(), "");
}

/// C3, C11: what `ssh` will use, for a target and for a host of the ssh config,
/// with the way there and back.
#[test]
fn values_in_effect_are_those_of_ssh() {
    let Some(fixture) = Fixture::real() else {
        return;
    };
    fixture.user(
        "Host web1\n  HostName web1.example.com\n  User rt\n  ServerAliveInterval 20\n  \
         IdentityFile ~/.ssh/one\n  IdentityFile ~/.ssh/two\n  StrictHostKeyChecking no\n",
    );
    let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
    panel.enter(Spot::Host(0));
    assert_eq!(
        panel.page(),
        [
            " From your ssh config. ede does not change that file.",
            ">Values in effect ›",
            " [Add ede options for this host]",
        ]
    );
    assert!(
        panel.title().contains("Targets › web1 ·"),
        "{}",
        panel.title()
    );
    panel.press(KeyCode::Enter);
    assert!(panel.title().contains("web1 › Values in effect"));
    assert_eq!(panel.page(), ["What ssh will use for web1", " Asking ssh…"]);
    let back = Control::SettingsButton(Button::Back);
    assert_eq!(panel.app.focus, Some(back));
    panel.until(|panel| panel.draft().ssh.effect.is_some());
    let page = panel.page();
    let expected = [
        "What ssh will use for web1",
        ">Host                      web1.example.com",
        " Port                      22",
        " User                      rt",
        " Key files                 ~/.ssh/one, ~/.ssh/two",
        " Jump host                 none",
        " UserKnownHostsFile        ~/.ssh/known_hosts ~/.ssh/known_hosts2",
        " StrictHostKeyChecking     no",
    ];
    // Versions of `ssh` differ in whether they write the home folder as `~`.
    for (line, expected) in page.iter().zip(expected) {
        if !expected.contains('~') {
            assert_eq!(line, expected);
        }
    }
    let line = |start: &str| {
        let line = page.iter().find(|line| line.starts_with(start));
        line.unwrap_or_else(|| panic!("no {start}: {page:#?}"))
            .clone()
    };
    assert!(line(" Key files").contains("/one, ") && line(" Key files").ends_with("/two"));
    assert!(line(" Ciphers  ").ends_with('…'), "{page:#?}");
    assert_eq!(
        line(" Drop a silent"),
        " Drop a silent connection after  60 s (ServerAliveInterval 20 × 3)"
    );
    // The last row opens all values, by key.
    panel.press(KeyCode::End);
    panel.press(KeyCode::Enter);
    assert!(panel.title().contains("Values in effect › All values"));
    let Some(Effect::Values { all, .. }) = &panel.draft().ssh.effect else {
        panic!("the values are kept");
    };
    let (count, first) = (all.len(), all[0].clone());
    assert!(all.is_sorted_by_key(|(key, _)| key.to_ascii_lowercase()));
    assert_eq!(line(" All values"), format!(" All values ({count}) ›"));
    assert!(count > 40, "{count}");
    assert!(panel.page()[1].starts_with(&format!(">{}", first.0)));
    panel.press(KeyCode::End);
    assert_eq!(panel.draft().ssh.cursor, Spot::Value(count - 1));
    panel.screen();
    // Nothing on it can be changed.
    panel.press(KeyCode::Enter);
    assert_eq!(panel.draft().page, Page::List);
    assert!(!panel.draft().dirty());
    for title in [
        "web1 › Values in effect ·",
        "Targets › web1 ·",
        "SSH › Targets ·",
    ] {
        panel.press(KeyCode::Esc);
        assert!(panel.title().contains(title), "{}", panel.title());
    }
    assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::Host(0))));
}

/// C11: the draft is asked about as it stands, also before it is saved.
#[test]
fn values_in_effect_include_what_is_not_saved_yet() {
    let Some(fixture) = Fixture::real() else {
        return;
    };
    let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
    panel.enter(Spot::Target(0));
    for (host, shown) in [("first.lan", "first.lan"), ("second.lan", "second.lan")] {
        panel.enter(Spot::Field(Field::Host));
        panel.replace(host);
        panel.press(KeyCode::Enter);
        panel.enter(Spot::Effect);
        panel.until(|panel| panel.draft().ssh.effect.is_some());
        assert_eq!(
            panel.page()[1],
            format!(">Host                      {shown}")
        );
        panel.press(KeyCode::Left);
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::Effect)));
    }
    assert_eq!(panel.file(), TWO_TARGETS);
}

/// Nobody waits for the values once their page is left: `ssh` is ended.
#[test]
fn a_question_ends_with_its_page() {
    let fixture = Fixture::script("OpenSSH_9.6", "sleep 60\n");
    let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
    panel.enter(Spot::Target(0));
    panel.enter(Spot::Effect);
    panel.until(|panel| panel.draft().ssh.asked.values.is_some());
    let asked = panel.draft().ssh.asked.values.as_ref();
    let stop = Arc::clone(&asked.expect("a question").1.0);
    assert!(!stop.load(Ordering::Acquire));
    // There is no row yet: the focus is on [Back].
    panel.press(KeyCode::Enter);
    assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::Effect)));
    assert!(stop.load(Ordering::Acquire));
}

/// C11: in place of the values, why there are none.
#[test]
fn values_that_ssh_did_not_give_are_explained() {
    let Some(fixture) = Fixture::real() else {
        return;
    };
    let text = format!("{TWO_TARGETS}options = {{ Ciphers = \"rot13\" }}\n");
    let mut panel = Panel::new(Some(fixture.ssh()), &text);
    panel.enter(Spot::Target(1));
    panel.enter(Spot::Effect);
    panel.until(|panel| panel.draft().ssh.effect.is_some());
    let page = panel.page().join("\n");
    assert!(
        page.contains("nas · Ciphers: ssh: Bad SSH2 cipher spec 'rot13'"),
        "{page}"
    );
    assert!(panel.is_red("Bad SSH2"));
    assert!(!page.contains("All values"));

    // An `ssh` that takes too long. The question ends with the page.
    let config = Config::default();
    let Effect::Failed(late) = Effect::new(Answer::Late, &config) else {
        panic!("no values");
    };
    assert_eq!(late, "ssh did not answer in 5 seconds");
    let slow = Fixture::script("OpenSSH_9.6p1", "echo $$ > \"$0.pid\"; exec sleep 60\n");
    let mut panel = Panel::new(Some(slow.ssh()), TWO_TARGETS);
    panel.enter(Spot::Target(1));
    panel.enter(Spot::Effect);
    let started = slow.home.with_file_name("ssh.pid");
    panel.until(|_| fs::read_to_string(&started).is_ok_and(|pid| pid.ends_with('\n')));
    assert_eq!(panel.page()[1], " Asking ssh…");
    let pid = fs::read_to_string(&started).unwrap();
    let pid = nix::unistd::Pid::from_raw(pid.trim().parse().unwrap());
    panel.press(KeyCode::Esc);
    panel.until(|_| nix::sys::signal::kill(pid, None).is_err());
}

/// C7, C11: an `ssh` that never answers. The page says so by itself, and the
/// settings are saved with a message.
#[test]
fn an_ssh_that_does_not_answer_stops_nothing() {
    let fixture = Fixture::script("OpenSSH_9.6p1", "exec sleep 60\n");
    let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
    panel.enter(Spot::Target(0));
    panel.enter(Spot::Effect);
    panel.until(|panel| panel.draft().ssh.effect.is_some());
    let page = panel.page().join("\n");
    assert!(page.contains("ssh did not answer in 5 seconds"), "{page}");
    panel.press(KeyCode::Esc);
    panel.enter(Spot::Field(Field::Host));
    panel.replace("first.lan");
    panel.press(KeyCode::Enter);
    panel.save();
    let name = panel.draft().revision.ssh.targets[0].name.clone();
    assert_eq!(
        panel.message(),
        format!("SSH options of {name} were not checked: ssh did not answer in 5 seconds")
    );
    assert!(panel.file().contains("host = \"first.lan\""));
}

/// The summary of what `ssh -G` prints, where its words need a translation.
#[test]
fn the_summary_puts_the_answer_of_ssh_in_words() {
    let values = |lines: &[(&str, &str)]| {
        let own = |(key, value): &(&str, &str)| (key.to_string(), value.to_string());
        summary(&lines.iter().map(own).collect::<Vec<_>>())
    };
    let find = |rows: &[(&str, String)], label: &str| {
        let row = rows.iter().find(|(other, _)| *other == label);
        row.unwrap().1.clone()
    };
    for (word, shown) in [
        ("true", "yes"),
        ("false", "no"),
        ("accept-new", "accept-new"),
    ] {
        let rows = values(&[("stricthostkeychecking", word)]);
        assert_eq!(find(&rows, "StrictHostKeyChecking"), shown);
        assert_eq!(find(&rows, "Jump host"), "none");
    }
    for (interval, count, shown) in [
        ("20", "3", "60 s (ServerAliveInterval 20 × 3)"),
        ("500", "10", "5,000 s (ServerAliveInterval 500 × 10)"),
        ("0", "3", "never (ServerAliveInterval 0)"),
        ("20", "0", "never (ServerAliveCountMax 0)"),
    ] {
        let rows = values(&[
            ("serveraliveinterval", interval),
            ("serveralivecountmax", count),
        ]);
        assert_eq!(find(&rows, "Drop a silent connection after"), shown);
    }
}

/// C11: a host of the ssh config gets its own options in ede under its name.
#[test]
fn a_host_of_the_ssh_config_becomes_a_target() {
    let fixture = Fixture::script("OpenSSH_9.6p1", "exit 0\n");
    fixture.user(HOSTS);
    let mut panel = Panel::new(Some(fixture.ssh()), "[[ssh.targets]]\nname = \"WEB1\"\n");
    panel.enter(Spot::Host(2));
    panel.press(KeyCode::Down);
    assert_eq!(panel.page()[2], " >Add ede options for this host<");
    panel.press(KeyCode::Enter);
    assert!(panel.title().contains("Targets › db-staging"));
    let host = Control::SettingsSsh(Spot::Field(Field::Host));
    assert_eq!(panel.app.focus, Some(host));
    panel.save();
    let expected = "[[ssh.targets]]\nname = \"WEB1\"\n\n[[ssh.targets]]\nname = \"db-staging\"\n";
    assert_eq!(panel.file(), expected);
    panel.press(KeyCode::Esc);
    let page = panel.page();
    assert!(
        page[3].contains("db-staging    · also in ssh config"),
        "{page:?}"
    );
    // ede can not have two names that differ only in case.
    panel.enter(Spot::Host(0));
    panel.click(Control::SettingsSsh(Spot::Adopt));
    assert_eq!(panel.message(), "WEB1 is already listed");
    assert_eq!(panel.draft().revision.ssh.targets.len(), 2);
}

/// C6: what `ssh` refuses is not saved, and is shown under its row.
#[test]
fn a_refused_option_is_shown_under_its_row_and_not_saved() {
    let Some(fixture) = Fixture::real() else {
        return;
    };
    let more = Slot {
        setting: 0,
        value: 0,
    };
    let cases = [
        (
            Spot::Option(more),
            "NoSuchKey",
            "nas › More options",
            "Bad configuration option: nosuchkey",
        ),
        (
            Spot::Field(Field::Option("Ciphers")),
            "",
            "Targets › nas ·",
            "Bad SSH2 cipher spec 'bad'",
        ),
        (
            Spot::Field(Field::Option("StrictHostKeyChecking")),
            "",
            "Targets › nas ·",
            "unsupported option \"bad\"",
        ),
    ];
    for (spot, key, title, message) in cases {
        let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
        panel.enter(Spot::Target(1));
        if key.is_empty() {
            panel.enter(spot);
        } else {
            panel.enter(Spot::More);
            panel.enter(Spot::AddOption);
            panel.text(key);
            panel.press(KeyCode::Tab);
        }
        panel.text("bad");
        panel.press(KeyCode::Enter);
        // From another section: the page with the row comes up by itself.
        let layout = panel.layout();
        panel.app.settings_section(Section::Editor, &layout);
        panel.save();
        assert_eq!(panel.file(), TWO_TARGETS);
        assert!(panel.title().contains(title), "{}", panel.title());
        assert!(panel.title().contains('*'), "{}", panel.title());
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(spot)));
        assert!(
            panel.is_red(&format!("ssh: {message}")),
            "{:?}",
            panel.page()
        );
        assert!(panel.message().starts_with("nas · "), "{}", panel.message());

        // Another row does not lose it, a change does.
        panel.press(KeyCode::Up);
        assert!(panel.is_red(&format!("ssh: {message}")));
        if key.is_empty() {
            panel.enter(spot);
            panel.replace("");
            panel.press(KeyCode::Enter);
        } else {
            panel.enter(spot);
            panel.press(KeyCode::Esc);
            panel.press(KeyCode::Delete);
            panel.click(Control::SettingsButton(Button::RowDelete));
        }
        panel.until(|panel| panel.app.settings.refusal.is_none());
        assert_eq!(panel.message(), "");
        assert!(!panel.page().join("\n").contains("ssh: "));
        panel.save();
        assert_eq!(panel.message(), "");
        assert!(!panel.title().contains('*'), "{}", panel.title());
    }

    // A Global option.
    let mut panel = Panel::new(Some(fixture.ssh()), "");
    panel.group(SshPage::Options);
    panel.enter(Spot::AddOption);
    panel.text("NoSuchKey");
    panel.press(KeyCode::Tab);
    panel.text("bad");
    panel.press(KeyCode::Enter);
    panel.group(SshPage::Connection);
    panel.save();
    assert!(panel.title().contains("SSH › Global Options"));
    assert!(panel.is_red("ssh: Bad configuration option: nosuchkey"));
    assert!(
        panel
            .message()
            .starts_with("Global Options · NoSuchKey: ssh: ")
    );
    assert_eq!(panel.file(), "");
}

/// C7: without an `ssh` that ede can use, every page says so, and Save works
/// without a check.
#[test]
fn settings_are_saved_without_an_ssh_to_check_them() {
    let missing = "ssh was not found on this computer. Install OpenSSH to connect to servers.";
    let old = |found: &str| format!("OpenSSH 8.5 or newer is needed. Found: {found}");
    for (fixture, advice, problem) in [
        (
            Fixture::with("/none/ssh"),
            missing.to_owned(),
            "ssh was not found".to_owned(),
        ),
        (
            Fixture::script("OpenSSH_7.9p1", "exit 1\n"),
            old("OpenSSH_7.9p1"),
            old("OpenSSH_7.9p1"),
        ),
        (
            Fixture::script("OpenSSH_8.4p1", "exit 1\n"),
            old("OpenSSH_8.4p1"),
            old("OpenSSH_8.4p1"),
        ),
    ] {
        let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
        for page in SshPage::ALL {
            panel.group(page);
            assert_eq!(panel.page()[0], format!(" {advice}"));
        }
        panel.group(SshPage::Targets);
        panel.enter(Spot::Target(0));
        assert_eq!(panel.page()[0], format!(" {advice}"));
        panel.enter(Spot::Effect);
        panel.until(|panel| panel.draft().ssh.effect.is_some());
        assert!(panel.page().last().unwrap().contains(&problem));
        panel.press(KeyCode::Esc);
        panel.enter(Spot::Field(Field::Option("Ciphers")));
        panel.text("bad");
        panel.press(KeyCode::Enter);
        panel.save();
        assert_eq!(
            panel.message(),
            format!("SSH options were not checked: {problem}")
        );
        assert!(panel.file().contains("Ciphers = \"bad\""));

        // With Save and Exit the note is where the window has its messages.
        panel.enter(Spot::Field(Field::Option("Ciphers")));
        panel.replace("worse");
        panel.press(KeyCode::Enter);
        panel.command(Command::Cancel);
        panel.command(Command::Cancel);
        let layout = panel.layout();
        panel.app.settings_button(Button::Exit, &layout);
        let layout = panel.layout();
        panel.app.settings_button(Button::SaveAndExit, &layout);
        panel.until(|panel| panel.app.settings_ui.is_none());
        let status = panel.app.status.text();
        assert_eq!(status, format!("SSH options were not checked: {problem}"));
        assert!(panel.file().contains("Ciphers = \"worse\""));
    }
}

/// C8: nothing that Settings does changes the user's ssh config.
#[test]
fn the_ssh_config_stays_as_it_is() {
    let Some(fixture) = Fixture::real() else {
        return;
    };
    let ssh = fixture.home.join(".ssh");
    fixture.user("Include more\nHost web1\n  Port 2022\n");
    fs::write(ssh.join("more"), "Host nas\n  User other\n").unwrap();
    let state = || {
        use std::os::unix::fs::MetadataExt;
        let mut files: Vec<_> = fs::read_dir(&ssh)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        files.sort();
        let state = files.into_iter().map(|path| {
            let data = fs::metadata(&path).unwrap();
            let time = (
                data.mtime(),
                data.mtime_nsec(),
                data.ctime(),
                data.ctime_nsec(),
            );
            (
                fs::read(&path).unwrap(),
                data.mode(),
                data.ino(),
                time,
                path,
            )
        });
        state.collect::<Vec<_>>()
    };
    for name in ["config", "more"] {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(ssh.join(name), fs::Permissions::from_mode(0o400)).unwrap();
    }
    let before = state();
    let mut panel = Panel::new(Some(fixture.ssh()), TWO_TARGETS);
    panel.enter(Spot::AddTarget);
    panel.text("new");
    panel.press(KeyCode::Enter);
    panel.save();
    panel.enter(Spot::Field(Field::Host));
    panel.text("new.lan");
    panel.press(KeyCode::Enter);
    panel.save();
    panel.enter(Spot::Effect);
    panel.until(|panel| panel.draft().ssh.effect.is_some());
    panel.keys(&[KeyCode::Esc, KeyCode::Esc]);
    panel.press(KeyCode::Delete);
    panel.click(Control::SettingsButton(Button::RowDelete));
    panel.save();
    let host = panel
        .draft()
        .ssh
        .hosts
        .iter()
        .position(|host| host.name == "web1");
    panel.enter(Spot::Host(host.unwrap()));
    panel.enter(Spot::Effect);
    panel.until(|panel| panel.draft().ssh.effect.is_some());
    assert_eq!(panel.page()[2], " Port                      2022");
    panel.press(KeyCode::Esc);
    panel.enter(Spot::Adopt);
    panel.save();
    assert!(panel.file().contains("name = \"web1\""), "{}", panel.file());
    assert_eq!(state(), before);
}

/// Save takes what is typed in an open field, and leaves the field open when it
/// can not.
#[test]
fn save_takes_the_open_field_in() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    panel.enter(Spot::Target(0));
    panel.enter(Spot::Field(Field::Port));
    panel.text("0");
    panel.save();
    assert_eq!(panel.app.focus, Some(Control::SettingsField));
    assert!(panel.is_red("Enter a whole number from 1 to 65,535"));
    assert_eq!(panel.file(), TWO_TARGETS);
    panel.replace("22");
    panel.save();
    assert!(panel.file().contains("port = 22\n"), "{}", panel.file());
    // The name of an option without its value.
    panel.group(SshPage::Options);
    panel.enter(Spot::AddOption);
    panel.text("Compression");
    panel.save();
    assert_eq!(panel.app.focus, Some(Control::SettingsField));
    assert!(panel.draft().dirty());
}

/// Discard and a reload keep the page that is open, also when the list of
/// targets is another one then.
#[test]
fn a_page_stays_open_while_its_target_exists() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    panel.enter(Spot::Target(1));
    panel.enter(Spot::More);
    let nas_only =
        "[[ssh.targets]]\nname = \"nas\"\n\n[ssh.targets.options]\nCompression = \"yes\"\n";
    fs::write(panel.config.path().join("config.toml"), nas_only).unwrap();
    panel.command(Command::ReloadSettings);
    panel.until(|panel| panel.draft().revision.ssh.targets.len() == 1);
    assert!(panel.title().contains("nas › More options"));
    assert_eq!(panel.page()[1], "[ - ] Compression               yes");
    // So does the cursor, on its option and on its target.
    panel.press(KeyCode::Down);
    let more = nas_only.to_owned() + "AddKeysToAgent = \"yes\"\n";
    let more = format!("[[ssh.targets]]\nname = \"first\"\n\n{more}");
    fs::write(panel.config.path().join("config.toml"), more).unwrap();
    panel.command(Command::ReloadSettings);
    panel.until(|panel| panel.draft().revision.ssh.targets.len() == 2);
    let Spot::Option(slot) = panel.draft().ssh.cursor else {
        panic!("no option");
    };
    let (_, options) = panel.draft().ssh_options();
    assert_eq!(options.unwrap().at(slot), Some(("Compression", "yes")));
    let focus = Control::SettingsSsh(Spot::Option(slot));
    assert_eq!(panel.app.focus, Some(focus));
    panel.keys(&[KeyCode::Esc, KeyCode::Esc]);
    fs::write(panel.config.path().join("config.toml"), nas_only).unwrap();
    panel.command(Command::ReloadSettings);
    panel.until(|panel| panel.draft().revision.ssh.targets.len() == 1);
    let nas = Control::SettingsSsh(Spot::Target(0));
    assert_eq!(panel.app.focus, Some(nas));
    panel.press(KeyCode::Enter);
    fs::write(panel.config.path().join("config.toml"), "").unwrap();
    panel.command(Command::ReloadSettings);
    panel.until(|panel| panel.draft().revision.ssh.targets.is_empty());
    assert!(panel.title().starts_with("Settings · SSH › Targets · "));
    assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::AddTarget)));

    // A target that was never saved goes with Discard, and its page with it.
    panel.enter(Spot::AddTarget);
    panel.text("new");
    panel.press(KeyCode::Enter);
    let layout = panel.layout();
    panel.app.settings_button(Button::Discard, &layout);
    let layout = panel.layout();
    panel.app.settings_button(Button::Discard, &layout);
    assert!(panel.title().starts_with("Settings · SSH › Targets · "));
    assert!(!panel.draft().dirty());
}

/// New hosts of the ssh config do not put the cursor or the open page on
/// another host.
#[test]
fn hosts_that_come_in_keep_the_cursor_on_its_host() {
    let host = |name: &str| Host {
        name: name.into(),
        host: None,
        port: None,
        user: None,
    };
    let mut pane = Pane::new();
    pane.take_hosts(vec![host("a"), host("b")]);
    pane.cursor = Spot::Host(1);
    pane.take_hosts(vec![host("new"), host("a"), host("b")]);
    assert_eq!(pane.cursor, Spot::Host(2));
    pane.open(View::Effect(Of::Host(2)), Spot::Value(3));
    pane.take_hosts(vec![host("b"), host("a")]);
    assert_eq!(pane.view, View::Effect(Of::Host(0)));
    assert_eq!(pane.cursor, Spot::Value(3));
    pane.take_hosts(vec![host("a")]);
    assert_eq!((pane.view, pane.cursor), (View::Targets, Spot::AddTarget));
}

/// A click that is being made while other hosts come in opens none of them,
/// also when there are as many as before. One on a button is not lost.
#[test]
fn hosts_that_come_in_do_not_take_a_click() {
    let Some(fixture) = Fixture::real() else {
        return;
    };
    fixture.user("Host a\nHost b\n");
    let mut panel = Panel::new(Some(fixture.ssh()), "");
    let host = Control::SettingsSsh(Spot::Host(0));
    for (text, control, opens) in [
        ("Host b\nHost a\n", host, false),
        ("Host b\nHost a\n", host, true),
    ] {
        fixture.user(text);
        let area = panel.layout().target_area(control).unwrap();
        let place = (area.x + 1, area.y);
        panel.mouse(MouseEventKind::Down(MouseButton::Left), place);
        panel.app.settings_ui.as_deref_mut().unwrap().ssh.stale = true;
        panel.until(|panel| {
            let pane = &panel.draft().ssh;
            !pane.stale && pane.asked.computer.is_none()
        });
        panel.mouse(MouseEventKind::Up(MouseButton::Left), place);
        assert_eq!(panel.draft().ssh.view == View::Host(0), opens);
    }
}

/// The rows are placed anew when a text above them can take another number of
/// lines, and not for one that has a line in any window.
#[test]
fn a_text_moves_the_rows_when_it_can_take_more_lines() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    let mut places = |problem: &str| {
        let draft = panel.app.settings_ui.as_deref_mut().unwrap();
        draft.ssh.problem = Some(problem.into());
        draft.ssh_places()
    };
    assert_eq!(places("Short"), places("Another"));
    let long = "A text that does not fit in one line of a small window";
    assert_ne!(places("Short"), places(long));
    assert_ne!(places(long), places(&long.repeat(2)));
}

/// C11: Tab goes from the row with the cursor to the footer and the sidebar,
/// and a page above is one Escape away.
#[test]
fn tab_visits_the_row_the_buttons_and_the_sidebar() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    panel.press(KeyCode::Down);
    let button = Control::SettingsButton;
    let expected = [
        button(Button::Save),
        button(Button::Discard),
        button(Button::Exit),
        button(Button::Reload),
        button(Button::Restore),
        Control::SettingsSection(Section::Ssh),
        Control::SettingsGroup(Group::Ssh(SshPage::Targets)),
        Control::SettingsSshRemove(Spot::Target(0)),
        Control::SettingsSsh(Spot::Target(0)),
    ];
    for control in expected {
        panel.press(KeyCode::Tab);
        assert_eq!(panel.app.focus, Some(control));
    }
    // From the text to its `[ - ]`, and on to the sidebar; from there back.
    panel.keys(&[KeyCode::Left, KeyCode::Left]);
    let group = Control::SettingsGroup(Group::Ssh(SshPage::Targets));
    assert_eq!(panel.app.focus, Some(group));
    panel.press(KeyCode::Right);
    let remove = Control::SettingsSshRemove(Spot::Target(0));
    assert_eq!(panel.app.focus, Some(remove));
    panel.keys(&[KeyCode::Right, KeyCode::Enter]);
    panel.press(KeyCode::Left);
    let row = Control::SettingsSsh(Spot::Target(0));
    assert_eq!(panel.app.focus, Some(row), "one level up");
    // A click on the page or the section in the sidebar goes to its top.
    for control in [group, Control::SettingsSection(Section::Ssh)] {
        panel.enter(Spot::Target(0));
        panel.enter(Spot::More);
        panel.click(control);
        assert!(panel.title().starts_with("Settings · SSH › Targets · "));
        panel.app.focus = Some(panel.draft().focus());
    }
}

/// Every row can be used with the mouse. The second click of a double-click is
/// not one for the page that the first one opened.
#[test]
fn the_mouse_opens_edits_and_leaves() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    let row = Control::SettingsSsh(Spot::Target(1));
    let place = panel.layout().target_area(row).unwrap();
    panel.click_at(place.x + 2, place.y);
    assert!(panel.title().contains("Targets › nas"));
    panel.click_at(place.x + 2, place.y);
    assert_eq!(panel.draft().page, Page::List, "no field was opened");
    panel.app.last_press = None;
    panel.click(Control::SettingsSsh(Spot::Field(Field::User)));
    assert_eq!(panel.draft().field, "admin");
    // Another row waits until this one is done.
    panel.app.last_press = None;
    panel.click(Control::SettingsSsh(Spot::Field(Field::Host)));
    assert_eq!(panel.app.focus, Some(Control::SettingsField));
    assert_eq!(panel.draft().field, "admin");
    panel.text("x");
    panel.click(Control::SettingsButton(Button::RowSave));
    assert_eq!(
        panel.draft().revision.ssh.targets[1].user.as_deref(),
        Some("adminx")
    );
    panel.app.last_press = None;
    panel.click(Control::SettingsButton(Button::Back));
    panel.app.last_press = None;
    panel.click(Control::SettingsSshRemove(Spot::Target(1)));
    panel.app.last_press = None;
    panel.click(Control::SettingsButton(Button::RowCancel));
    assert_eq!(panel.draft().revision.ssh.targets.len(), 2);
}

/// C11: a pane of the usual width has the buttons of a field below it, and an
/// error below those.
#[test]
fn a_field_without_room_for_its_buttons_has_them_below() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    panel.area = USUAL_AREA;
    panel.enter(Spot::Target(0));
    panel.enter(Spot::Field(Field::Host));
    panel.replace("no host");
    panel.press(KeyCode::Enter);
    let page = panel.page();
    assert!(
        page[2].starts_with(">Host") && page[2].ends_with("no host"),
        "{page:#?}"
    );
    assert!(
        page[3].trim_start().starts_with("[Save] [Cancel]"),
        "{page:#?}"
    );
    assert!(page[4].starts_with(" A host "), "{page:#?}");
    // At the smallest size the field and its buttons are still there.
    for area in [SMALL_AREA, Rect::new(0, 0, 64, 10), Rect::new(0, 0, 100, 9)] {
        panel.area = area;
        let layout = panel.layout();
        for control in [
            Control::SettingsField,
            Control::SettingsButton(Button::RowSave),
            Control::SettingsButton(Button::RowCancel),
        ] {
            let area = layout.target_area(control);
            assert!(area.is_some_and(|area| area.width > 5), "{control:?}");
        }
        panel.screen();
    }
    panel.press(KeyCode::Esc);
    panel.press(KeyCode::Esc);
    panel.group(SshPage::Options);
    panel.enter(Spot::AddOption);
    for control in [Control::SettingsField, Control::SettingsSshCell] {
        let area = panel.layout().target_area(control).unwrap();
        assert!(area.width > 10, "{control:?}: {area:?}");
    }
}

/// Without a settings file that ede may write, the pages can be looked at only.
#[test]
fn a_read_only_session_shows_the_pages() {
    let mut panel = Panel::new(None, TWO_TARGETS);
    panel.app.close_settings();
    panel.app.config_location = Location::discover(true);
    panel.show();
    let page = panel.page();
    assert!(!page.join("\n").contains("[ + ]"), "{page:?}");
    assert!(page[1].starts_with("      buildbox"), "{page:?}");
    panel.press(KeyCode::Enter);
    assert!(panel.title().contains("Targets › buildbox"));
    panel.keys(&[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(panel.draft().page, Page::List);
    panel.keys(&[KeyCode::Delete, KeyCode::Esc, KeyCode::Delete]);
    assert_eq!(panel.draft().page, Page::List);
    for area in [WIDE_AREA, USUAL_AREA, SMALL_AREA] {
        panel.area = area;
        for page in SshPage::ALL {
            panel.group(page);
            panel.screen();
        }
        panel.group(SshPage::Targets);
        panel.enter(Spot::Target(0));
        panel.enter(Spot::More);
        assert!(panel.page().join("\n").contains("No options"));
        let back = Control::SettingsButton(Button::Back);
        assert_eq!(panel.app.focus, Some(back));
        panel.press(KeyCode::Enter);
        assert!(panel.title().contains("buildbox"), "{}", panel.title());
    }
}

/// Lines break between words, and in a word that is longer than a line.
#[test]
fn texts_are_wrapped_to_the_width() {
    assert_eq!(wrap("one two three", 7), ["one two", "three"]);
    assert_eq!(wrap("a abcdefgh b", 4), ["a", "abcd", "efgh", "b"]);
    assert_eq!(wrap("日本語", 4), ["日本", "語"]);
    assert_eq!(wrap("", 4), [""]);
}
