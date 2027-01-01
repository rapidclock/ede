//! Stable command contexts and exact, normalized single-chord bindings.

use crate::command::{BINDINGS, Command, Movement};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::{collections::HashMap, fmt, str::FromStr};

/// The top input surface determines which rows are active.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Context {
    Global,
    Editor,
    Controls,
    Search,
    Picker,
    Dialog,
    Settings,
    /// A folder session's side panel has focus.
    Folder,
}

impl Context {
    pub const ALL: [Self; 8] = [
        Self::Global,
        Self::Editor,
        Self::Controls,
        Self::Search,
        Self::Folder,
        Self::Picker,
        Self::Dialog,
        Self::Settings,
    ];

    /// Stable keybindings table name.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Editor => "editor",
            Self::Controls => "controls",
            Self::Search => "search",
            Self::Picker => "picker",
            Self::Dialog => "dialog",
            Self::Settings => "settings",
            Self::Folder => "folder",
        }
    }

    /// Modals never dispatch to the covered workspace.
    pub const fn has_global(self) -> bool {
        matches!(
            self,
            Self::Editor | Self::Controls | Self::Search | Self::Folder
        )
    }
}

/// Exact modifiers and an ASCII letter/digit or named key.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Chord(KeyCode, KeyModifiers);

use KeyCode as K;
use KeyModifiers as M;

const MODIFIERS: [(M, &str); 4] = [
    (M::CONTROL, "Ctrl"),
    (M::ALT, "Alt"),
    (M::SHIFT, "Shift"),
    (M::SUPER, "Cmd"),
];

const NAMED: [(K, &str); 14] = [
    (K::Esc, "Escape"),
    (K::Enter, "Enter"),
    (K::Tab, "Tab"),
    (K::Backspace, "Backspace"),
    (K::Delete, "Delete"),
    (K::Left, "Left"),
    (K::Right, "Right"),
    (K::Up, "Up"),
    (K::Down, "Down"),
    (K::Home, "Home"),
    (K::End, "End"),
    (K::PageUp, "PageUp"),
    (K::PageDown, "PageDown"),
    (K::Char(' '), "Space"),
];

impl Chord {
    /// Normalize a delivered press, repeat or release without dropping any modifier bits.
    pub fn delivered(event: KeyEvent) -> Option<Self> {
        let mut modifiers = event.modifiers;
        let code = match event.code {
            K::BackTab => {
                modifiers |= M::SHIFT;
                K::Tab
            }
            K::Char(ch) => K::Char(ch.to_ascii_lowercase()),
            other => other,
        };
        Self::checked(code, modifiers)
    }

    fn checked(code: K, modifiers: M) -> Option<Self> {
        if !(modifiers - (M::CONTROL | M::ALT | M::SHIFT | M::SUPER)).is_empty() {
            return None;
        }
        match code {
            K::Char(ch)
                if (ch.is_ascii_alphanumeric() || ch == ' ')
                    && !(modifiers - M::SHIFT).is_empty() => {}
            K::F(1..=12) => {}
            other if !matches!(other, K::Char(_)) && NAMED.iter().any(|(key, _)| *key == other) => {
            }
            _ => return None,
        }
        Some(Self(code, modifiers))
    }

    /// Chords the legacy protocol can distinguish for keyboard recovery.
    pub(crate) fn portable(self) -> bool {
        match self {
            Self(K::Char(ch), M::CONTROL) => {
                ch.is_ascii_lowercase() && !matches!(ch, 'h' | 'i' | 'j' | 'm')
            }
            Self(K::Tab, M::SHIFT) => true,
            Self(code, M::NONE) => !matches!(code, K::Char(_)),
            _ => false,
        }
    }
}

impl FromStr for Chord {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut words = text.rsplit('+');
        let key = words.next().unwrap_or("").to_ascii_lowercase();
        let mut modifiers = M::NONE;
        for word in words {
            let flag = MODIFIERS
                .iter()
                .find_map(|&(flag, name)| name.eq_ignore_ascii_case(word).then_some(flag))
                .or_else(|| word.eq_ignore_ascii_case("super").then_some(M::SUPER))
                .ok_or("unknown modifier")?;
            if modifiers.contains(flag) {
                return Err("repeated modifier");
            }
            modifiers |= flag;
        }
        let code = match key.as_bytes() {
            [letter] if letter.is_ascii_alphanumeric() => K::Char(char::from(*letter)),
            _ => NAMED
                .iter()
                .find_map(|&(code, name)| name.eq_ignore_ascii_case(&key).then_some(code))
                .or_else(|| {
                    let number = key.strip_prefix('f')?.parse::<u8>().ok()?;
                    (key == format!("f{number}") && (1..=12).contains(&number))
                        .then_some(K::F(number))
                })
                .ok_or("unknown key")?,
        };
        Self::checked(code, modifiers)
            .ok_or("plain and Shift-only text keys are reserved for typing")
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (flag, name) in MODIFIERS {
            if self.1.contains(flag) {
                write!(f, "{name}+")?;
            }
        }
        if let Some((_, name)) = NAMED.iter().find(|(code, _)| *code == self.0) {
            return f.write_str(name);
        }
        match self.0 {
            K::Char(ch) => write!(f, "{}", ch.to_ascii_uppercase()),
            K::F(number) => write!(f, "F{number}"),
            _ => unreachable!("validated chord"),
        }
    }
}

/// One catalog entry with a default or explicit override, including an empty list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Row {
    pub context: Context,
    pub command: Command,
    pub defaults: Vec<Chord>,
    pub override_keys: Option<Vec<Chord>>,
}

impl Row {
    /// The complete effective list in presentation order.
    pub fn keys(&self) -> &[Chord] {
        self.override_keys.as_deref().unwrap_or(&self.defaults)
    }

    /// Fully qualified keybindings identifier for diagnostics.
    pub fn identifier(&self) -> String {
        format!("{}.{}", self.context.id(), self.command.id())
    }
}

/// A draft preserves explicit overrides even when they match defaults.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Keymap {
    pub rows: Vec<Row>,
    dispatch: HashMap<(Context, Chord), Command>,
    /// The `folder` context's bundled defaults by command. The rows'
    /// own `defaults` are what is left of them for the current overrides
    /// (see [`Keymap::apply_folder_defaults`]).
    folder_defaults: Vec<(Command, Vec<Chord>)>,
}

use Command as C;
use Context as X;

/// The occurrence commands and their bundled chords in the `editor`
/// context: Select next, Skip and Select all occurrences.
const OCCURRENCE_DEFAULTS: [(Command, Chord); 3] = [
    (
        Command::SelectNextOccurrence,
        Chord(K::Char('d'), M::CONTROL),
    ),
    (Command::SkipOccurrence, Chord(K::Char('e'), M::CONTROL)),
    (
        Command::SelectAllOccurrences,
        Chord(K::Char('l'), M::CONTROL),
    ),
];

/// **Tab Context Menu** in the `dialog` context, for the Tabs pane.
const TAB_MENU_DEFAULT: Chord = Chord(K::F(10), M::SHIFT);

/// Default keys of Save All, which came in 0.5.0.
const SAVE_ALL_DEFAULTS: [Chord; 2] = [
    Chord(K::F(4), M::SHIFT),
    Chord(K::Char('s'), M::SUPER.union(M::ALT)),
];

impl Default for Keymap {
    fn default() -> Self {
        let mut map = Self {
            rows: Vec::new(),
            dispatch: HashMap::new(),
            folder_defaults: Vec::new(),
        };
        // The legacy table remains the source of shipped workspace aliases.
        for binding in BINDINGS {
            let command = binding.command;
            let context = match command {
                C::Copy
                | C::Cut
                | C::Paste
                | C::Undo
                | C::Redo
                | C::SelectAll
                | C::Newline
                | C::Tab
                | C::Backspace
                | C::Delete => X::Editor,
                C::FocusNext | C::FocusPrevious | C::PreviousControl | C::Cancel => continue,
                _ => X::Global,
            };
            map.add(
                context,
                command,
                Chord::delivered(KeyEvent::new(binding.code, binding.modifiers)),
            );
        }
        for command in [
            C::FindNext,
            C::FindPrevious,
            C::ReplaceNext,
            C::ReplaceAll,
            C::CancelSearch,
            C::OpenUrl,
            C::SaveCopy,
            C::FollowFile,
            C::FollowRemoteFile,
            C::ToggleFollow,
            C::TogglePoll,
            C::RefreshRemote,
            C::RetryFinish,
            C::ExportRetained,
            C::Sessions,
            C::DisconnectServer,
            C::ReconnectServer,
            C::Tabs,
            C::TabDetails,
            C::TogglePinTab,
            C::AddTabToGroup,
            C::RemoveTabFromGroup,
            C::CollapseTabGroup,
            C::CloseTabsToLeft,
            C::CloseTabsToRight,
            C::TabContextMenu,
            C::About,
            C::Language,
            C::SyntaxTheme,
            C::ReloadHighlighting,
            C::RetryHighlighting,
            C::Recovery,
            C::RetryRefresh,
            C::Suspend,
            C::MouseCapture,
            C::ToggleLineNumbers,
            C::Settings,
            C::ReloadSettings,
            C::FolderOptions,
        ] {
            map.add(X::Global, command, None);
        }
        map.add(
            X::Global,
            C::ToggleFolderPanel,
            Some(Chord(K::Char('b'), M::CONTROL)),
        );
        map.add(
            X::Global,
            C::FocusFolderPanel,
            Some(Chord(K::Char('t'), M::CONTROL)),
        );
        for (command, chord) in OCCURRENCE_DEFAULTS {
            map.add(X::Editor, command, Some(chord));
        }
        map.add(
            X::Folder,
            C::WidenFolderPanel,
            Some(Chord(K::Right, M::ALT)),
        );
        map.add(
            X::Folder,
            C::NarrowFolderPanel,
            Some(Chord(K::Left, M::ALT)),
        );
        map.add(
            X::Folder,
            C::FolderContextMenu,
            Some(Chord(K::F(10), M::SHIFT)),
        );
        map.add(
            X::Folder,
            C::RenameFolderEntry,
            Some(Chord(K::Char('r'), M::CONTROL)),
        );
        map.add(
            X::Folder,
            C::DeleteFolderEntry,
            Some(Chord(K::Delete, M::NONE)),
        );
        map.add(X::Global, C::NewFolderFile, None);
        map.add(X::Global, C::NewFolderDirectory, None);
        map.add(X::Global, C::RefreshFolderPanel, None);
        for context in X::ALL.into_iter().filter(|context| *context != X::Global) {
            map.add(context, C::Cancel, Some(Chord(K::Esc, M::NONE)));
            if context == X::Editor {
                map.add(context, C::FocusSearch, Some(Chord(K::F(6), M::NONE)));
                map.add(context, C::FocusNext, None);
            } else {
                map.add(context, C::Activate, Some(Chord(K::Enter, M::NONE)));
                map.add(context, C::FocusNext, Some(Chord(K::Tab, M::NONE)));
                if context != X::Search {
                    map.add(context, C::FocusNext, Some(Chord(K::F(6), M::NONE)));
                }
            }
            map.add(context, C::FocusPrevious, Some(Chord(K::Tab, M::SHIFT)));
            if context != X::Search {
                map.add(context, C::FocusPrevious, Some(Chord(K::F(6), M::SHIFT)));
            }
        }
        for modifier in [M::NONE, M::SHIFT] {
            map.add(X::Search, C::FocusEditor, Some(Chord(K::F(6), modifier)));
        }
        for (movement, code, modifiers) in [
            (Movement::Left, K::Left, M::NONE),
            (Movement::Right, K::Right, M::NONE),
            (Movement::Up, K::Up, M::NONE),
            (Movement::Down, K::Down, M::NONE),
            (Movement::Home, K::Home, M::NONE),
            (Movement::End, K::End, M::NONE),
            (Movement::PageUp, K::PageUp, M::NONE),
            (Movement::PageDown, K::PageDown, M::NONE),
            (Movement::Start, K::Home, M::CONTROL),
            (Movement::Finish, K::End, M::CONTROL),
        ] {
            map.add(
                X::Editor,
                C::Move(movement, false),
                Some(Chord(code, modifiers)),
            );
            map.add(
                X::Editor,
                C::Move(movement, true),
                Some(Chord(code, modifiers | M::SHIFT)),
            );
            for context in [X::Search, X::Dialog, X::Picker, X::Settings, X::Folder] {
                map.add(
                    context,
                    C::Move(movement, false),
                    Some(Chord(code, modifiers)),
                );
                map.add(
                    context,
                    C::Move(movement, false),
                    Some(Chord(code, modifiers | M::SHIFT)),
                );
            }
        }
        for context in [X::Search, X::Picker, X::Dialog, X::Settings] {
            map.add(
                context,
                C::FieldBackspace,
                Some(Chord(K::Backspace, M::NONE)),
            );
        }
        for command in [
            C::ToggleMatchCase,
            C::ToggleWholeWord,
            C::ToggleSearchScope,
            C::CloseSearch,
            C::SearchDetails,
            C::InsertQueryTab,
            C::InsertQueryLf,
            C::InsertQueryCrlf,
        ] {
            map.add(X::Search, command, None);
        }
        for command in [
            C::PickerParent,
            C::PickerPrevious,
            C::PickerNext,
            C::SelectRow,
        ] {
            map.add(X::Picker, command, None);
        }
        map.add(X::Picker, C::Delete, None);
        map.add(X::Picker, C::SelectAll, None);
        map.add(X::Dialog, C::SaveAs, Some(Chord(K::F(4), M::NONE)));
        map.add(
            X::Dialog,
            C::SaveAs,
            Some(Chord(K::Char('s'), M::SHIFT | M::SUPER)),
        );
        for command in [
            C::DialogSave,
            C::DialogDiscard,
            C::DialogRetry,
            C::SelectRow,
            C::CloseSelectedTab,
            C::RetryRefresh,
            C::ConfirmReplaceAll,
            C::RecoveryPrevious,
            C::RecoveryNext,
            C::RecoveryOpen,
            C::RecoveryDiscard,
            C::RecoveryRetry,
        ] {
            map.add(X::Dialog, command, None);
        }
        map.add(X::Dialog, C::TabContextMenu, Some(TAB_MENU_DEFAULT));
        for command in [
            C::ReloadSettings,
            C::SaveSettings,
            C::CancelSave,
            C::RestoreDefaults,
            C::UseDefaults,
            C::AddShortcut,
            C::ReplaceShortcut,
            C::RemoveShortcut,
            C::EditSetting,
            C::CaptureShortcut,
            C::AcceptSetting,
            C::DiscardCapture,
            C::KeepEditing,
            C::DiscardDraft,
            C::SettingsOptions,
            C::SettingsInfo,
            C::SelectRow,
        ] {
            map.add(X::Settings, command, None);
        }
        map.rows
            .sort_by_key(|row| (row.context.id(), row.command.id()));
        map.folder_defaults = map
            .rows
            .iter()
            .filter(|row| row.context == X::Folder)
            .map(|row| (row.command, row.defaults.clone()))
            .collect();
        map.revalidate().expect("bundled bindings must be usable");
        map
    }
}

impl Keymap {
    fn add(&mut self, context: X, command: C, chord: Option<Chord>) {
        if let Some(row) = self
            .rows
            .iter_mut()
            .find(|row| row.context == context && row.command == command)
        {
            row.defaults.extend(chord);
        } else {
            self.rows.push(Row {
                context,
                command,
                defaults: chord.into_iter().collect(),
                override_keys: None,
            });
        }
    }

    /// Replace an entire override and defer cross-row validation until the candidate is complete.
    pub fn set_override(&mut self, context: X, id: &str, keys: Vec<Chord>) -> Result<(), String> {
        let row = self
            .rows
            .iter_mut()
            .find(|row| row.context == context && row.command.id() == id)
            .ok_or_else(|| format!("{}.{}: unknown command", context.id(), id))?;
        row.override_keys = Some(keys);
        Ok(())
    }

    /// Rebuild the dispatch index only after validating collisions and recovery routes.
    pub fn revalidate(&mut self) -> Result<(), String> {
        let f5 = Chord(K::F(5), M::NONE);
        let competing_f5 = self.rows.iter().any(|row| {
            (row.context.has_global() || row.context == X::Global && row.command != C::Settings)
                && row
                    .override_keys
                    .as_ref()
                    .is_some_and(|keys| keys.contains(&f5))
        });
        let settings = self
            .rows
            .iter_mut()
            .find(|row| row.context == X::Global && row.command == C::Settings)
            .expect("global Settings command");
        settings.defaults.clear();
        if !competing_f5 {
            settings.defaults.push(f5);
        }
        self.apply_picker_field_defaults();
        self.apply_folder_defaults();
        self.apply_occurrence_defaults();
        self.apply_tab_menu_default();
        self.apply_save_all_defaults();
        let mut dispatch = HashMap::new();
        for row in &self.rows {
            if row.keys().len() > 8 {
                return Err(format!("{}: at most eight shortcuts", row.identifier()));
            }
            for &chord in row.keys() {
                if let Some(previous) = dispatch.insert((row.context, chord), row.command) {
                    return Err(format!(
                        "{}: {chord} conflicts with {}",
                        row.identifier(),
                        previous.id()
                    ));
                }
            }
        }
        for row in self.rows.iter().filter(|row| row.context.has_global()) {
            for &chord in row.keys() {
                if let Some(global) = dispatch.get(&(X::Global, chord)) {
                    return Err(format!(
                        "{}: {chord} conflicts with global.{}",
                        row.identifier(),
                        global.id()
                    ));
                }
            }
        }
        let portable = |context, commands: &[C]| {
            dispatch.iter().any(|(&(owner, chord), command)| {
                owner == context && chord.portable() && commands.contains(command)
            })
        };
        for (context, step, commands) in [
            (X::Global, "Actions", &[C::Menu][..]),
            (X::Global, "Quit", &[C::Quit][..]),
            (
                X::Editor,
                "focus controls",
                &[C::FocusSearch, C::FocusNext, C::FocusPrevious][..],
            ),
            (X::Search, "focus editor", &[C::FocusEditor][..]),
        ] {
            if !portable(context, commands) {
                return Err(format!(
                    "{}: {step} requires a portable shortcut",
                    context.id()
                ));
            }
        }
        for context in X::ALL.into_iter().filter(|context| *context != X::Global) {
            for (step, commands) in [
                ("Cancel", &[C::Cancel][..]),
                ("focus", &[C::FocusNext, C::FocusPrevious][..]),
                ("Activate", &[C::Activate][..]),
            ] {
                if context == X::Editor && step != "Cancel" {
                    continue;
                }
                if !portable(context, commands) {
                    return Err(format!(
                        "{}: {step} requires a portable shortcut",
                        context.id()
                    ));
                }
            }
        }
        self.dispatch = dispatch;
        Ok(())
    }

    /// New defaults yield to shortcuts already assigned by a picker configuration.
    fn apply_picker_field_defaults(&mut self) {
        for (command, chords) in [
            (C::Delete, &[Chord(K::Delete, M::NONE)][..]),
            (
                C::SelectAll,
                &[
                    Chord(K::Char('a'), M::CONTROL),
                    Chord(K::Char('a'), M::SUPER),
                ][..],
            ),
        ] {
            let available = chords
                .iter()
                .copied()
                .filter(|chord| {
                    !self.rows.iter().any(|row| {
                        row.context == X::Picker
                            && row.command != command
                            && row
                                .override_keys
                                .as_ref()
                                .is_some_and(|keys| keys.contains(chord))
                    })
                })
                .collect();
            self.rows
                .iter_mut()
                .find(|row| row.context == X::Picker && row.command == command)
                .expect("picker field command")
                .defaults = available;
        }
    }

    /// The occurrence commands' defaults (added in 0.3.2) yield to
    /// shortcuts a configuration already assigned, for the same reason as
    /// [`Self::apply_folder_defaults`]: a file written for an earlier
    /// version that uses `Ctrl+D`, `Ctrl+E` or `Ctrl+L` keeps loading, and
    /// the command whose chord it took is left without a key.
    ///
    /// An editor row conflicts with another `editor` row and with a
    /// `global` row, so a default yields to an override of either. That
    /// includes an explicit `global.focus_folder_panel = ["Ctrl+E"]`, which
    /// keeps the panel on its 0.3.0 chord. A row with an override of its
    /// own is never changed.
    fn apply_occurrence_defaults(&mut self) {
        for (command, chord) in OCCURRENCE_DEFAULTS {
            let taken = self.rows.iter().any(|row| {
                matches!(row.context, X::Global | X::Editor)
                    && !(row.context == X::Editor && row.command == command)
                    && row
                        .override_keys
                        .as_ref()
                        .is_some_and(|keys| keys.contains(&chord))
            });
            let row = self
                .rows
                .iter_mut()
                .find(|row| row.context == X::Editor && row.command == command)
                .expect("occurrence command row");
            row.defaults = if taken { Vec::new() } else { vec![chord] };
        }
    }

    /// The Tabs pane's menu key (added in 0.4.0) yields to a dialog shortcut
    /// that a configuration already assigned, for the same reason as
    /// [`Self::apply_folder_defaults`].
    fn apply_tab_menu_default(&mut self) {
        let menu = |row: &Row| row.context == X::Dialog && row.command == C::TabContextMenu;
        let taken = self.rows.iter().any(|row| {
            let keys = row.override_keys.as_ref();
            row.context == X::Dialog
                && !menu(row)
                && keys.is_some_and(|keys| keys.contains(&TAB_MENU_DEFAULT))
        });
        let row = self.rows.iter_mut().find(|row| menu(row));
        row.expect("tab menu row").defaults = if taken {
            Vec::new()
        } else {
            vec![TAB_MENU_DEFAULT]
        };
    }

    /// The keys of Save All yield to shortcuts that a configuration already
    /// assigned, for the same reason as [`Self::apply_folder_defaults`].
    fn apply_save_all_defaults(&mut self) {
        let save_all = |row: &Row| row.context == X::Global && row.command == C::SaveAll;
        let others = self
            .rows
            .iter()
            .filter(|row| (row.context == X::Global || row.context.has_global()) && !save_all(row));
        let taken: Vec<_> = others
            .filter_map(|row| row.override_keys.as_ref())
            .collect();
        let is_free = |chord: &Chord| !taken.iter().any(|keys| keys.contains(chord));
        let free = SAVE_ALL_DEFAULTS.into_iter().filter(is_free).collect();
        let row = self.rows.iter_mut().find(|row| save_all(row));
        row.expect("Save All row").defaults = free;
    }

    /// The folder panel's defaults (added in 0.3.0) yield to shortcuts a
    /// configuration already assigned, so a configuration written for an
    /// earlier version still loads and its bindings keep working instead
    /// of becoming conflicts with rows it could not know about.
    ///
    /// - The global `Ctrl+B` and `Ctrl+T` yield to an override of any
    ///   global or workspace row. (Focus Folder Panel was `Ctrl+E` until
    ///   0.3.2 gave that chord to Skip occurrence.)
    /// - Every default of the `folder` context yields to an override of a
    ///   `global` row, because the panel dispatches globals; the panel's
    ///   own commands (resize, context menu, Rename, Delete) also yield to
    ///   an override of another `folder` row.
    /// - If that leaves the panel without a portable Cancel, focus or
    ///   Activate, those rows take the `controls` context's keys, which the
    ///   same configuration keeps clear of its globals, and the panel's
    ///   other defaults yield to them as well.
    ///
    /// A row with an override of its own is never changed: a conflict there
    /// was written for this version and is reported.
    fn apply_folder_defaults(&mut self) {
        for (command, chord) in [
            (C::ToggleFolderPanel, Chord(K::Char('b'), M::CONTROL)),
            (C::FocusFolderPanel, Chord(K::Char('t'), M::CONTROL)),
        ] {
            let taken = self.rows.iter().any(|row| {
                (row.context == X::Global || row.context.has_global())
                    && !(row.context == X::Global && row.command == command)
                    && row
                        .override_keys
                        .as_ref()
                        .is_some_and(|keys| keys.contains(&chord))
            });
            let row = self
                .rows
                .iter_mut()
                .find(|row| row.context == X::Global && row.command == command)
                .expect("folder command row");
            row.defaults = if taken { Vec::new() } else { vec![chord] };
        }

        let overrides = |context: X, except: Option<C>| -> Vec<Chord> {
            self.rows
                .iter()
                .filter(|row| row.context == context && Some(row.command) != except)
                .filter_map(|row| row.override_keys.as_ref())
                .flatten()
                .copied()
                .collect()
        };
        let overridden = |command: C| {
            self.rows.iter().any(|row| {
                row.context == X::Folder && row.command == command && row.override_keys.is_some()
            })
        };
        // Chords the panel's defaults may not use.
        let mut taken = overrides(X::Global, None);
        // Recovery rows that fall back to the keys of `controls`.
        let mut adopted: Vec<(C, Vec<Chord>)> = Vec::new();
        let mut routes = vec![
            &[C::Cancel][..],
            &[C::FocusNext, C::FocusPrevious][..],
            &[C::Activate][..],
        ];
        // Adopting keys takes them from the other rows, which can cost
        // another route its last portable key: repeat until none is lost.
        loop {
            let lost = routes.iter().position(|route| {
                !route.iter().any(|command| {
                    self.rows
                        .iter()
                        .find(|row| row.context == X::Folder && row.command == *command)
                        .is_some_and(|row| match &row.override_keys {
                            Some(keys) => keys.iter().any(|chord| chord.portable()),
                            None => self
                                .folder_defaults
                                .iter()
                                .filter(|(shipped, _)| shipped == command)
                                .flat_map(|(_, chords)| chords)
                                .any(|chord| chord.portable() && !taken.contains(chord)),
                        })
                })
            });
            let Some(lost) = lost else {
                break;
            };
            for command in routes.remove(lost) {
                if overridden(*command) {
                    continue;
                }
                let keys = self
                    .rows
                    .iter()
                    .find(|row| row.context == X::Controls && row.command == *command)
                    .map(|row| row.keys().to_vec())
                    .unwrap_or_default();
                taken.extend(&keys);
                adopted.push((*command, keys));
            }
        }
        let mut resolved = Vec::with_capacity(self.folder_defaults.len());
        for (command, shipped) in &self.folder_defaults {
            // The panel's own commands have always stepped aside for an
            // override of another row of the panel.
            let own = if matches!(
                command,
                C::WidenFolderPanel
                    | C::NarrowFolderPanel
                    | C::FolderContextMenu
                    | C::RenameFolderEntry
                    | C::DeleteFolderEntry
            ) {
                overrides(X::Folder, Some(*command))
            } else {
                Vec::new()
            };
            let defaults = match adopted.iter().find(|(row, _)| row == command) {
                Some((_, keys)) => keys.clone(),
                None => shipped
                    .iter()
                    .copied()
                    .filter(|chord| !taken.contains(chord) && !own.contains(chord))
                    .collect(),
            };
            resolved.push((*command, defaults));
        }
        for (command, defaults) in resolved {
            self.rows
                .iter_mut()
                .find(|row| row.context == X::Folder && row.command == command)
                .expect("folder command row")
                .defaults = defaults;
        }
    }

    /// Resolve the current local context first and consume unavailable or repeated bindings.
    pub fn command(&self, context: X, key: KeyEvent) -> Option<C> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let chord = Chord::delivered(key)?;
        self.dispatch
            .get(&(context, chord))
            .or_else(|| {
                context
                    .has_global()
                    .then(|| self.dispatch.get(&(X::Global, chord)))
                    .flatten()
            })
            .copied()
            .filter(|command| key.kind == KeyEventKind::Press || command.repeatable())
    }

    /// Tab completes in the path field unless the user assigned it another action.
    pub(crate) fn picker_tab_completes(&self) -> bool {
        let tab = Chord(K::Tab, M::NONE);
        matches!(
            self.dispatch.get(&(X::Picker, tab)),
            None | Some(C::FocusNext)
        ) && (self.picker_has_non_tab_focus()
            || [M::NONE, M::SHIFT].into_iter().any(|modifier| {
                !self
                    .dispatch
                    .contains_key(&(X::Picker, Chord(K::F(6), modifier)))
            }))
    }

    fn picker_has_non_tab_focus(&self) -> bool {
        let tab = Chord(K::Tab, M::NONE);
        self.dispatch.iter().any(|(&(context, chord), command)| {
            context == X::Picker
                && chord != tab
                && chord.portable()
                && matches!(command, C::FocusNext | C::FocusPrevious)
        })
    }

    /// A legacy map whose only focus key is Tab still needs a way out of the field.
    pub(crate) fn picker_field_command(&self, key: KeyEvent) -> Option<C> {
        let command = self.command(X::Picker, key);
        if key.kind == KeyEventKind::Release {
            return command;
        }
        let chord = Chord::delivered(key)?;
        if chord == Chord(K::Tab, M::NONE) && self.picker_tab_completes() {
            return (key.kind == KeyEventKind::Press).then_some(C::Tab);
        }
        if chord.0 == K::F(6)
            && matches!(chord.1, M::NONE | M::SHIFT)
            && !self.dispatch.contains_key(&(X::Picker, chord))
            && !self.picker_has_non_tab_focus()
            && self.picker_tab_completes()
        {
            return Some(if chord.1 == M::SHIFT {
                C::FocusPrevious
            } else {
                C::FocusNext
            });
        }
        command
    }

    /// Display the effective shortcuts for a specific command and context.
    pub fn shortcuts(&self, context: X, command: C) -> String {
        self.rows
            .iter()
            .find(|row| row.context == context && row.command == command)
            .map(|row| {
                row.keys()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .unwrap_or_default()
    }

    /// Prefer a legacy-decodable route in space-constrained help and recovery text.
    pub fn portable_hint(&self, context: X, command: C) -> String {
        self.rows
            .iter()
            .find(|row| row.context == context && row.command == command)
            .and_then(|row| {
                row.keys()
                    .iter()
                    .copied()
                    .find(|key| key.portable())
                    .or_else(|| row.keys().first().copied())
            })
            .map_or_else(String::new, |key| key.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_completion_keeps_custom_maps_reachable() {
        let tab = KeyEvent::new(K::Tab, M::NONE);
        let f6 = KeyEvent::new(K::F(6), M::NONE);
        let mut map = Keymap::default();
        map.set_override(X::Picker, "focus_next", vec!["Tab".parse().unwrap()])
            .unwrap();
        map.set_override(X::Picker, "focus_previous", vec![])
            .unwrap();
        map.revalidate().unwrap();
        assert_eq!(map.picker_field_command(tab), Some(C::Tab));
        assert_eq!(map.picker_field_command(f6), Some(C::FocusNext));
        assert_eq!(
            map.picker_field_command(KeyEvent::new(K::F(6), M::SHIFT)),
            Some(C::FocusPrevious)
        );
        assert_eq!(map.command(X::Picker, tab), Some(C::FocusNext));

        map.set_override(
            X::Picker,
            "activate",
            vec!["Enter".parse().unwrap(), "F6".parse().unwrap()],
        )
        .unwrap();
        map.revalidate().unwrap();
        assert_eq!(map.picker_field_command(f6), Some(C::Activate));
        assert_eq!(map.picker_field_command(tab), Some(C::Tab));
        map.set_override(
            X::Picker,
            "cancel",
            vec!["Escape".parse().unwrap(), "Shift+F6".parse().unwrap()],
        )
        .unwrap();
        map.revalidate().unwrap();
        assert!(!map.picker_tab_completes());
        assert_eq!(map.picker_field_command(tab), Some(C::FocusNext));

        map.set_override(X::Picker, "activate", vec!["Enter".parse().unwrap()])
            .unwrap();
        map.set_override(X::Picker, "focus_next", vec!["F6".parse().unwrap()])
            .unwrap();
        map.revalidate().unwrap();
        assert!(map.picker_tab_completes());
        assert_eq!(map.picker_field_command(tab), Some(C::Tab));

        map.set_override(
            X::Picker,
            "cancel",
            vec!["Escape".parse().unwrap(), "Tab".parse().unwrap()],
        )
        .unwrap();
        map.revalidate().unwrap();
        assert!(!map.picker_tab_completes());
        assert_eq!(map.picker_field_command(tab), Some(C::Cancel));
    }

    #[test]
    fn picker_field_defaults_preserve_existing_explicit_assignments() {
        let mut map = Keymap::default();
        for (shortcut, key) in [
            ("Delete", KeyEvent::new(K::Delete, M::NONE)),
            ("Ctrl+A", KeyEvent::new(K::Char('a'), M::CONTROL)),
        ] {
            map.set_override(
                X::Picker,
                "activate",
                vec!["Enter".parse().unwrap(), shortcut.parse().unwrap()],
            )
            .unwrap();
            map.revalidate().unwrap();
            assert_eq!(map.picker_field_command(key), Some(C::Activate));
        }
    }

    #[test]
    fn exact_chords_normalize_only_supported_aliases() {
        let canonical = "Ctrl+Alt+Shift+Cmd+Space";
        assert_eq!(
            "super+SHIFT+alt+cTrL+space"
                .parse::<Chord>()
                .unwrap()
                .to_string(),
            canonical
        );
        assert_eq!(
            Chord::delivered(KeyEvent::new(K::BackTab, M::CONTROL)),
            "Ctrl+Shift+Tab".parse().ok(),
        );
        for invalid in [
            "Space",
            "Shift+Z",
            "Ctrl+-",
            "Ctrl+Ctrl+A",
            "Cmd+Super+A",
            "Ctrl+F13",
            "Ctrl+A Ctrl+B",
            "Ctrl++A",
        ] {
            assert!(invalid.parse::<Chord>().is_err(), "{invalid}");
        }
        let map = Keymap::default();
        for kind in [
            KeyEventKind::Press,
            KeyEventKind::Repeat,
            KeyEventKind::Release,
        ] {
            assert_eq!(
                map.command(
                    X::Editor,
                    KeyEvent::new_with_kind(K::Char('S'), M::SUPER | M::SHIFT, kind)
                ),
                (kind == KeyEventKind::Press).then_some(C::SaveAs)
            );
            assert_eq!(
                map.command(X::Editor, KeyEvent::new_with_kind(K::Up, M::SHIFT, kind)),
                (kind != KeyEventKind::Release).then_some(C::Move(Movement::Up, true))
            );
        }
        assert_eq!(
            map.command(X::Dialog, KeyEvent::new(K::Char('q'), M::CONTROL)),
            None
        );
        assert_eq!(
            crate::input::text(KeyEvent::new(K::Char('界'), M::SHIFT)),
            Some('界')
        );
    }

    /// Configurations that already use Ctrl+B or Ctrl+T keep them; the
    /// folder panel default steps aside. (Focus Folder Panel moved from
    /// Ctrl+E to Ctrl+T in 0.3.2.)
    #[test]
    fn folder_defaults_yield_to_existing_shortcuts() {
        let mut map = Keymap::default();
        map.set_override(X::Global, "quit", vec!["Ctrl+B".parse().unwrap()])
            .unwrap();
        map.set_override(X::Editor, "select_all", vec!["Ctrl+T".parse().unwrap()])
            .unwrap();
        map.revalidate().unwrap();
        let ctrl = |ch| KeyEvent::new(K::Char(ch), M::CONTROL);
        assert_eq!(map.command(X::Editor, ctrl('b')), Some(C::Quit));
        assert_eq!(map.command(X::Editor, ctrl('t')), Some(C::SelectAll));
        assert_eq!(map.shortcuts(X::Global, C::ToggleFolderPanel), "");
        assert_eq!(map.shortcuts(X::Global, C::FocusFolderPanel), "");
        // Removing the competing override restores the default.
        map.set_override(X::Global, "quit", vec!["Ctrl+Q".parse().unwrap()])
            .unwrap();
        map.revalidate().unwrap();
        assert_eq!(
            map.command(X::Folder, ctrl('b')),
            Some(C::ToggleFolderPanel)
        );
    }

    /// B7: the four 0.3.2 defaults dispatch as documented, from the
    /// document and from the panel, and each steps aside for a
    /// configuration that already uses its chord.
    #[test]
    fn occurrence_defaults_dispatch_and_yield_to_existing_shortcuts() {
        let map = Keymap::default();
        for (chord, command) in [
            ("Ctrl+D", C::SelectNextOccurrence),
            ("Ctrl+E", C::SkipOccurrence),
            ("Ctrl+L", C::SelectAllOccurrences),
            ("Ctrl+T", C::FocusFolderPanel),
        ] {
            assert_eq!(map.command(X::Editor, press(chord)), Some(command));
            assert!(chord.parse::<Chord>().unwrap().portable(), "{chord}");
        }
        // The panel no longer answers Ctrl+E, and Ctrl+T works inside it.
        assert_eq!(map.command(X::Folder, press("Ctrl+E")), None);
        assert_eq!(
            map.command(X::Folder, press("Ctrl+T")),
            Some(C::FocusFolderPanel)
        );
        // The occurrence commands exist only in the document.
        assert_eq!(map.command(X::Search, press("Ctrl+D")), None);
        // A file from an earlier version that binds one of the chords in
        // the editor or globally keeps loading and keeps its binding.
        for (context, id, bound) in [
            (
                X::Editor,
                "move_page_down",
                C::Move(Movement::PageDown, false),
            ),
            (X::Global, "tabs", C::Tabs),
        ] {
            for (chord, command) in [
                ("Ctrl+D", C::SelectNextOccurrence),
                ("Ctrl+E", C::SkipOccurrence),
                ("Ctrl+L", C::SelectAllOccurrences),
            ] {
                let mut map = configured(&[(context, id, chord)])
                    .unwrap_or_else(|error| panic!("{chord} on {id}: {error}"));
                assert_eq!(map.command(X::Editor, press(chord)), Some(bound));
                assert_eq!(map.shortcuts(X::Editor, command), "", "{chord} on {id}");
                // The other two keep their keys.
                let kept = OCCURRENCE_DEFAULTS
                    .iter()
                    .filter(|(other, _)| *other != command)
                    .all(|(other, _)| !map.shortcuts(X::Editor, *other).is_empty());
                assert!(kept, "{chord} on {id}");
                // Without the override the default returns.
                map.set_override(context, id, Vec::new()).unwrap();
                map.revalidate().unwrap();
                assert_eq!(map.command(X::Editor, press(chord)), Some(command));
            }
            let map = configured(&[(context, id, "Ctrl+T")]).unwrap();
            assert_eq!(map.command(X::Editor, press("Ctrl+T")), Some(bound));
            assert_eq!(map.shortcuts(X::Global, C::FocusFolderPanel), "");
        }
        // An explicit Ctrl+E on the panel keeps it there; Skip has no key.
        let map = configured(&[(X::Global, "focus_folder_panel", "Ctrl+E")]).unwrap();
        assert_eq!(
            map.command(X::Editor, press("Ctrl+E")),
            Some(C::FocusFolderPanel)
        );
        assert_eq!(map.shortcuts(X::Editor, C::SkipOccurrence), "");
        assert_eq!(map.command(X::Editor, press("Ctrl+T")), None);
        // A chord the file gives an occurrence command itself must not
        // collide: that conflict was written for this version.
        let error = configured(&[(X::Editor, "skip_occurrence", "Ctrl+Q")]).unwrap_err();
        assert!(error.contains("conflicts"), "{error}");
        // Select next and Skip repeat while held; Select all does not.
        assert!(C::SelectNextOccurrence.repeatable() && C::SkipOccurrence.repeatable());
        assert!(!C::SelectAllOccurrences.repeatable());
    }

    /// A shortcut from before Save All goes on working, and Save All keeps the key
    /// that is left.
    #[test]
    fn the_keys_of_save_all_yield_to_older_shortcuts() {
        let map = configured(&[]).unwrap();
        for chord in ["Shift+F4", "Alt+Cmd+S"] {
            assert_eq!(map.command(X::Editor, press(chord)), Some(C::SaveAll));
        }
        for (taken, left) in [("Shift+F4", "Alt+Cmd+S"), ("Alt+Cmd+S", "Shift+F4")] {
            for (context, command, does) in
                [(X::Global, "find", C::Find), (X::Editor, "undo", C::Undo)]
            {
                let map = configured(&[(context, command, taken)]).unwrap();
                assert_eq!(map.command(X::Editor, press(taken)), Some(does), "{taken}");
                assert_eq!(map.command(X::Editor, press(left)), Some(C::SaveAll));
            }
        }
        // One that was chosen for Save All itself is a conflict.
        let twice = [(X::Global, "find", "F6"), (X::Global, "save_all", "F6")];
        assert!(configured(&twice).is_err());
    }

    /// The Tabs pane's menu key is only bound in dialogs. A configuration
    /// from before it, which uses the key for something else in dialogs, still
    /// loads and keeps its shortcut.
    #[test]
    fn the_tab_menu_key_yields_to_an_older_dialog_shortcut() {
        let key = press("Shift+F10");
        let map = Keymap::default();
        assert_eq!(map.command(X::Dialog, key), Some(C::TabContextMenu));
        assert_eq!(map.command(X::Folder, key), Some(C::FolderContextMenu));
        for context in [X::Editor, X::Controls, X::Search, X::Picker, X::Settings] {
            assert_eq!(map.command(context, key), None, "{context:?}");
        }
        assert_eq!(map.shortcuts(X::Global, C::TabContextMenu), "");

        let mut map = configured(&[(X::Dialog, "select_row", "Shift+F10")]).unwrap();
        assert_eq!(map.command(X::Dialog, key), Some(C::SelectRow));
        assert_eq!(map.shortcuts(X::Dialog, C::TabContextMenu), "");
        // Without the override the default returns.
        map.set_override(X::Dialog, "select_row", Vec::new())
            .unwrap();
        map.revalidate().unwrap();
        assert_eq!(map.command(X::Dialog, key), Some(C::TabContextMenu));
        // Two shortcuts of this version that collide are still reported.
        let error = configured(&[
            (X::Dialog, "select_row", "Shift+F10"),
            (X::Dialog, "tab_context_menu", "Shift+F10"),
        ]);
        assert!(error.unwrap_err().contains("conflicts"));
    }

    /// A keymap with `overrides` (context, command id, space-separated
    /// chords), validated.
    fn configured(overrides: &[(X, &str, &str)]) -> Result<Keymap, String> {
        let mut map = Keymap::default();
        for (context, id, chords) in overrides {
            let chords = chords
                .split_whitespace()
                .map(|chord| chord.parse().unwrap())
                .collect();
            map.set_override(*context, id, chords)?;
        }
        map.revalidate().map(|()| map)
    }

    fn press(text: &str) -> KeyEvent {
        let Chord(code, modifiers) = text.parse().unwrap();
        KeyEvent::new(code, modifiers)
    }

    /// The panel's own commands step aside for a global command on their
    /// chord, as a configuration written before 0.3.0 may have, and return
    /// when the override goes. They also step aside inside the panel.
    #[test]
    fn folder_command_defaults_yield_to_global_overrides() {
        for (chord, command, editor) in [
            ("Ctrl+R", C::RenameFolderEntry, None),
            ("Shift+F10", C::FolderContextMenu, None),
            ("Alt+Left", C::NarrowFolderPanel, None),
            ("Alt+Right", C::WidenFolderPanel, None),
            // The editor's own Delete has to move for this to be valid.
            ("Delete", C::DeleteFolderEntry, Some("Ctrl+D")),
        ] {
            let quit = format!("Ctrl+Q {chord}");
            let mut overrides = vec![(X::Global, "quit", quit.as_str())];
            overrides.extend(editor.map(|keys| (X::Editor, "delete", keys)));
            let mut map = configured(&overrides).unwrap_or_else(|error| panic!("{chord}: {error}"));
            assert_eq!(map.command(X::Folder, press(chord)), Some(C::Quit));
            assert_eq!(map.shortcuts(X::Folder, command), "", "{chord}");
            map.set_override(X::Global, "quit", vec!["Ctrl+Q".parse().unwrap()])
                .unwrap();
            map.revalidate().unwrap();
            assert_eq!(map.command(X::Folder, press(chord)), Some(command));
        }
        let map = configured(&[(X::Folder, "activate", "Enter Delete")]).unwrap();
        assert_eq!(map.command(X::Folder, press("Delete")), Some(C::Activate));
        assert_eq!(map.shortcuts(X::Folder, C::DeleteFolderEntry), "");
    }

    /// Configurations that 0.2.8 accepts put a global command on a chord
    /// the workspace contexts use by default, after moving those contexts
    /// off it. The `folder` context did not exist then, so its defaults on
    /// that chord step aside instead of rejecting the whole file.
    #[test]
    fn folder_defaults_yield_to_a_global_override_on_any_chord() {
        let mut map = configured(&[
            (X::Global, "tabs", "Shift+F6"),
            (X::Editor, "focus_previous", "Shift+Tab"),
            (X::Controls, "focus_previous", "Shift+Tab"),
            (X::Search, "focus_editor", "F6"),
        ])
        .unwrap();
        assert_eq!(map.command(X::Folder, press("Shift+F6")), Some(C::Tabs));
        assert_eq!(map.shortcuts(X::Folder, C::FocusPrevious), "Shift+Tab");
        // Without the override the default is back.
        map.set_override(X::Global, "tabs", Vec::new()).unwrap();
        map.revalidate().unwrap();
        assert_eq!(
            map.shortcuts(X::Folder, C::FocusPrevious),
            "Shift+Tab / Shift+F6"
        );

        let map = configured(&[
            (X::Global, "quit", "Ctrl+Q PageDown"),
            (X::Editor, "move_page_down", "Ctrl+D"),
            (X::Search, "move_page_down", "Shift+PageDown"),
        ])
        .unwrap();
        assert_eq!(map.command(X::Folder, press("PageDown")), Some(C::Quit));
        assert_eq!(
            map.shortcuts(X::Folder, C::Move(Movement::PageDown, false)),
            "Shift+PageDown"
        );
    }

    /// The same for the keys every surface must keep: with a global command
    /// on Escape, Enter or all four focus keys (and the workspace contexts
    /// moved to other keys, which 0.2.8 accepts), the panel takes the
    /// `controls` keys for that command, so it stays usable and the file
    /// still loads. The panel's other defaults make room for those keys.
    #[test]
    fn folder_recovery_keys_follow_controls_when_globals_take_them() {
        let map = configured(&[
            (X::Global, "tabs", "Escape"),
            (X::Editor, "cancel", "Ctrl+K"),
            (X::Controls, "cancel", "Ctrl+K"),
            (X::Search, "cancel", "Ctrl+K"),
        ])
        .unwrap();
        assert_eq!(map.command(X::Folder, press("Escape")), Some(C::Tabs));
        assert_eq!(map.command(X::Folder, press("Ctrl+K")), Some(C::Cancel));

        let map = configured(&[
            (X::Global, "tabs", "Enter"),
            (X::Editor, "insert_newline", "Ctrl+L"),
            (X::Controls, "activate", "Ctrl+L"),
            (X::Search, "activate", "Ctrl+L"),
        ])
        .unwrap();
        assert_eq!(map.command(X::Folder, press("Enter")), Some(C::Tabs));
        assert_eq!(map.command(X::Folder, press("Ctrl+L")), Some(C::Activate));

        let map = configured(&[
            (X::Global, "tabs", "Tab F6 Shift+Tab Shift+F6"),
            (X::Editor, "insert_tab", "Ctrl+T"),
            (X::Editor, "focus_search", "Ctrl+K"),
            (X::Editor, "focus_previous", "Ctrl+P"),
            (X::Controls, "focus_next", "Ctrl+K"),
            (X::Controls, "focus_previous", "Ctrl+P"),
            (X::Search, "focus_next", "Ctrl+K"),
            (X::Search, "focus_previous", "Ctrl+P"),
            (X::Search, "focus_editor", "Ctrl+L"),
        ])
        .unwrap();
        assert_eq!(map.command(X::Folder, press("Tab")), Some(C::Tabs));
        assert_eq!(map.shortcuts(X::Folder, C::FocusNext), "Ctrl+K");
        assert_eq!(map.shortcuts(X::Folder, C::FocusPrevious), "Ctrl+P");

        // The key taken over for Cancel is one the panel used for focus,
        // and Rename's default is the key taken over for Activate.
        let map = configured(&[
            (X::Global, "tabs", "Escape Enter"),
            (X::Editor, "cancel", "Ctrl+K"),
            (X::Editor, "insert_newline", "Ctrl+L"),
            (X::Controls, "cancel", "F6"),
            (X::Controls, "focus_next", "Tab"),
            (X::Controls, "activate", "Ctrl+R"),
            (X::Search, "cancel", "Ctrl+K"),
            (X::Search, "activate", "Ctrl+L"),
        ])
        .unwrap();
        assert_eq!(map.command(X::Folder, press("F6")), Some(C::Cancel));
        assert_eq!(map.shortcuts(X::Folder, C::FocusNext), "Tab");
        assert_eq!(map.command(X::Folder, press("Ctrl+R")), Some(C::Activate));
        assert_eq!(map.shortcuts(X::Folder, C::RenameFolderEntry), "");
    }

    /// Only defaults step aside. A shortcut written for the panel that
    /// collides with a global command, with another row of the panel, or
    /// that removes a key every surface needs is still rejected.
    #[test]
    fn explicit_folder_shortcuts_that_conflict_are_rejected() {
        for (overrides, error) in [
            (
                &[(X::Folder, "rename_folder_entry", "Ctrl+Q")][..],
                "folder.rename_folder_entry: Ctrl+Q conflicts with global.quit",
            ),
            (
                &[
                    (X::Global, "tabs", "Ctrl+T"),
                    (X::Folder, "cancel", "Ctrl+T"),
                ],
                "folder.cancel: Ctrl+T conflicts with global.tabs",
            ),
            (
                &[(X::Folder, "activate", "Escape")],
                "folder.cancel: Escape conflicts with activate",
            ),
            (
                &[(X::Folder, "cancel", "")],
                "folder: Cancel requires a portable shortcut",
            ),
            (
                // The key the panel takes from `controls` for Cancel is
                // also given to Rename.
                &[
                    (X::Global, "tabs", "Escape"),
                    (X::Editor, "cancel", "Ctrl+K"),
                    (X::Controls, "cancel", "Ctrl+K"),
                    (X::Search, "cancel", "Ctrl+K"),
                    (X::Folder, "rename_folder_entry", "Ctrl+K"),
                ],
                "folder.rename_folder_entry: Ctrl+K conflicts with cancel",
            ),
        ] {
            assert_eq!(configured(overrides).err().as_deref(), Some(error));
        }
    }

    #[test]
    fn documented_default_catalog_matches_dispatch() {
        use std::fmt::Write as _;
        let map = Keymap::default();
        let mut table =
            String::from("\n| Context | Command ID | Defaults |\n| --- | --- | --- |\n");
        for context in X::ALL {
            for row in map.rows.iter().filter(|row| row.context == context) {
                let keys = map.shortcuts(context, row.command);
                writeln!(
                    table,
                    "| `{}` | `{}` | {} |",
                    context.id(),
                    row.command.id(),
                    if keys.is_empty() { "—" } else { &keys }
                )
                .unwrap();
            }
        }
        let docs = include_str!("../../README.md");
        let (_, docs) = docs.split_once("<!-- keymap-defaults:start -->").unwrap();
        let (docs, _) = docs.split_once("<!-- keymap-defaults:end -->").unwrap();
        if docs != table {
            eprintln!("<!-- keymap-defaults:start -->{table}<!-- keymap-defaults:end -->");
        }
        assert_eq!(
            docs, table,
            "README command catalog must reflect default dispatch"
        );
    }
}
