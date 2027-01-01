//! Single-reader event loop with monotonic frame scheduling and bounded background work.

use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    editor::{Action, After, ClipboardTransfer, Editor, LineEndingStatus},
    ingress::Ingress,
};
use ratatui::{Terminal, TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect};
use std::path::PathBuf;

use crate::{
    Exit,
    app::{AppState, Intent},
    input::Input,
    status::{Severity, StatusInbox, StatusMessage},
    terminal::{ClipboardWrite, Signals, TerminalOutput, TerminalSession, UnixTerminal},
    ui::{self, LayoutSnapshot},
    working_folder::WorkingFolder,
};

/// Routine frames are limited to approximately 60 Hz; idle input waits never exceed 20 ms.
const FRAME_INTERVAL: Duration = Duration::from_nanos(16_666_667);
/// How long ede waits for the last backup of what is unsaved.
const LAST_BACKUP: Duration = Duration::from_secs(2);
/// Upper bound on signal latency caused by waiting for a terminal event.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Runtime effects and time, separated for deterministic loop tests.
trait Host {
    /// Monotonic time since this session began.
    fn now(&self) -> Duration;
    /// Poll/read from the sole event source; unknown events may yield None.
    fn input(&mut self, timeout: Duration) -> io::Result<Option<Input>>;
    /// Draw the supplied immutable geometry and state.
    fn draw(&mut self, app: &AppState, layout: &LayoutSnapshot) -> io::Result<()>;
    /// Obtain current cell dimensions, including after resume.
    fn area(&self) -> io::Result<Rect>;
    /// Take an external termination request, if present.
    fn termination(&self) -> Option<u8>;
    /// Take a request to suspend from an external signal.
    fn suspend_requested(&self) -> bool;
    /// Take a SIGCONT notification requiring a fresh frame.
    fn continued(&self) -> bool;
    /// Take a paste cancellation that arrived outside the terminal byte stream.
    fn cancel_paste_requested(&self) -> bool {
        false
    }
    /// Restore/suspend/reacquire, returning false when job control is unavailable.
    fn suspend(&mut self) -> io::Result<bool>;
    /// Clear backend state so the next frame fully redraws after continuation.
    fn clear(&mut self) -> io::Result<()>;
    /// Acquire an enhanced keyboard mode after asynchronous capability detection.
    fn keyboard(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// Toggle mouse reporting without altering the user's terminal settings.
    fn mouse(&mut self, _enabled: bool) -> io::Result<()> {
        Ok(())
    }
    /// Send a prepared terminal clipboard frame beside normal drawing.
    fn clipboard(&mut self, _transfer: &ClipboardTransfer) -> ClipboardWrite {
        ClipboardWrite::Unavailable
    }
}

/// Concrete session adapter; backend rendering and lifecycle ownership remain separate.
struct TerminalHost<'a> {
    terminal: Terminal<CrosstermBackend<TerminalOutput>>,
    session: &'a mut TerminalSession<UnixTerminal>,
    signals: &'a Signals,
    started: Instant,
    ingress: Ingress,
}

impl Host for TerminalHost<'_> {
    /// Use an elapsed monotonic clock rather than wall time.
    fn now(&self) -> Duration {
        self.started.elapsed()
    }
    /// Receive normalized events from the sole bounded terminal reader.
    fn input(&mut self, timeout: Duration) -> io::Result<Option<Input>> {
        self.ingress.input(timeout)
    }
    /// Render the same geometry later used for mouse routing.
    fn draw(&mut self, app: &AppState, layout: &LayoutSnapshot) -> io::Result<()> {
        if self.terminal.get_frame().area() != layout.area {
            self.terminal.resize(layout.area)?;
        }
        self.terminal.draw(|frame| ui::render(frame, app, layout))?;
        Ok(())
    }
    /// Read the backend dimensions without capability queries.
    fn area(&self) -> io::Result<Rect> {
        let (width, height) = self.session.driver().size()?;
        Ok(Rect::new(0, 0, width, height))
    }
    /// Forward signal flags without signal-handler I/O.
    fn termination(&self) -> Option<u8> {
        self.signals.termination()
    }
    /// Forward a pending job-control request.
    fn suspend_requested(&self) -> bool {
        self.signals.suspend_requested()
    }
    /// Forward a continuation notification.
    fn continued(&self) -> bool {
        self.signals.continued()
    }
    fn cancel_paste_requested(&self) -> bool {
        self.signals.cancel_paste_requested()
    }
    /// Restore and stop outside the reducer and signal handler.
    fn suspend(&mut self) -> io::Result<bool> {
        self.session.suspend()
    }
    /// Enhanced input state belongs to the same lifecycle guard as raw/mouse modes.
    fn keyboard(&mut self) -> io::Result<()> {
        self.session.set_keyboard()
    }
    /// Preserve capture choice across suspension and restore it on exit.
    fn mouse(&mut self, enabled: bool) -> io::Result<()> {
        self.session.set_mouse(enabled)
    }
    fn clipboard(&mut self, transfer: &ClipboardTransfer) -> ClipboardWrite {
        self.session.clipboard(
            transfer,
            || self.signals.output_interrupted(),
            || self.signals.terminating(),
        )
    }
    /// Invalidate Ratatui's previous buffer following re-entry.
    fn clear(&mut self) -> io::Result<()> {
        // Terminal::clear() queries the cursor position in Ratatui 0.30.2. A fullscreen
        // resize invalidates both buffers without a terminal round trip, even at the same size.
        let area = self.area()?;
        self.terminal.resize(area)
    }
}

/// Resources and preferences captured at the validated launch boundary.
pub(crate) struct Launch {
    pub directory: PathBuf,
    pub documents: crate::stream::Startup,
    pub recovery: crate::recovery::Options,
    pub syntax_program: Option<PathBuf>,
    pub desktop_clipboard: Option<Arc<crate::clipboard::Backend>>,
    pub config: crate::settings::Location,
}

/// Run with explicitly acquired modes; Ratatui initialization helpers are not used.
pub(crate) fn run(
    session: &mut TerminalSession<UnixTerminal>,
    signals: &Signals,
    inbox: StatusInbox,
    launch: Launch,
) -> io::Result<Exit> {
    let (width, height) = session.driver().size()?;
    // The event loop owns resize/layout changes. A fixed viewport prevents Ratatui
    // independently resizing between snapshot construction, drawing, and hit-testing.
    let terminal = Terminal::with_options(
        CrosstermBackend::new(session.driver().output()?),
        TerminalOptions {
            viewport: Viewport::Fixed(Rect::new(0, 0, width, height)),
        },
    )?;
    let picker = crate::picker::Picker::new()?;
    // Input is read before the editor has opened the profile, so the two
    // share the folder for working files, which is known only then.
    let folder = WorkingFolder::default();
    let ssh = crate::ssh::Ssh::new(
        crate::ssh::folder::Folder::new(folder.clone()),
        launch.syntax_program.clone(),
    );
    let ingress = Ingress::new(
        session.driver().input()?,
        (width, height),
        folder.clone(),
        ssh.vault().clone(),
    )?;
    let mut host = TerminalHost {
        terminal,
        session,
        signals,
        started: Instant::now(),
        ingress,
    };
    let urls = launch.documents.urls.clone();
    let connections = crate::ssh::connections::Connections::new(ssh.clone());
    let documents = crate::stream::Startup {
        connections: Some(connections.clone()),
        ..launch.documents
    };
    let mut editor = Editor::new(
        launch.directory.clone(),
        documents,
        launch.recovery,
        launch.syntax_program,
        launch
            .config
            .user_directory()
            .map(std::path::Path::to_owned),
        folder.clone(),
    )?;
    let highlighting = editor.highlighting_process();
    let mut app = AppState::new();
    app.startup_urls = urls;
    app.set_launch_directory(launch.directory);
    app.desktop_clipboard = launch.desktop_clipboard;
    app.config_location = launch.config;
    app.ssh = Some(ssh.clone());
    app.connections = Some(connections);
    app.working_folder = Some(folder);
    app.settings.startup(&app.config_location);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        event_loop_impl(&mut host, inbox, Some(&mut editor), Some(&picker), &mut app)
    }));
    app.revoke_clipboard();
    let settings_exit = app.settings.exit(&app.config_location);
    host.ingress.stop();
    // Before the editor gives up the profile, in which the ssh folder is.
    ssh.close();
    let streamed = editor.streamed();
    // After a Quit the user has decided about everything. The end can also come from
    // outside. Then what was typed last is backed up, once the user has the terminal
    // back.
    let editor = editor.leave();
    let picker_worker = picker.shutdown();
    let restoration = host.session.restore();
    let output_lost = host.session.output_lost();
    highlighting.pause();
    let (worker, is_backed_up) = editor.wait(LAST_BACKUP);
    let bounded_cleanup = streamed || output_lost || !is_backed_up;
    if !bounded_cleanup {
        host.ingress.join();
    }
    drop(host);
    let deadline = Instant::now() + Duration::from_millis(250);
    for worker in [worker, picker_worker].into_iter().flatten() {
        if bounded_cleanup {
            while !worker.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if !bounded_cleanup || worker.is_finished() {
            let _ = worker.join();
        }
    }
    if let Some(message) = settings_exit.or_else(|| app.settings.exit(&app.config_location))
        && !output_lost
    {
        eprintln!("ede: {message}");
    }
    match result {
        Ok(result) => {
            restoration?;
            result
        }
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Own UI state, checking signals between individual events even during an input flood.
fn event_loop_impl(
    host: &mut impl Host,
    inbox: StatusInbox,
    mut editor: Option<&mut Editor>,
    picker: Option<&crate::picker::Picker>,
    app: &mut AppState,
) -> io::Result<Exit> {
    let mut area = host.area()?;
    let mut layout = LayoutSnapshot::new(area, app.help, 0);
    let mut rendered_generation = None;
    let mut last_draw = None;
    let mut requested_geometry = None;
    let mut drag_scroll = false;
    let mut inspected_details = None;

    loop {
        if let Some(signal) = host.termination() {
            return Ok(Exit { code: 128 + signal });
        }
        if host.cancel_paste_requested()
            && !app.cancel_receiving_paste()
            && let Some(bridge) = editor.as_deref()
        {
            bridge.cancel_paste();
        }
        if let Some(bridge) = editor.as_deref() {
            bridge.receiving(app.receiving_paste_tab());
        }
        if let Some(bridge) = editor.as_deref_mut() {
            if bridge.failed() {
                return Err(io::Error::other(
                    "Editor worker stopped unexpectedly; terminal restored on exit",
                ));
            }
            if let Some(screen) = bridge.screen() {
                // What the editor says of a save that waits comes after the drop.
                app.hear_connections();
                let pending = bridge.pending(screen.acknowledged);
                app.update(screen, pending);
                if drag_scroll && !pending {
                    drag_scroll = false;
                    if let Some(intent) = app.drag_hit(&layout)
                        && effect(intent, host, app, Some(bridge), picker)?
                    {
                        return Ok(Exit { code: 0 });
                    }
                }
            }
            for _ in 0..16 {
                let Ok(event) = bridge.events.try_recv() else {
                    break;
                };
                if let crate::editor::Event::ProfileUnavailable(message) = event {
                    return Err(io::Error::other(message));
                }
                let had_surface = app.modal.is_some() || app.help;
                let intent = app.event(event);
                if !had_surface && (app.modal.is_some() || app.help) {
                    bridge.revoke_search_navigation();
                    app.revoke_clipboard_target();
                }
                if let Some(intent) = intent
                    && effect(intent, host, app, Some(bridge), picker)?
                {
                    return Ok(Exit { code: 0 });
                }
            }
        }
        if let Some(reply) = picker.and_then(crate::picker::Picker::poll) {
            app.picker_reply(reply);
        }
        app.poll_settings(editor.as_deref_mut());
        if let Some((tab, status)) = app.details_line_ending() {
            // Retry a failed read when Details reopens without polling failures.
            let inspect = status == LineEndingStatus::Detecting
                || (status == LineEndingStatus::Unavailable && inspected_details != Some(tab));
            if inspect
                && !app.pending
                && let Some(bridge) = editor.as_deref_mut()
                && bridge.submit(Action::InspectLineEnding(tab))
            {
                inspected_details = Some(tab);
                app.pending = true;
            }
        } else {
            inspected_details = None;
        }
        if let Some(signal) = host.termination() {
            return Ok(Exit { code: 128 + signal });
        }
        if host.suspend_requested() {
            app.request_suspend();
        }
        if app.suspend_ready() {
            suspend(host, app, editor.as_deref())?;
            area = host.area()?;
            rendered_generation = None;
        }
        if host.continued() {
            app.revoke_clipboard();
            host.clear()?;
            area = host.area()?;
            app.input(Input::Resize(area.width, area.height), &layout);
            rendered_generation = None;
        }
        // A producer refilling the queue cannot starve input or signals.
        for _ in 0..64 {
            let Some(message) = inbox.pop() else {
                break;
            };
            app.show_notice(message);
        }
        if let Some(bridge) = editor.as_deref()
            && let Some(transfer) = bridge.take_clipboard(app.screen.acknowledged)
        {
            match deliver_clipboard(host, app, transfer) {
                ClipboardWrite::Lost => {
                    return Ok(Exit {
                        code: host.termination().map_or(1, |signal| 128 + signal),
                    });
                }
                // The terminal held part of a cancelled frame: draw everything again.
                ClipboardWrite::Cancelled => {
                    host.clear()?;
                    rendered_generation = None;
                }
                _ => {}
            }
        }
        // Follow the attached session's side panel: listings, and debounced
        // saves of its state.
        if let Some(intent) = app.folder_tick(host.now()) {
            let rejections = app.editor_rejections;
            if effect(intent, host, app, editor.as_deref_mut(), picker)? {
                return Ok(Exit { code: 0 });
            }
            // A save the busy queue refused is tried again later.
            if app.editor_rejections != rejections {
                app.folder_tick_refused();
            }
        }
        reconcile_layout(area, app, &mut layout);
        if let Some(intent) = app.tick(host.now(), &layout) {
            drag_scroll = true;
            if effect(intent, host, app, editor.as_deref_mut(), picker)? {
                return Ok(Exit { code: 0 });
            }
        }
        // A timer can submit a pasted path and close its dialog. Reconcile that
        // change before drawing or reading another key, just like input effects.
        reconcile_layout(area, app, &mut layout);
        let geometry = editor_geometry(&layout);
        if requested_geometry != Some(geometry) {
            if let Some(bridge) = editor.as_deref_mut() {
                if bridge.submit(Action::Size {
                    width: geometry.0,
                    height: geometry.1,
                    generation: geometry.2,
                    search_cover: geometry.3,
                    numbers: geometry.4,
                }) {
                    requested_geometry = Some(geometry);
                    app.pending = true;
                }
            } else {
                requested_geometry = Some(geometry);
            }
        }
        let now = host.now();
        let elapsed = last_draw.map(|last| now.saturating_sub(last));
        if rendered_generation.is_none()
            || (app.dirty && elapsed.is_none_or(|elapsed| elapsed >= FRAME_INTERVAL))
        {
            draw(host, app, &layout, &mut rendered_generation, &mut last_draw)?;
        }
        let timeout = if app.dirty {
            FRAME_INTERVAL
                .saturating_sub(host.now().saturating_sub(last_draw.unwrap_or_default()))
                .min(POLL_INTERVAL)
        } else {
            POLL_INTERVAL
        };
        // A pending interaction may finish just after the previous poll. Check its
        // result promptly; idle sessions retain the longer low-overhead wait.
        let timeout = if app.pending {
            timeout.min(Duration::from_millis(2))
        } else {
            timeout
        };
        let Some(input) = host.input(timeout)? else {
            continue;
        };
        if matches!(input, Input::KeyboardSupported) {
            if host.now() <= Duration::from_millis(500) {
                host.keyboard()?;
                app.enhanced_keyboard = true;
                app.dirty = true;
            }
            continue;
        }
        // Coalesced resize/overlay changes must reach the screen before pointer hit-testing.
        if matches!(input, Input::Pointer(_) | Input::MissedPress(..))
            && (app.dirty || rendered_generation != Some(layout.generation))
        {
            draw(host, app, &layout, &mut rendered_generation, &mut last_draw)?;
        }
        if let Input::Resize(width, height) = input {
            area = Rect::new(0, 0, width, height);
        }
        let had_surface = app.modal.is_some() || app.help;
        let intent = app.input(input, &layout);
        if !had_surface
            && (app.modal.is_some() || app.help)
            && let Some(bridge) = editor.as_deref()
        {
            bridge.revoke_search_navigation();
        }
        if let Some(intent) = intent
            && effect(intent, host, app, editor.as_deref_mut(), picker)?
        {
            return Ok(Exit { code: 0 });
        }
        // Admit a completed paste before releasing its reception guard.
        if let Some(bridge) = editor.as_deref() {
            bridge.receiving(app.receiving_paste_tab());
        }
    }
}

/// Validate dispatch authority and report whether the terminal transport accepted the copy.
fn deliver_clipboard(
    host: &mut impl Host,
    app: &mut AppState,
    transfer: ClipboardTransfer,
) -> ClipboardWrite {
    if app.system_clipboard_epoch() != Some(transfer.epoch) {
        if Some(transfer.sequence) == app.screen.clipboard_sequence {
            let message = if transfer.cut {
                "Cut internally | system request revoked"
            } else {
                "Copied internally | system revoked"
            };
            app.report_clipboard(transfer.sequence, message);
        }
        return ClipboardWrite::Unavailable;
    }
    let outcome = host.clipboard(&transfer);
    let retained = if transfer.cut {
        crate::editor::CUT_INTERNALLY
    } else {
        crate::editor::COPIED_INTERNALLY
    };
    let message = match outcome {
        ClipboardWrite::Sent => "Terminal copy sent | unconfirmed".into(),
        ClipboardWrite::Unavailable => format!("{retained} | Terminal write failed"),
        ClipboardWrite::TmuxFailed(failure) => format!("{retained} | {}", failure.message()),
        ClipboardWrite::TmuxPartial {
            sent,
            total,
            failure,
        } => {
            format!(
                "{retained} | tmux sent {sent}/{total} | {}",
                failure.message()
            )
        }
        ClipboardWrite::Cancelled => {
            format!("{retained} | Terminal copy failed: terminal not keeping up")
        }
        ClipboardWrite::Lost => return outcome,
    };
    app.report_clipboard(transfer.sequence, message);
    outcome
}

/// Keep displayed controls and focus consistent after asynchronous or timer-driven transitions.
pub(crate) fn reconcile_layout(area: Rect, app: &mut AppState, layout: &mut LayoutSnapshot) {
    if layout.area != area || layout.signature != LayoutSnapshot::signature(app) {
        let mut next = LayoutSnapshot::for_app(area, app, layout.generation.wrapping_add(1));
        next.keep_document(layout);
        app.preserve_save_press(layout, &next);
        app.preserve_unchanged_press(layout, &next);
        app.follow_target(layout, &next);
        *layout = next;
    }
    app.sync_layout(layout);
}

/// Apply effects outside the reducer. Queue exhaustion is explicit and never drops accepted text.
fn effect(
    intent: Intent,
    host: &mut impl Host,
    app: &mut AppState,
    editor: Option<&mut Editor>,
    picker: Option<&crate::picker::Picker>,
) -> io::Result<bool> {
    let intent = if matches!(intent, Intent::CancelGuardedPicker) {
        if let Some(picker) = picker {
            picker.cancel();
        }
        Intent::Editor(Action::CancelGuard)
    } else {
        intent
    };
    match intent {
        Intent::Sequence(intents) => {
            let mut editor = editor;
            return apply_sequence(intents, |intent| {
                let rejections = app.editor_rejections;
                Ok(
                    if effect(intent, host, app, editor.as_deref_mut(), picker)? {
                        Applied::Quit
                    } else if app.editor_rejections != rejections {
                        Applied::Rejected
                    } else {
                        Applied::Continue
                    },
                )
            });
        }
        Intent::Quit => {
            if let Some(editor) = editor {
                // Save the side panel first; actions run in order. The save
                // is skipped unless Quit still fits after it.
                if editor.has_room(2)
                    && let Some(save) = app.folder_flush()
                    && !editor.submit(save)
                {
                    app.folder_retry();
                }
                if editor.submit(Action::FinishQuit) {
                    app.expect_guard(editor.sequence());
                }
            } else {
                return Ok(true);
            }
        }
        Intent::QuitConfirmed => return Ok(true),
        Intent::Suspend => app.request_suspend(),
        Intent::MouseCapture(enabled) => host.mouse(enabled)?,
        Intent::Picker(request) => {
            if let Some(picker) = picker {
                picker.request(request);
            }
        }
        Intent::CancelPicker | Intent::CancelGuardedPicker => {
            if let Some(picker) = picker {
                picker.cancel();
            }
        }
        Intent::DismissSearch => {
            if editor.is_none_or(|editor| {
                let admitted = editor.submit(Action::InvalidateSearch);
                app.pending |= admitted;
                admitted
            }) {
                app.close_search();
            } else {
                app.show_notice(StatusMessage::new(
                    Severity::Warning,
                    "Busy: retry closing Find/Replace",
                ));
            }
        }
        Intent::MinimizeSearch => {
            if let Some(editor) = editor {
                editor.revoke_search_navigation();
            }
            app.minimize_search();
        }
        Intent::CancelWork { keep_search } => {
            if let Some(editor) = editor {
                editor.cancel_work(!keep_search);
            }
        }
        Intent::Editor(action) => {
            if let Some(editor) = editor {
                if action.invalidates_clipboard_target() {
                    app.revoke_clipboard_target();
                }
                let action = match (app.screen.tab, action) {
                    (
                        Some(tab),
                        action @ (Action::Command(_)
                        | Action::Clipboard { .. }
                        | Action::NativeCopy { .. }
                        | Action::NativePaste { .. }
                        | Action::Insert(_)
                        | Action::Paste(_)
                        | Action::Save(_)
                        | Action::Scroll(..)
                        | Action::Hit { .. }
                        | Action::ClearSelection
                        | Action::GoTo(_)),
                    ) => Action::ForTab(tab, Box::new(action)),
                    (_, action) => action,
                };
                let save_dialog = matches!(action, Action::Save(None))
                    || matches!(&action, Action::ForTab(_, inner) if matches!(**inner, Action::Save(None)));
                let guard = match action {
                    Action::Guard(after)
                    | Action::Discard(after, _)
                    | Action::SaveGuard(after, _)
                    | Action::SaveAllGuard(after)
                    | Action::KeepEdits(after)
                    | Action::KeepAllEdits(after)
                    | Action::DiscardKept(after) => Some(after),
                    Action::GuardInSection(tab, ..) => Some(After::Close(tab)),
                    _ => None,
                };
                let switching = matches!(
                    action,
                    Action::New
                        | Action::Open(_)
                        | Action::OpenOnServer(..)
                        | Action::SelectSession(_)
                        | Action::NewSession(_)
                        | Action::OpenFolder(_)
                        | Action::OpenFolderOnServer(..)
                        | Action::Follow(_)
                        | Action::FollowOnServer(..)
                        | Action::OpenUrl(_)
                        | Action::Switch(_)
                        | Action::CycleTab(_)
                        | Action::CancelOpen(_)
                        | Action::CancelActiveOpen(_)
                ) || match action {
                    Action::RemoveTab(tab) => Some(tab) == app.screen.tab,
                    Action::CollapseGroup { id, collapsed, .. } => {
                        app.toggle_switches(id, collapsed)
                    }
                    _ => false,
                };
                let search_page = match &action {
                    Action::SearchPage(request) => Some(*request),
                    _ => None,
                };
                let find = matches!(&action, Action::Search(request) if request.operation == crate::editor::search::Operation::First);
                if matches!(action, Action::CancelActiveOpen(Some(_))) {
                    editor.cancel();
                }
                let close_step = matches!(
                    action,
                    Action::CloseSession(
                        crate::editor::shared::CloseCommand::Choose(..)
                            | crate::editor::shared::CloseCommand::Step(_)
                    )
                );
                let move_gate = match &action {
                    Action::MoveTabs(request) => Some(request.gate.clone()),
                    _ => None,
                };
                let place_gate = match &action {
                    Action::Placement(request) => request.gate().cloned(),
                    _ => None,
                };
                let folder_entry = match &action {
                    Action::FolderEntry(request) => Some(request.id),
                    _ => None,
                };
                let tab_switch = matches!(
                    action,
                    Action::Switch(_)
                        | Action::CycleTab(_)
                        | Action::CollapseGroup { .. }
                        | Action::FocusConflictTab(_)
                );
                if editor.submit(action) {
                    if tab_switch {
                        app.tab_switch_submitted(editor.sequence());
                    }
                    if find {
                        app.expect_find_focus(editor.sequence());
                    }
                    if let Some(after) = guard {
                        app.expect_guard_for(editor.sequence(), after);
                    } else if close_step {
                        // Close guards and Save As events carry this action's sequence.
                        app.expect_guard(editor.sequence());
                    }
                    if switching {
                        app.switching = Some(editor.sequence());
                    }
                    if save_dialog {
                        app.expect_save_dialog(editor.sequence());
                    }
                    app.pending = true;
                    app.dirty = true;
                } else {
                    if let Some(request) = search_page {
                        app.search_page_rejected(request);
                    }
                    app.editor_rejections = app.editor_rejections.wrapping_add(1);
                    let message = "Busy: input rejected; retry when ready";
                    // Keep rejection visible even when a pending worker immediately
                    // replaces the status row with its next ordinary completion.
                    if let Some(gate) = move_gate {
                        app.event(crate::editor::Event::Moved(gate, Err(message.into())));
                    } else if let Some(gate) = place_gate {
                        let failed = crate::editor::shared::NotPlaced::Failed(message.into());
                        app.event(crate::editor::Event::Placed(gate, Err(failed)));
                    } else if let Some(id) = folder_entry {
                        // The side panel waits for the answer to its create
                        // or rename: without one it would refuse every
                        // later change.
                        app.event(crate::editor::Event::FolderEntry(id, Err(message.into())));
                    } else {
                        app.event(crate::editor::Event::Failure(message.into()));
                    }
                    // A batch that stops here can have more to say than its alert.
                    if !app.names_kept() {
                        app.show_notice(StatusMessage::new(Severity::Warning, message));
                    }
                }
            } else if matches!(action, Action::Guard(After::Quit)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// How one step of an [`Intent::Sequence`] ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Applied {
    Continue,
    /// The step ended the run.
    Quit,
    /// The editor refused the step; later steps depend on it and are dropped.
    Rejected,
}

/// Apply a sequence in order, stopping at the first step that quits or is rejected.
///
/// Later steps of a sequence assume the earlier ones took effect, as when a
/// batch close removes one tab and then guards the next. Returns whether the
/// run should end.
fn apply_sequence(
    intents: Vec<Intent>,
    mut apply: impl FnMut(Intent) -> io::Result<Applied>,
) -> io::Result<bool> {
    for intent in intents {
        match apply(intent)? {
            Applied::Continue => {}
            Applied::Quit => return Ok(true),
            Applied::Rejected => break,
        }
    }
    Ok(false)
}

#[cfg(test)]
/// Exercise the scheduler independently of real storage or worker timing.
fn event_loop(host: &mut impl Host, inbox: StatusInbox) -> io::Result<Exit> {
    event_loop_impl(host, inbox, None, None, &mut AppState::new())
}

/// Draw and update scheduler bookkeeping in one place, including forced pointer-layout frames.
fn draw(
    host: &mut impl Host,
    app: &mut AppState,
    layout: &LayoutSnapshot,
    rendered: &mut Option<u64>,
    last_draw: &mut Option<Duration>,
) -> io::Result<()> {
    let supported = layout.area.width >= 40 && layout.area.height >= 8;
    if supported {
        app.present_export_feedback();
    }
    host.draw(app, layout)?;
    app.dirty = false;
    if supported {
        app.status_drawn();
    }
    *rendered = Some(layout.generation);
    *last_draw = Some(host.now());
    Ok(())
}

/// Report unavailable job control without leaving active modes partially restored.
fn suspend(host: &mut impl Host, app: &mut AppState, editor: Option<&Editor>) -> io::Result<()> {
    app.revoke_clipboard();
    if let Some(editor) = editor {
        app.syntax_epoch = editor.pause_highlighting();
        app.screen.syntax_projection = None;
        if app.screen.syntax_status == crate::syntax::Status::Ready {
            app.screen.syntax_status = crate::syntax::Status::Preparing;
        }
    }
    let result = host.suspend();
    if let Some(editor) = editor
        && result.is_ok()
    {
        editor.resume_highlighting();
    }
    if result? {
        host.clear()?;
        app.input(
            Input::FocusLost,
            &LayoutSnapshot::new(host.area()?, app.help, 0),
        );
        app.dirty = true;
    } else {
        app.show_notice(StatusMessage::new(
            Severity::Warning,
            "Suspension unavailable in this session",
        ));
    }
    Ok(())
}

/// The document geometry the editor lays out for `layout`: width, height,
/// layout generation, and the rows the search window covers at the bottom.
///
/// Nothing of the document is drawn while the window is too small, so the
/// editor lays out no rows rather than the one or two the rules leave:
/// following input then keeps its place for the full size.
fn editor_geometry(layout: &LayoutSnapshot) -> (u16, u16, u64, u16, bool) {
    let content = layout.content();
    let (width, height) = layout.document_size();
    (
        width,
        height,
        layout.document_generation,
        layout
            .search_bounds()
            .map_or(0, |window| content.bottom() - window.y),
        layout.signature.line_numbers,
    )
}

#[cfg(test)]
mod server_files;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{command::Command, status};
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
    use std::{cell::Cell, collections::VecDeque};

    /// N2: the editor is told of no document rows while only the resize
    /// hint is drawn, and of the content area at a drawable size.
    #[test]
    fn editor_geometry_has_no_rows_while_the_window_is_too_small() {
        let app = AppState::new();
        let small = LayoutSnapshot::for_app(Rect::new(0, 0, 30, 5), &app, 3);
        assert_eq!(editor_geometry(&small), (0, 0, 3, 0, true));
        let full = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 3);
        let content = full.content();
        assert_eq!(
            editor_geometry(&full),
            (content.width, content.height, 3, 0, true)
        );
    }

    /// Review finding: the Go To prompt keeps the expanded Find window's
    /// cover and the minimized bar's row, so the editor reveals a Go To
    /// target above Find, and the document does not resize behind the box.
    #[test]
    fn go_to_keeps_the_find_cover_in_the_editor_geometry() {
        let mut app = AppState::new();
        app.screen.loading = false;
        app.search.open = true;
        let area = Rect::new(0, 0, 80, 24);
        let find = editor_geometry(&LayoutSnapshot::for_app(area, &app, 1));
        assert!(find.3 > 0, "{find:?}");
        app.modal = Some(crate::app::Modal::GoTo(String::new()));
        let go_to = editor_geometry(&LayoutSnapshot::for_app(area, &app, 1));
        assert_eq!((go_to.0, go_to.1, go_to.3), (find.0, find.1, find.3));
        app.modal = None;
        app.search.open = false;
        app.search.minimized = true;
        let bar = editor_geometry(&LayoutSnapshot::for_app(area, &app, 1));
        app.modal = Some(crate::app::Modal::GoTo(String::new()));
        let go_to = editor_geometry(&LayoutSnapshot::for_app(area, &app, 1));
        assert_eq!((go_to.0, go_to.1), (bar.0, bar.1));
    }

    /// A sequence stops at the first rejected or quitting step, so a batch
    /// close never guards the next tab after the previous removal was refused.
    #[test]
    fn sequence_stops_at_the_first_rejected_or_quitting_step() {
        for (outcomes, applied, quit) in [
            (vec![Applied::Continue, Applied::Continue], 2, false),
            (vec![Applied::Rejected, Applied::Continue], 1, false),
            (vec![Applied::Continue, Applied::Rejected], 2, false),
            (vec![Applied::Quit, Applied::Continue], 1, true),
        ] {
            let mut steps = outcomes.into_iter();
            let mut count = 0;
            let result = apply_sequence(vec![Intent::DismissSearch, Intent::DismissSearch], |_| {
                count += 1;
                Ok(steps.next().unwrap())
            })
            .unwrap();
            assert_eq!((count, result), (applied, quit));
        }
    }

    /// A busy editor that refuses a batch's removal never receives the next
    /// tab's guard, so no guard is expected and the batch is dropped. The status
    /// row names the tab that another window keeps, and the alert the refusal.
    #[test]
    fn refused_batch_removal_does_not_guard_the_next_tab() {
        use crate::app::{
            Modal,
            groups::tests::{from_menu, session},
        };
        use crate::editor::{Event, TabId};
        crate::provide_descriptor_headroom();
        let root = tempfile::tempdir().unwrap();
        let store = crate::recovery::Store::open(crate::recovery::Options {
            root: root.path().join("state"),
            reserve_bytes: 0,
            ..Default::default()
        })
        .unwrap();
        let mut editor = Editor::new(
            root.path().to_owned(),
            crate::stream::Startup::default(),
            store,
            None,
            None,
            WorkingFolder::default(),
        )
        .unwrap();
        let mut host = Fake::new(Vec::new());
        let mut app = session("a b c d", "a");
        from_menu(&mut app, Command::CloseTabsToRight);
        let answer = |app: &mut AppState, tab| {
            app.expect_guard_for(tab, After::Close(TabId(tab)));
            app.event(Event::Guard(tab, After::Close(TabId(tab)), false))
        };
        answer(&mut app, 2);
        app.event(Event::RemoveKept {
            tab: TabId(2),
            name: "b".into(),
            reason: "why".into(),
        });
        let batch = answer(&mut app, 3).unwrap();
        assert!(matches!(&batch, Intent::Sequence(steps) if steps.len() == 2));
        editor.set_queue_full(true);
        assert!(!effect(batch, &mut host, &mut app, Some(&mut editor), None).unwrap());
        assert_eq!(app.editor_rejections, 1, "the guard step was not attempted");
        assert!(app.tab_close.is_none());
        assert!(matches!(&app.modal, Some(Modal::Details(text, None)) if text.starts_with("Busy")));
        assert_eq!(
            app.status.text(),
            "Another window keeps b open. Save or close it in that window."
        );
        editor.set_queue_full(false);
        editor.shutdown().unwrap().join().unwrap();
    }

    /// An editor without files, whose recovery state is under `root`.
    fn empty_editor(root: &std::path::Path) -> Editor {
        let store = crate::recovery::Store::open(crate::recovery::Options {
            root: root.join("state"),
            reserve_bytes: 0,
            ..Default::default()
        })
        .unwrap();
        Editor::new(
            root.to_owned(),
            crate::stream::Startup::default(),
            store,
            None,
            None,
            WorkingFolder::default(),
        )
        .unwrap()
    }

    /// A create or rename the busy editor refuses is answered to the panel
    /// as a failed request. Without an answer the panel would wait for one
    /// forever: the name field frozen, Escape ignored in it, and every
    /// later New, Rename, Delete and context menu refused.
    #[test]
    fn a_refused_folder_entry_request_is_answered_to_the_panel() {
        use crossterm::event::{KeyCode, KeyEvent};
        crate::provide_descriptor_headroom();
        let root = tempfile::tempdir().unwrap();
        let mut editor = empty_editor(root.path());
        let mut host = Fake::new(Vec::new());
        let folder = root.path().join("project");
        std::fs::create_dir(&folder).unwrap();
        let mut app = AppState::new();
        app.screen.session = Some(crate::editor::shared::SessionRow {
            id: crate::recovery::Id::fresh().unwrap(),
            membership: 1,
            label: "project".into(),
            name: Some("project".into()),
            default: false,
            folder: Some(folder),
            folder_error: None,
            server: None,
            waits: false,
            kept: 0,
            panel: Some(Default::default()),
        });
        app.folder_tick(Duration::ZERO);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
        app.sync_layout(&layout);
        let key = |app: &mut AppState, code| {
            app.input(Input::Key(KeyEvent::new(code, KeyModifiers::NONE)), &layout)
        };
        app.input(Input::Command(Command::NewFolderFile), &layout);
        for ch in "new.txt".chars() {
            key(&mut app, KeyCode::Char(ch));
        }
        let request = key(&mut app, KeyCode::Enter).expect("a create request");
        assert!(matches!(request, Intent::Editor(Action::FolderEntry(_))));

        editor.set_queue_full(true);
        assert!(!effect(request, &mut host, &mut app, Some(&mut editor), None).unwrap());
        assert_eq!(app.editor_rejections, 1);
        assert!(app.modal.is_none(), "no alert over the field");
        let edit = app.folder.as_ref().unwrap().edit.as_ref().unwrap();
        assert_eq!(
            edit.error.as_deref(),
            Some("Busy: input rejected; retry when ready")
        );
        assert_eq!(app.status.severity, Severity::Warning);
        // The field is the user's again: Enter asks once more.
        editor.set_queue_full(false);
        let again = key(&mut app, KeyCode::Enter);
        assert!(matches!(
            again,
            Some(Intent::Editor(Action::FolderEntry(_)))
        ));
        editor.shutdown().unwrap().join().unwrap();
    }

    /// An app that shows a session with one tab.
    fn app_with_a_tab() -> AppState {
        use crate::editor::{TabId, TabSummary};
        let mut app = AppState::new();
        app.screen.session = Some(crate::editor::shared::SessionRow {
            id: crate::recovery::Id::fresh().unwrap(),
            membership: 1,
            label: "project".into(),
            name: Some("project".into()),
            default: false,
            folder: None,
            folder_error: None,
            server: None,
            waits: false,
            kept: 0,
            panel: None,
        });
        app.screen.tab = Some(TabId(1));
        app.screen.tabs = [TabSummary {
            shared: true,
            ..TabSummary::sample(TabId(1), "t.txt")
        }]
        .into();
        app
    }

    /// Lay the window out and give it one input.
    fn input(app: &mut AppState, input: Input) -> Option<Intent> {
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), app, 1);
        app.sync_layout(&layout);
        app.input(input, &layout)
    }

    /// A pin the busy editor refuses is reported in the status row. The Tabs
    /// pane stays open with its checks, and the button works again.
    #[test]
    fn a_refused_pin_keeps_the_tabs_pane() {
        use crate::app::{Modal, tabs::Button};
        use crate::ui::Control;
        crate::provide_descriptor_headroom();
        let root = tempfile::tempdir().unwrap();
        let mut editor = empty_editor(root.path());
        let mut host = Fake::new(Vec::new());
        let mut app = app_with_a_tab();
        app.open_tabs();
        input(&mut app, Input::Text(" ".into()));
        for busy in [true, false] {
            app.focus = Some(Control::TabsButton(Button::Pin));
            let request = input(&mut app, Input::Command(Command::Activate));
            let request = request.expect("a placement request");
            editor.set_queue_full(busy);
            assert!(!effect(request, &mut host, &mut app, Some(&mut editor), None).unwrap());
            assert_eq!(app.pending, !busy);
            let Some(Modal::Tabs(pane)) = &app.modal else {
                panic!("{:?}", app.modal);
            };
            assert_eq!(pane.checked_count(), 1);
            if busy {
                let screen = app.screen.clone();
                app.update(screen, false);
                let message = "Busy: input rejected; retry when ready";
                assert_eq!(app.status, StatusMessage::new(Severity::Warning, message));
            }
        }
        editor.shutdown().unwrap().join().unwrap();
    }

    /// A context menu over the editor leaves the document as it is, so its view
    /// stays valid and keeps its colors. What covers the document, or gives it
    /// another size, does not.
    #[test]
    fn a_context_menu_does_not_lay_the_document_out_again() {
        let area = Rect::new(0, 0, 80, 24);
        let mut app = crate::app::groups::tests::session("x y z", "z");
        let mut layout = LayoutSnapshot::for_app(area, &app, 1);
        app.sync_layout(&layout);
        let mut run = |app: &mut AppState, command, area| {
            let before = (layout.generation, layout.document_generation);
            app.input(Input::Command(command), &layout);
            reconcile_layout(area, app, &mut layout);
            assert_ne!(layout.generation, before.0, "{command:?}");
            layout.document_generation == before.1
        };
        assert!(run(&mut app, Command::TabContextMenu, area));
        assert!(run(&mut app, Command::Cancel, area));
        assert!(!run(&mut app, Command::Tabs, area));
        app.focus = Some(crate::ui::Control::TabList);
        assert!(run(&mut app, Command::TabContextMenu, area));
        assert!(run(&mut app, Command::Cancel, area));
        assert!(!run(&mut app, Command::Cancel, area));
        let narrow = Rect::new(0, 0, 60, 24);
        assert!(!run(&mut app, Command::TabContextMenu, narrow));
    }

    /// A context menu's action that the busy editor refuses is reported, and
    /// the menu's opener is there again with the menu's row highlighted.
    #[test]
    fn a_refused_menu_action_returns_to_the_opener() {
        use crate::app::{
            Modal,
            tab_menu::{Item, tests::open_for},
            tabs::{
                Button, Row,
                tests::{current, row},
            },
        };
        use crate::ui::Control;
        crate::provide_descriptor_headroom();
        let root = tempfile::tempdir().unwrap();
        let mut editor = empty_editor(root.path());
        editor.set_queue_full(true);
        let mut host = Fake::new(Vec::new());
        for in_pane in [false, true] {
            for item in [
                Item::Button(Button::Pin),
                Item::Button(Button::Close),
                Item::CloseToRight,
            ] {
                let mut app = crate::app::groups::tests::session("x y z", "z");
                open_for(&mut app, "x", in_pane);
                let from: Row = row(&app, "x");
                app.focus = Some(Control::TabMenuItem(item));
                let request = input(&mut app, Input::Command(Command::Activate));
                let request = request.expect("a request to the editor");
                assert!(!effect(request, &mut host, &mut app, Some(&mut editor), None).unwrap());
                let message = "Busy: input rejected; retry when ready";
                assert!(app.tab_close.is_none());
                // The pane says so in the status row for a change it made.
                if in_pane && item == Item::Button(Button::Pin) {
                    assert_eq!(app.status.text(), message);
                } else {
                    let Some(Modal::Details(text, _)) = &app.modal else {
                        panic!("{item:?}: {:?}", app.modal);
                    };
                    assert!(text.contains(message), "{text}");
                    assert!(input(&mut app, Input::Command(Command::Cancel)).is_none());
                }
                if in_pane {
                    assert_eq!(current(&app), Some(from), "{item:?}");
                    assert_eq!(app.focus, Some(Control::TabList), "{item:?}");
                } else {
                    assert!(app.modal.is_none(), "{:?}", app.modal);
                }
            }
        }
        editor.set_queue_full(false);
        editor.shutdown().unwrap().join().unwrap();
    }

    /// A group move the busy editor refuses is answered to the list of
    /// sessions, which stays open with its choice.
    #[test]
    fn a_refused_group_move_keeps_the_session_list() {
        use crate::app::{Modal, tabs::Button};
        use crate::recovery::catalog::groups::Placement;
        use crate::ui::Control;
        crate::provide_descriptor_headroom();
        let root = tempfile::tempdir().unwrap();
        let mut editor = empty_editor(root.path());
        let mut host = Fake::new(Vec::new());
        let mut app = app_with_a_tab();
        let group = crate::editor::GroupSummary {
            id: crate::recovery::Id::fresh().unwrap(),
            name: "Docs".into(),
            color: 0,
            tabs: 1,
            collapsed: false,
        };
        let mut tab = app.screen.tabs[0].clone();
        tab.placement = Placement::Group(group.id);
        app.screen.tabs = [tab].into();
        app.screen.groups = [group].into();
        app.open_tabs();
        let up = Command::Move(crate::command::Movement::Up, false);
        input(&mut app, Input::Command(up));
        app.focus = Some(Control::TabsButton(Button::Move));
        input(&mut app, Input::Command(Command::Activate)).expect("a list of sessions");
        let mut target = app.screen.session.clone().unwrap();
        target.id = crate::recovery::Id::fresh().unwrap();
        app.event(crate::editor::Event::Sessions([target].into(), None));

        for busy in [true, false] {
            app.focus = Some(Control::MoveHere);
            let request = input(&mut app, Input::Command(Command::Activate));
            let request = request.expect("a move");
            assert!(matches!(
                &request,
                Intent::Editor(Action::MoveTabs(request)) if request.group.is_some()
            ));
            editor.set_queue_full(busy);
            assert!(!effect(request, &mut host, &mut app, Some(&mut editor), None).unwrap());
            let Some(Modal::Sessions(dialog)) = &app.modal else {
                panic!("{:?}", app.modal);
            };
            let message = "Busy: input rejected; retry when ready";
            assert_eq!(dialog.error.as_deref(), busy.then_some(message));
            assert_eq!(dialog.pending.is_some(), !busy);
        }
        editor.shutdown().unwrap().join().unwrap();
    }

    /// An Add the busy editor refuses is answered to the group chooser, which
    /// stays open with its choice instead of waiting forever.
    #[test]
    fn a_refused_group_change_is_answered_to_the_chooser() {
        use crate::app::Modal;
        use crate::editor::shared::PlacementRequest;
        use crossterm::event::{KeyCode, KeyEvent};
        crate::provide_descriptor_headroom();
        let root = tempfile::tempdir().unwrap();
        let mut editor = empty_editor(root.path());
        let mut host = Fake::new(Vec::new());
        let mut app = app_with_a_tab();
        let enter = || Input::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        input(&mut app, Input::Command(Command::AddTabToGroup));
        input(&mut app, Input::Text("Docs".into()));
        let request = input(&mut app, enter()).expect("a placement request");

        editor.set_queue_full(true);
        assert!(!effect(request, &mut host, &mut app, Some(&mut editor), None).unwrap());
        assert_eq!(app.editor_rejections, 1);
        assert!(matches!(app.modal, Some(Modal::GroupChooser(_))));
        assert_eq!(
            app.field_error.as_deref(),
            Some("Busy: input rejected; retry when ready")
        );
        // The choice is still there: Enter asks once more.
        editor.set_queue_full(false);
        assert!(matches!(
            input(&mut app, enter()),
            Some(Intent::Editor(Action::Placement(PlacementRequest::Place {
                gate: Some(_),
                ..
            })))
        ));
        editor.shutdown().unwrap().join().unwrap();
    }

    /// The strip's heading switch is tied to the sequence the editor
    /// accepted, so its position survives screens sent before the editor
    /// handles it; any other switch forgets the position.
    #[test]
    fn submitted_tab_switches_reach_the_strip() {
        use crate::editor::TabId;
        crate::provide_descriptor_headroom();
        let root = tempfile::tempdir().unwrap();
        let mut editor = empty_editor(root.path());
        let mut host = Fake::new(Vec::new());
        let mut app = AppState::new();
        app.screen.tabs = [1, 2]
            .map(|id| crate::editor::TabSummary::sample(TabId(id), "t.txt"))
            .into();
        app.pin_strip_switch(TabId(1), TabId(2));
        let switch = Intent::Editor(Action::Switch(TabId(2)));
        assert!(!effect(switch, &mut host, &mut app, Some(&mut editor), None).unwrap());
        // A screen sent before the editor handles the switch keeps the strip.
        let mut screen = app.screen.clone();
        screen.acknowledged = editor.sequence() - 1;
        app.update(screen, true);
        let first = app.strip_first().map(|start| start.first);
        assert_eq!(first, Some(crate::ui::StripAnchor::Tab(TabId(2))));
        // Any other switch request forgets it.
        let cycle = Intent::Editor(Action::CycleTab(true));
        assert!(!effect(cycle, &mut host, &mut app, Some(&mut editor), None).unwrap());
        assert_eq!(app.strip_first(), None);
        editor.shutdown().unwrap().join().unwrap();
    }

    /// After a group is toggled the user can type on, unless that shows
    /// another tab, for which typing has to wait.
    #[test]
    fn typing_is_ignored_only_during_a_toggle_that_switches() {
        use crate::{
            editor::{GroupSummary, TabId, TabSummary},
            recovery::{Id, catalog::Placement},
        };
        crate::provide_descriptor_headroom();
        let root = tempfile::tempdir().unwrap();
        let mut editor = empty_editor(root.path());
        let mut host = Fake::new(Vec::new());
        let mut app = AppState::new();
        let [session, id] = [(); 2].map(|()| Id::fresh().unwrap());
        app.screen.groups = [GroupSummary {
            id,
            name: "Docs".into(),
            color: 0,
            tabs: 1,
            collapsed: false,
        }]
        .into();
        app.screen.tabs = [(1, Placement::Group(id)), (2, Placement::Ungrouped)]
            .map(|(tab, placement)| TabSummary {
                placement,
                ..TabSummary::sample(TabId(tab), "t.txt")
            })
            .into();
        for (shown, collapsed, switches) in [
            (Some(1), true, true),
            (Some(2), true, false),
            (Some(2), false, false),
            (None, true, false),
            (None, false, true),
        ] {
            app.screen.tab = shown.map(TabId);
            app.switching = None;
            let toggle = Action::CollapseGroup {
                session,
                id,
                collapsed,
            };
            // The shown tab may change, so a paste on its way is dropped.
            assert!(toggle.invalidates_clipboard_target());
            let toggle = Intent::Editor(toggle);
            assert!(!effect(toggle, &mut host, &mut app, Some(&mut editor), None).unwrap());
            assert_eq!(app.switching.is_some(), switches, "{shown:?} {collapsed}");
        }
        // While another tab is on its way, the window cannot tell.
        app.screen.tab = Some(TabId(2));
        app.switching = Some(1);
        assert!(app.toggle_switches(id, true));
        editor.shutdown().unwrap().join().unwrap();
    }

    /// Settings and suspension can overtake a Copy held inside a real storage read.
    #[test]
    fn held_copy_respects_settings_and_suspension_at_delivery() {
        crate::provide_descriptor_headroom();
        use crate::document::{FaultInjector, IoPoint, OpenOptions};
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        };

        #[derive(Debug)]
        struct HoldRead {
            armed: AtomicBool,
            entered: mpsc::SyncSender<()>,
            release: Mutex<mpsc::Receiver<()>>,
        }
        impl FaultInjector for HoldRead {
            fn check(&self, point: IoPoint) -> io::Result<()> {
                if point == IoPoint::Read && self.armed.swap(false, Ordering::AcqRel) {
                    self.entered.send(()).unwrap();
                    self.release
                        .lock()
                        .unwrap()
                        .recv_timeout(crate::test_support::timeout())
                        .map_err(io::Error::other)?;
                }
                Ok(())
            }
        }
        let acknowledged = |editor: &Editor| {
            let deadline = crate::test_support::deadline();
            let mut last = None;
            loop {
                if let Some(screen) = editor.screen() {
                    if screen.acknowledged == editor.sequence() {
                        return screen;
                    }
                    last = Some((screen.acknowledged, screen.message));
                }
                assert!(
                    Instant::now() < deadline,
                    "worker did not acknowledge command {}, last {last:?}, stopped {}, events {:?}",
                    editor.sequence(),
                    editor.failed(),
                    editor.events.try_iter().collect::<Vec<_>>()
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        for (enabled, suspending) in [(false, false), (true, false), (true, true)] {
            let root = tempfile::tempdir().unwrap();
            let (entered, reached) = mpsc::sync_channel(1);
            let (release, held) = mpsc::sync_channel(1);
            let gate = Arc::new(HoldRead {
                armed: AtomicBool::new(false),
                entered,
                release: Mutex::new(held),
            });
            let store = crate::recovery::Store::open(crate::recovery::Options {
                root: root.path().join("state"),
                reserve_bytes: 0,
                ..Default::default()
            })
            .unwrap();
            let mut editor = Editor::with_options(
                root.path().to_owned(),
                crate::stream::Startup::default(),
                store,
                None,
                None,
                OpenOptions {
                    faults: Some(gate.clone()),
                    ..Default::default()
                },
                WorkingFolder::default(),
            )
            .unwrap();
            let mut app = AppState::new();
            app.config_location = crate::settings::Location::isolated(root.path().to_owned());
            let apply = |app: &mut AppState, editor: &mut Editor, enabled| {
                std::fs::write(
                    root.path().join("config.toml"),
                    format!("[clipboard]\ncopy_to_system = {enabled}\n"),
                )
                .unwrap();
                let previous = app.settings_generation;
                app.settings.reload();
                let deadline = crate::test_support::deadline();
                while app.settings_generation == previous {
                    app.poll_settings(Some(editor));
                    assert!(Instant::now() < deadline, "settings did not apply");
                    std::thread::yield_now();
                }
            };
            apply(&mut app, &mut editor, enabled);
            assert!(editor.submit(Action::New));
            acknowledged(&editor);
            assert!(editor.submit(Action::Insert("held copy text".into())));
            assert!(editor.submit(Action::Command(Command::SelectAll)));
            app.update(acknowledged(&editor), false);
            let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), &app, 1);
            let Some(Intent::Editor(copy)) = app.input(Input::Command(Command::Copy), &layout)
            else {
                panic!("Copy did not dispatch");
            };
            gate.armed.store(true, Ordering::Release);
            assert!(editor.submit(copy));
            reached
                .recv_timeout(crate::test_support::timeout())
                .unwrap();
            // The test retains status, not a rendered frame, so release the view's
            // slot in this editor's two-layout budget.
            app.screen.view = None;
            let mut host = Fake::new(Vec::new());
            if suspending {
                suspend(&mut host, &mut app, Some(&editor)).unwrap();
                app.update(app.screen.clone(), false);
                let unavailable = "Suspension unavailable in this session";
                assert_eq!(
                    app.status,
                    StatusMessage::new(Severity::Warning, unavailable)
                );
            } else {
                if enabled {
                    apply(&mut app, &mut editor, false);
                }
                apply(&mut app, &mut editor, true);
            }
            release.send(()).unwrap();
            let copied = acknowledged(&editor);
            let transfer = editor.take_clipboard(copied.acknowledged);
            app.update(copied, false);
            if enabled {
                assert_eq!(
                    deliver_clipboard(&mut host, &mut app, transfer.unwrap()),
                    ClipboardWrite::Unavailable
                );
            } else {
                assert!(
                    transfer.is_none(),
                    "enabling revived an internal-only command"
                );
            }
            assert!(host.clipboard_frames.is_empty());
            app.screen.view = None;
            assert!(editor.submit(Action::Insert(String::new())));
            assert!(editor.submit(Action::Command(Command::Paste)));
            acknowledged(&editor);
            let destination = root.path().join("round-trip.txt");
            assert!(editor.submit(Action::Save(Some(destination.clone()))));
            let deadline = crate::test_support::deadline();
            while !std::fs::read_to_string(&destination).is_ok_and(|text| text == "held copy text")
            {
                assert!(
                    Instant::now() < deadline,
                    "internal copy did not survive revocation"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            editor.shutdown().unwrap().join().unwrap();
        }
    }

    /// A later successful internal copy retires a frame before its first byte.
    #[test]
    fn newer_oversized_copy_revokes_taken_transfer() {
        crate::provide_descriptor_headroom();
        let root = tempfile::tempdir().unwrap();
        let store = crate::recovery::Store::open(crate::recovery::Options {
            root: root.path().join("state"),
            reserve_bytes: 0,
            ..Default::default()
        })
        .unwrap();
        let mut editor = Editor::new(
            root.path().to_owned(),
            crate::stream::Startup::default(),
            store,
            None,
            None,
            WorkingFolder::default(),
        )
        .unwrap();
        let ack = |editor: &Editor| {
            let deadline = crate::test_support::deadline();
            let mut last = None;
            loop {
                if let Some(screen) = editor.screen() {
                    if screen.acknowledged == editor.sequence() {
                        return screen;
                    }
                    last = Some((screen.acknowledged, screen.message));
                }
                assert!(
                    Instant::now() < deadline,
                    "worker did not acknowledge command {}, last {last:?}, stopped {}, events {:?}",
                    editor.sequence(),
                    editor.failed(),
                    editor.events.try_iter().collect::<Vec<_>>()
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let mut host = Fake::new(Vec::new());
        let mut app = AppState::new();
        app.settings.applied.values.clipboard_override =
            Some(crate::settings::ClipboardMode::Automatic);
        let epoch = app.system_clipboard_epoch();

        assert!(editor.submit(Action::New));
        ack(&editor);
        assert!(editor.submit(Action::Insert("old".into())));
        assert!(editor.submit(Action::Command(Command::SelectAll)));
        assert!(editor.submit(Action::Clipboard {
            cut: false,
            system: epoch
        }));
        let old_screen = ack(&editor);
        let old = editor.take_clipboard(old_screen.acknowledged).unwrap();
        app.update(old_screen, false);
        app.screen.view = None;

        // An unsuccessful nonblocking attempt does not reserve output authority.
        let first = old.admit::<usize>(|| Err(io::ErrorKind::WouldBlock.into()));
        assert_eq!(first.unwrap_err().kind(), io::ErrorKind::WouldBlock);

        // The worker can finish these during a readiness wait before the first
        // nonblocking tty write. No copy has reached the fake tty yet.
        let mut settings = crate::settings::Values::default();
        settings.set(crate::settings::Scalar::RemoteCopyLimit, Some(8));
        settings.remote_copy_unit = Some(crate::settings::ClipboardUnit::Kb);
        assert!(editor.submit(Action::ApplySettings(settings, Default::default(), 1)));
        assert!(editor.submit(Action::Insert("n".repeat(8193))));
        assert!(editor.submit(Action::Command(Command::SelectAll)));
        assert!(editor.submit(Action::Clipboard {
            cut: false,
            system: epoch
        }));
        let new_screen = ack(&editor);
        assert!(new_screen.message.contains("Over 8 KB limit"));
        assert!(editor.take_clipboard(new_screen.acknowledged).is_none());

        assert_eq!(
            deliver_clipboard(&mut host, &mut app, old),
            ClipboardWrite::Unavailable
        );
        assert!(host.clipboard_frames.is_empty());
    }

    /// D5: a copy the terminal did not keep up with is reported as failed,
    /// with the text kept for Paste in ede.
    #[test]
    fn a_cancelled_terminal_copy_is_reported() {
        for (cut, retained) in [
            (false, crate::editor::COPIED_INTERNALLY),
            (true, crate::editor::CUT_INTERNALLY),
        ] {
            let mut host = Fake::new(Vec::new());
            host.clipboard_outcome = Some(ClipboardWrite::Cancelled);
            let mut app = AppState::new();
            app.settings.applied.values.clipboard_override =
                Some(crate::settings::ClipboardMode::Automatic);
            let mut copied = app.screen.clone();
            copied.message = retained.into();
            copied.acknowledged = 12;
            copied.clipboard_sequence = Some(11);
            app.update(copied, false);
            let transfer = ClipboardTransfer {
                epoch: app.system_clipboard_epoch().unwrap(),
                cut,
                sequence: 11,
                spool: test_spool(b"test frame"),
                settings: crate::settings::Values::default(),
                generation: 0,
                authority: std::sync::Arc::default(),
            };
            assert_eq!(
                deliver_clipboard(&mut host, &mut app, transfer),
                ClipboardWrite::Cancelled
            );
            assert_eq!(
                app.status.text(),
                format!("{retained} | Terminal copy failed: terminal not keeping up")
            );
        }
    }

    /// A size acknowledgement can coalesce away the older copy acknowledgement.
    #[test]
    fn clipboard_feedback_survives_newer_layout_ack() {
        let mut host = Fake::new(Vec::new());
        let mut app = AppState::new();
        app.settings.applied.values.clipboard_override =
            Some(crate::settings::ClipboardMode::Automatic);
        let mut copied = app.screen.clone();
        copied.message = crate::editor::COPIED_INTERNALLY.into();
        copied.acknowledged = 12;
        copied.clipboard_sequence = Some(11);
        app.update(copied, false);
        let transfer = ClipboardTransfer {
            epoch: app.system_clipboard_epoch().unwrap(),
            cut: false,
            sequence: 11,
            spool: test_spool(b"test frame"),
            settings: crate::settings::Values::default(),
            generation: 0,
            authority: std::sync::Arc::default(),
        };
        assert_eq!(
            deliver_clipboard(&mut host, &mut app, transfer),
            ClipboardWrite::Sent
        );
        assert_eq!(host.clipboard_frames, [b"test frame".to_vec()]);
        assert_eq!(app.status.text(), "Terminal copy sent | unconfirmed");
        let mut resized = app.screen.clone();
        resized.acknowledged += 1;
        app.update(resized.clone(), false);
        assert_eq!(app.status.text(), "Terminal copy sent | unconfirmed");
        resized.clipboard_sequence = Some(12);
        app.update(resized, false);
        app.report_clipboard(11, "Terminal copy sent | unconfirmed");
        assert_eq!(app.status.text(), crate::editor::COPIED_INTERNALLY);
    }

    /// A prepared write overtaken by disable/re-enable cannot enter terminal output.
    #[test]
    fn clipboard_delivery_skips_a_revoked_write() {
        let mut host = Fake::new(Vec::new());
        let mut app = AppState::new();
        let mut copied = app.screen.clone();
        copied.message = crate::editor::COPIED_INTERNALLY.into();
        copied.clipboard_sequence = Some(0);
        app.update(copied.clone(), false);
        app.settings.applied.values.clipboard_override =
            Some(crate::settings::ClipboardMode::Automatic);
        let epoch = app.system_clipboard_epoch().unwrap();
        let transfer = ClipboardTransfer {
            epoch,
            cut: false,
            sequence: 0,
            spool: test_spool(b"pending"),
            settings: crate::settings::Values::default(),
            generation: 0,
            authority: std::sync::Arc::default(),
        };
        app.settings.applied.values.clipboard_override =
            Some(crate::settings::ClipboardMode::Internal);
        app.revoke_clipboard();
        app.settings.applied.values.clipboard_override =
            Some(crate::settings::ClipboardMode::Automatic);
        assert_eq!(
            deliver_clipboard(&mut host, &mut app, transfer),
            ClipboardWrite::Unavailable
        );
        assert!(
            host.clipboard_frames.is_empty(),
            "revoked clipboard request reached terminal output"
        );
        assert!(app.status.text().contains("system revoked"));
        let transfer = ClipboardTransfer {
            epoch: app.system_clipboard_epoch().unwrap(),
            cut: false,
            sequence: 0,
            spool: test_spool(b"new"),
            settings: crate::settings::Values::default(),
            generation: 0,
            authority: std::sync::Arc::default(),
        };
        assert_eq!(
            deliver_clipboard(&mut host, &mut app, transfer),
            ClipboardWrite::Sent
        );
        assert_eq!(host.clipboard_frames, [b"new".to_vec()]);
        app.update(app.screen.clone(), false);
        assert!(app.reports_clipboard());
        let mut saved = app.screen.clone();
        saved.message = "Saved newer file state".into();
        app.update(saved, false);
        assert_eq!(app.status.text(), "Saved newer file state");
        assert!(!app.reports_clipboard());

        app.update(copied, false);
        app.show_notice(StatusMessage::new(
            Severity::Info,
            "Saved before clipboard delivery",
        ));
        let transfer = ClipboardTransfer {
            epoch: app.system_clipboard_epoch().unwrap(),
            cut: false,
            sequence: 0,
            spool: test_spool(b"still delivered"),
            settings: crate::settings::Values::default(),
            generation: 0,
            authority: std::sync::Arc::default(),
        };
        assert_eq!(
            deliver_clipboard(&mut host, &mut app, transfer),
            ClipboardWrite::Sent
        );
        assert_eq!(app.status.text(), "Saved before clipboard delivery");
    }

    /// Deferred field submission must replace dialog geometry/focus before the next key.
    #[test]
    fn deferred_path_submission_reconciles_focus_and_geometry() {
        use crate::{
            editor::{Event, TabId},
            picker,
            spool::Spool,
            ui::Control,
        };
        use std::sync::Arc;
        let area = Rect::new(0, 0, 80, 24);
        let mut app = AppState::new();
        app.screen.loading = false;
        app.screen.tab = Some(TabId(1));
        app.screen.document = Some(crate::document::DocumentId(1));
        let mut layout = LayoutSnapshot::for_app(area, &app, 1);
        assert!(matches!(
            app.input(Input::Command(Command::SaveAs), &layout),
            Some(Intent::Picker(_))
        ));
        reconcile_layout(area, &mut app, &mut layout);
        let mut spool = Spool::temporary();
        spool.append(b"destination").unwrap();
        let Some(Intent::Editor(Action::FieldPaste(_, generation))) =
            app.input(Input::Paste(Arc::new(spool)), &layout)
        else {
            panic!("expected a field paste");
        };
        app.input(Input::Command(Command::Newline), &layout);
        app.event(Event::FieldPaste(generation, Ok("destination".into())));
        reconcile_layout(area, &mut app, &mut layout);
        let Some(Intent::Picker(request)) = app.tick(Duration::ZERO, &layout) else {
            panic!("expected worker submission");
        };
        let path = std::path::PathBuf::from("/tmp/destination");
        app.picker_reply(picker::Reply {
            generation: request.generation,
            result: Ok(picker::Outcome::File(path.clone())),
        });
        assert!(matches!(
            app.tick(Duration::ZERO, &layout),
            Some(Intent::Editor(Action::ForTab(TabId(1), action)))
                if matches!(action.as_ref(), Action::Save(Some(target)) if *target == path)
        ));
        reconcile_layout(area, &mut app, &mut layout);
        assert_eq!(layout.signature, LayoutSnapshot::signature(&app));
        assert!(layout.overlay.is_none());
        assert_eq!(app.focus, Some(Control::Content));
        assert!(
            matches!(app.input(Input::Text("x".into()), &layout), Some(Intent::Editor(Action::Insert(text))) if text == "x")
        );
    }

    /// A scratch badge may appear during a click without moving Find's actions.
    #[test]
    fn search_button_click_survives_only_tab_label_changes() {
        use crate::{
            app::Modal,
            editor::{TabId, TabSummary},
            ui::Control,
        };
        use std::sync::Arc;
        let area = Rect::new(0, 0, 80, 24);
        for (change, activates) in [
            ("badge", true),
            ("tab", false),
            ("resize", false),
            ("search", false),
        ] {
            let mut app = AppState::new();
            app.screen.tab = Some(TabId(1));
            app.screen.tabs = Arc::from([TabSummary {
                scratch: true,
                ..TabSummary::sample(TabId(1), "Untitled 1")
            }]);
            app.search.open = true;
            app.search.replace = true;
            app.search.query.literal = "one".into();
            Arc::make_mut(&mut app.screen.search).rows.count = 1;
            let mut layout = LayoutSnapshot::for_app(area, &app, 1);
            let (column, row) = (0..area.height)
                .flat_map(|row| (0..area.width).map(move |x| (x, row)))
                .find(|&(x, y)| layout.hit(x, y) == Some(Control::Search(8)))
                .unwrap();
            let mouse = |kind| {
                Input::Pointer(MouseEvent {
                    kind,
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                })
            };
            let left = crossterm::event::MouseButton::Left;
            app.input(mouse(MouseEventKind::Down(left)), &layout);
            Arc::make_mut(&mut app.screen.tabs)[0].modified = true;
            if change == "tab" {
                app.screen.tab = Some(TabId(2));
            }
            if change == "search" {
                Arc::make_mut(&mut app.screen.search).rows.generation += 1;
            }
            let updated = if change == "resize" {
                Rect::new(0, 0, 80, 23)
            } else {
                area
            };
            reconcile_layout(updated, &mut app, &mut layout);
            if change != "resize" {
                assert_eq!(layout.hit(column, row), Some(Control::Search(8)));
            }
            app.input(mouse(MouseEventKind::Up(left)), &layout);
            assert_eq!(
                matches!(app.modal, Some(Modal::ReplaceAll(_))),
                activates,
                "{change}"
            );
        }
    }

    /// Startup finishing during a Settings click keeps the press only while nothing
    /// that gives the click its meaning changes (issue #37).
    #[test]
    fn settings_click_survives_only_background_startup_completion() {
        use crate::{app::settings_ui::Section, editor::TabId, ui::Control};
        use crossterm::event::MouseButton::Left;
        let area = Rect::new(0, 0, 80, 24);
        let target = Control::SettingsSection(Section::Clipboard);
        for (timing, selects) in [
            ("before", true),
            ("between", true),
            ("after", true),
            ("resize", false),
            ("tab", false),
            ("outside", false),
        ] {
            let mut app = AppState::new();
            app.screen.loading = timing != "before";
            app.settings.starting = false;
            let mut layout = LayoutSnapshot::for_app(area, &app, 1);
            app.input(Input::Command(Command::Settings), &layout);
            reconcile_layout(area, &mut app, &mut layout);
            let (column, row) = (0..area.height)
                .flat_map(|y| (0..area.width).map(move |x| (x, y)))
                .find(|&(x, y)| layout.hit(x, y) == Some(target))
                .unwrap();
            let mouse = |kind, column| {
                Input::Pointer(MouseEvent {
                    kind,
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                })
            };
            let finish = |app: &mut AppState, layout: &mut LayoutSnapshot, area| {
                let mut screen = app.screen.clone();
                screen.loading = false;
                if timing == "tab" {
                    screen.tab = Some(TabId(1));
                }
                app.update(screen, false);
                reconcile_layout(area, app, layout);
            };
            app.input(mouse(MouseEventKind::Down(Left), column), &layout);
            let pressed = layout.generation;
            if !matches!(timing, "before" | "after") {
                let updated = if timing == "resize" {
                    Rect::new(0, 0, 81, 24)
                } else {
                    area
                };
                finish(&mut app, &mut layout, updated);
                assert_ne!(layout.generation, pressed, "{timing}: layout changed");
                if timing != "outside" {
                    assert_eq!(layout.hit(column, row), Some(target), "{timing}");
                }
            }
            let release = if timing == "outside" { 0 } else { column };
            app.input(mouse(MouseEventKind::Up(Left), release), &layout);
            if timing == "after" {
                finish(&mut app, &mut layout, area);
            }
            let selected = app.settings_ui.as_ref().unwrap().section();
            assert_eq!(selected == Section::Clipboard, selects, "{timing}");
            if selects {
                assert_eq!(app.focus, Some(target), "{timing}");
            }
        }
    }

    /// While other tabs load, their labels change what the strip shows. That
    /// ends no selection in the text, no double-click there, and no click
    /// outside Find or a menu, also when the menu moves with its tab. Another
    /// active tab or size of the window ends them.
    #[test]
    fn a_press_outlives_the_loading_of_other_tabs() {
        use crate::{
            app::{Modal, tests::window_over},
            editor::{PointerGesture, TabId, TabSummary},
        };
        use crossterm::event::MouseButton::Left;
        use std::sync::Arc;
        for (change, survives) in [("loaded", true), ("tab", false), ("resize", false)] {
            for press in ["select", "leave the text", "double-click", "Find", "menu"] {
                let (mut app, mut layout) = window_over("aa bb\ncc");
                app.screen.tabs = Arc::from([
                    TabSummary {
                        loading: true,
                        ..TabSummary::sample(TabId(2), "b.txt")
                    },
                    TabSummary::sample(TabId(1), "a.txt"),
                ]);
                app.search.open = press == "Find";
                let area = layout.area;
                reconcile_layout(area, &mut app, &mut layout);
                if press == "menu" {
                    app.input(Input::Command(Command::TabContextMenu), &layout);
                    reconcile_layout(area, &mut app, &mut layout);
                }
                let send = |app: &mut AppState, layout: &_, kind, (column, row)| {
                    app.input(
                        Input::Pointer(MouseEvent {
                            kind,
                            column,
                            row,
                            modifiers: KeyModifiers::NONE,
                        }),
                        layout,
                    )
                };
                let (down, drag) = (MouseEventKind::Down(Left), MouseEventKind::Drag(Left));
                let up = MouseEventKind::Up(Left);
                let outside = matches!(press, "Find" | "menu");
                let at = (5, if outside { 20 } else { 2 });
                if press == "double-click" {
                    send(&mut app, &layout, down, at);
                    send(&mut app, &layout, up, at);
                }
                send(&mut app, &layout, down, at);
                if press == "leave the text" {
                    assert!(send(&mut app, &layout, drag, (5, 0)).is_some());
                }
                let before = layout.overlay;
                match change {
                    "loaded" => Arc::make_mut(&mut app.screen.tabs)[0].loading = false,
                    "tab" => app.screen.tab = Some(TabId(2)),
                    _ => {}
                }
                let size = if change == "resize" {
                    Rect::new(0, 0, 80, 25)
                } else {
                    area
                };
                reconcile_layout(size, &mut app, &mut layout);
                // Another label changes, which brings nothing back.
                Arc::make_mut(&mut app.screen.tabs)[0].label = "longer.txt".into();
                reconcile_layout(size, &mut app, &mut layout);
                let went_on = match press {
                    "Find" => {
                        matches!(send(&mut app, &layout, up, at), Some(Intent::DismissSearch))
                    }
                    "menu" => {
                        assert!(change != "loaded" || layout.overlay != before);
                        send(&mut app, &layout, up, at);
                        !matches!(app.modal, Some(Modal::TabMenu(_)))
                    }
                    "double-click" => matches!(
                        send(&mut app, &layout, up, at),
                        Some(Intent::Editor(Action::Hit {
                            gesture: PointerGesture::Select(..),
                            ..
                        }))
                    ),
                    _ => matches!(
                        send(&mut app, &layout, drag, (6, 2)),
                        Some(Intent::Editor(Action::Hit {
                            gesture: PointerGesture::Drag(_),
                            ..
                        }))
                    ),
                };
                assert_eq!(went_on, survives, "{press}, {change}");
            }
        }
    }

    /// A press that the terminal left out becomes known with its release. What
    /// came up under the pointer after the button went down is left alone, but
    /// not what was there before. The arrow at the end of the strip is the same
    /// one after each step.
    #[test]
    fn a_missed_press_spares_what_came_up_just_before() {
        use crate::{
            app::{Modal, tests::target_changed},
            editor::{TabId, TabSummary},
            ui::Control,
        };
        use crossterm::event::MouseButton::Left;
        use std::time::Instant;
        let area = Rect::new(0, 0, 80, 24);
        let tab = |n| TabSummary::sample(TabId(n), &format!("{n:02}.txt"));
        for change in ["none", "closed", "menu", "scrolled"] {
            for recent in [true, false] {
                let mut app = AppState::new();
                app.screen.loading = false;
                app.screen.document = Some(crate::document::DocumentId(1));
                app.screen.tab = Some(TabId(1));
                app.screen.tabs = (1..=12).map(tab).collect();
                let mut layout = LayoutSnapshot::for_app(area, &app, 1);
                let target = match change {
                    "none" | "closed" => Control::TabClose(TabId(3)),
                    "scrolled" => Control::TabStripNext,
                    _ => Control::Content,
                };
                let place = layout.target_area(target).unwrap();
                let at = (place.x, place.bottom() - 1);
                let mouse = |kind| MouseEvent {
                    kind,
                    column: at.0,
                    row: at.1,
                    modifiers: KeyModifiers::NONE,
                };
                // The click before it is all that tells where the pointer is.
                for kind in [MouseEventKind::Down(Left), MouseEventKind::Up(Left)] {
                    app.input(Input::Pointer(mouse(kind)), &layout);
                }
                match change {
                    "closed" => {
                        let tabs = app.screen.tabs.iter();
                        let others = tabs.filter(|tab| tab.id != TabId(3));
                        app.screen.tabs = others.cloned().collect();
                    }
                    "menu" => _ = app.input(Input::Command(Command::TabContextMenu), &layout),
                    _ => {}
                }
                reconcile_layout(area, &mut app, &mut layout);
                let changed = target_changed(&mut app);
                let other = !matches!(change, "none" | "scrolled");
                assert_eq!(changed.is_some(), other, "{change}");
                let changed = changed.unwrap_or_else(Instant::now);
                let pressed = match recent {
                    true => changed - Duration::from_millis(1),
                    false => changed,
                };
                let first = app.strip_first();
                let press = Input::MissedPress(mouse(MouseEventKind::Down(Left)), pressed);
                assert!(app.input(press, &layout).is_none());
                let release = Input::Pointer(mouse(MouseEventKind::Up(Left)));
                let intent = app.input(release, &layout);
                let acted = match change {
                    "menu" => !matches!(app.modal, Some(Modal::TabMenu(_))),
                    "scrolled" => app.strip_first() != first,
                    _ => intent.is_some(),
                };
                assert_eq!(acted, !(other && recent), "{change} {recent} {intent:?}");
            }
        }
    }

    /// A listing refresh during a Save click keeps the press; input or a moved target does not.
    #[test]
    fn save_click_survives_only_a_listing_refresh() {
        use crate::{app::Modal, editor::TabId, ui::Control};
        let area = Rect::new(0, 0, 40, 8);
        for (change, activates) in [
            ("listing", true),
            ("request", false),
            ("completion", false),
            ("row", false),
            ("resize", false),
        ] {
            let mut app = AppState::new();
            app.screen.loading = false;
            app.screen.tab = Some(TabId(1));
            app.screen.document = Some(crate::document::DocumentId(1));
            let mut layout = LayoutSnapshot::for_app(area, &app, 1);
            app.input(Input::Command(Command::SaveAs), &layout);
            reconcile_layout(area, &mut app, &mut layout);
            app.input(Input::Text("s1.txt".into()), &layout);
            reconcile_layout(area, &mut app, &mut layout);
            let (column, row) = (0..area.height)
                .flat_map(|row| (0..area.width).map(move |x| (x, row)))
                .find(|&(x, y)| layout.hit(x, y) == Some(Control::PickerOpen))
                .unwrap();
            let mouse = |kind| {
                Input::Pointer(MouseEvent {
                    kind,
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                })
            };
            let left = crossterm::event::MouseButton::Left;
            app.input(mouse(MouseEventKind::Down(left)), &layout);
            let Some(Modal::Open(dialog)) = &mut app.modal else {
                panic!("Save As is open");
            };
            // A lookup reply lists the directory: only the rows and highlight change.
            let directory = dialog.directory.clone();
            dialog.accept(
                crate::picker::Page::files(directory, &["a.txt", "b.txt"]),
                false,
            );
            dialog.highlight = 1;
            match change {
                "request" => dialog.generation = dialog.generation.wrapping_add(1),
                "completion" => dialog.field.text.push_str(".bak"),
                "row" => dialog.field_target = false,
                _ => {}
            }
            let updated = if change == "resize" {
                Rect::new(0, 0, 41, 8)
            } else {
                area
            };
            reconcile_layout(updated, &mut app, &mut layout);
            let released = app.input(mouse(MouseEventKind::Up(left)), &layout);
            // A kept press submits the field; a dropped one only focuses Save.
            assert_eq!(released.is_some(), activates, "{change}");
            if let Some(intent) = released {
                assert!(
                    matches!(
                        &intent,
                        Intent::Picker(request)
                            if matches!(request.operation, crate::picker::Operation::Inspect { .. })
                    ),
                    "{change}"
                );
            }
        }
    }

    /// Scripted runtime advances virtual time during polls; no sleeps or real terminal needed.
    struct Fake {
        now: Cell<Duration>,
        events: VecDeque<Input>,
        frames: Vec<(Duration, u64, Rect)>,
        /// The focus in the last frame.
        focus: Option<crate::ui::Control>,
        fail_draw: bool,
        keyboards: usize,
        clipboard_frames: Vec<Vec<u8>>,
        /// What the fake tty reports for a copy instead of taking it.
        clipboard_outcome: Option<ClipboardWrite>,
        terminate_at: Duration,
    }

    impl Fake {
        /// Set a finite input script; the final quit or virtual termination ends the loop.
        fn new(events: Vec<Input>) -> Self {
            Self {
                now: Cell::new(Duration::ZERO),
                events: events.into(),
                frames: Vec::new(),
                focus: None,
                fail_draw: false,
                keyboards: 0,
                clipboard_frames: Vec::new(),
                clipboard_outcome: None,
                terminate_at: Duration::from_millis(100),
            }
        }
    }

    /// Stage test bytes through the same disk-backed interface as the editor.
    fn test_spool(bytes: &[u8]) -> std::sync::Arc<crate::spool::Spool> {
        let mut spool = crate::spool::Spool::temporary();
        spool.append(bytes).unwrap();
        std::sync::Arc::new(spool)
    }

    impl Host for Fake {
        fn clipboard(&mut self, transfer: &ClipboardTransfer) -> ClipboardWrite {
            if let Some(outcome) = self.clipboard_outcome {
                return outcome;
            }
            match transfer.admit(|| {
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut transfer.spool.reader(), &mut bytes)?;
                self.clipboard_frames.push(bytes);
                Ok(())
            }) {
                Ok(_) => ClipboardWrite::Sent,
                Err(_) => ClipboardWrite::Unavailable,
            }
        }
        /// Read virtual monotonic time.
        fn now(&self) -> Duration {
            self.now.get()
        }
        /// Deliver queued input at 0.1 ms intervals, otherwise advance by the poll timeout.
        fn input(&mut self, timeout: Duration) -> io::Result<Option<Input>> {
            let event = self.events.pop_front();
            self.now.set(
                self.now.get()
                    + if event.is_some() {
                        Duration::from_micros(100)
                    } else {
                        timeout
                    },
            );
            Ok(event)
        }
        /// Save frame metadata or inject a backend write failure.
        fn draw(&mut self, app: &AppState, layout: &LayoutSnapshot) -> io::Result<()> {
            if self.fail_draw {
                return Err(io::Error::other("draw failed"));
            }
            self.focus = app.focus;
            self.frames
                .push((self.now(), layout.generation, layout.area));
            Ok(())
        }
        /// Starting dimensions for deterministic geometry.
        fn area(&self) -> io::Result<Rect> {
            Ok(Rect::new(0, 0, 80, 24))
        }
        /// Stop idle runs, also guarding against starvation during a flood.
        fn termination(&self) -> Option<u8> {
            (self.now() >= self.terminate_at).then_some(15)
        }
        /// No synthetic signals beyond virtual termination.
        fn suspend_requested(&self) -> bool {
            false
        }
        /// No continuation in the scheduler scenarios.
        fn continued(&self) -> bool {
            false
        }
        /// No actual process stopping in deterministic tests.
        fn suspend(&mut self) -> io::Result<bool> {
            Ok(false)
        }
        /// Observe capability acceptance without acquiring a real terminal mode.
        fn keyboard(&mut self) -> io::Result<()> {
            self.keyboards += 1;
            Ok(())
        }
        /// Nothing to clear on the fake renderer.
        fn clear(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// News that a frame has shown in the status row does not come back after a
    /// notice. News in a window too small for the row does, and news that came
    /// while a wait for a save had the row.
    #[test]
    fn only_a_visible_status_row_shows_news() {
        for (width, waiting, seen) in [(80, false, true), (39, false, false), (80, true, false)] {
            const NEWS: &str = "Scratch persistence failed: No space left";
            let mut host = Fake::new(vec![]);
            let mut app = AppState::new();
            let mut screen = app.screen.clone();
            screen.loading = false;
            screen.message = "Ready".into();
            app.update(screen.clone(), false);
            screen.message = NEWS.into();
            app.update(screen.clone(), false);
            if waiting {
                app.expect_guard_for(1, After::Quit);
            }
            let layout = LayoutSnapshot::new(Rect::new(0, 0, width, 24), false, 1);
            draw(&mut host, &mut app, &layout, &mut None, &mut None).unwrap();
            app.event(crate::editor::Event::Notice("Work was closed.".into()));
            screen.report_routine("Scratch checkpoint retained");
            app.update(screen, false);
            app.event(crate::editor::Event::GuardSaveStopped(1));
            assert_eq!(app.status.text(), "Work was closed.");
            app.input(Input::Text("x".into()), &layout);
            let next = if seen {
                "Scratch checkpoint retained"
            } else {
                NEWS
            };
            assert_eq!(app.status.text(), next, "{width} {waiting}");
        }
    }

    /// Export feedback waits for a usable footer, survives the worker's screens
    /// and stays until the next key.
    #[test]
    fn export_feedback_reaches_the_first_supported_frame() {
        for subsequent_status in ["Following | Incomplete capture", "Reloaded from disk"] {
            let outcome = "Exported retained copy";
            let mut host = Fake::new(vec![]);
            let mut app = AppState::new();
            let mut rendered = None;
            let mut last_draw = None;
            let small = LayoutSnapshot::new(Rect::new(0, 0, 39, 7), false, 1);
            let ready = LayoutSnapshot::new(Rect::new(0, 0, 40, 8), false, 2);
            let mut screen = app.screen.clone();
            screen.loading = false;
            screen.message = subsequent_status.into();

            app.event(crate::editor::Event::Exported(outcome.into()));
            app.update(screen.clone(), false);
            draw(&mut host, &mut app, &small, &mut rendered, &mut last_draw).unwrap();
            app.update(screen.clone(), false);
            draw(&mut host, &mut app, &ready, &mut rendered, &mut last_draw).unwrap();
            assert_eq!(app.status.text(), outcome);

            app.update(screen, false);
            draw(&mut host, &mut app, &ready, &mut rendered, &mut last_draw).unwrap();
            assert_eq!(app.status.text(), outcome);
            app.input(Input::Text("x".into()), &ready);
            assert_eq!(app.status.text(), subsequent_status);
        }
    }

    /// An unchanged idle screen is drawn once, while bounded polls keep termination responsive.
    #[test]
    fn idle_does_not_redraw() {
        let mut host = Fake::new(vec![]);
        let (_, inbox) = status::mailbox();
        assert_eq!(event_loop(&mut host, inbox).unwrap().code, 143);
        assert_eq!(host.frames.len(), 1);
        assert_eq!(host.now(), Duration::from_millis(100));
    }

    /// Minimize and restore a held scan without cancelling it or replaying its jump.
    #[test]
    fn minimizing_a_busy_search_preserves_scan_and_revokes_navigation() {
        use crate::{
            document::{FaultInjector, IoPoint, OpenOptions},
            ui::Control,
        };
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        };

        #[derive(Debug)]
        struct HoldScan {
            armed: AtomicBool,
            entered: mpsc::SyncSender<()>,
            release: Mutex<mpsc::Receiver<()>>,
            hold_reveal: AtomicBool,
            reveal_entered: mpsc::SyncSender<()>,
            reveal_release: Mutex<mpsc::Receiver<()>>,
        }
        impl FaultInjector for HoldScan {
            fn check(&self, point: IoPoint) -> io::Result<()> {
                if point == IoPoint::Read
                    && std::thread::current().name() == Some("ede-search-scan")
                    && self.armed.swap(false, Ordering::AcqRel)
                {
                    self.entered.send(()).unwrap();
                    self.release.lock().unwrap().recv().ok();
                }
                if point == IoPoint::Read
                    && std::thread::current().name() == Some("ede-editor")
                    && self.hold_reveal.swap(false, Ordering::AcqRel)
                {
                    self.reveal_entered.send(()).unwrap();
                    self.reveal_release.lock().unwrap().recv().ok();
                }
                Ok(())
            }
        }

        let (entered, reached) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let (reveal_entered, reveal_reached) = mpsc::sync_channel(1);
        let (release_reveal, reveal_gate) = mpsc::sync_channel(1);
        let faults = Arc::new(HoldScan {
            armed: AtomicBool::new(true),
            entered,
            release: Mutex::new(gate),
            hold_reveal: AtomicBool::new(false),
            reveal_entered,
            reveal_release: Mutex::new(reveal_gate),
        });
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("fruit.txt");
        let other = root.path().join("other.txt");
        std::fs::write(&path, "apple\npear apple\n").unwrap();
        std::fs::write(&other, "header\nother text\n").unwrap();
        let mut bridge = Editor::with_options(
            root.path().into(),
            crate::stream::Startup {
                paths: vec![path, other],
                ..Default::default()
            },
            crate::recovery::Store::open(crate::recovery::Options {
                root: root.path().join("recovery"),
                reserve_bytes: 0,
                ..Default::default()
            })
            .unwrap(),
            None,
            None,
            OpenOptions {
                faults: Some(faults.clone()),
                ..OpenOptions::default()
            },
            WorkingFolder::default(),
        )
        .unwrap();
        let mut app = AppState::new();
        let mut host = Fake::new(vec![]);
        let area = Rect::new(0, 0, 80, 24);
        let wait_for = |bridge: &Editor, accept: &dyn Fn(&crate::editor::Screen) -> bool| {
            let deadline = crate::test_support::deadline();
            loop {
                if let Some(screen) = bridge.screen()
                    && accept(&screen)
                {
                    break screen;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "missing search screen"
                );
                std::thread::yield_now();
            }
        };
        let screen = wait_for(&bridge, &|screen| {
            !screen.loading && screen.tabs.len() == 2 && screen.tabs.iter().all(|tab| !tab.loading)
        });
        let other_tab = screen
            .tabs
            .iter()
            .find(|tab| tab.label.as_ref() == "other.txt")
            .unwrap()
            .id;
        drop(screen);
        assert!(bridge.submit(Action::Switch(other_tab)));
        assert!(bridge.submit(Action::GoTo(crate::go_to::Target {
            line: crate::go_to::Line::At(1),
            cell: crate::go_to::Cell::At(3)
        })));
        let sequence = bridge.sequence();
        app.update(
            wait_for(&bridge, &|screen| screen.acknowledged == sequence),
            false,
        );
        let before = app.screen.position;
        assert_eq!(app.screen.tab, Some(other_tab));
        let mut send = |input, app: &mut AppState, bridge: &mut Editor| {
            let layout = LayoutSnapshot::for_app(area, app, 1);
            if let Some(intent) = app.input(input, &layout) {
                effect(intent, &mut host, app, Some(bridge), None).unwrap();
            }
        };
        send(Input::Command(Command::Find), &mut app, &mut bridge);
        send(
            Input::Command(Command::ToggleSearchScope),
            &mut app,
            &mut bridge,
        );
        send(Input::Text("apple".into()), &mut app, &mut bridge);
        send(Input::Command(Command::Newline), &mut app, &mut bridge);
        let submission = bridge.sequence();
        reached
            .recv_timeout(crate::test_support::timeout())
            .unwrap();
        app.update(wait_for(&bridge, &|screen| screen.search.busy), false);
        for restore in [true, false] {
            send(
                Input::Command(Command::Move(crate::command::Movement::Up, false)),
                &mut app,
                &mut bridge,
            );
            send(Input::Command(Command::Newline), &mut app, &mut bridge);
            assert!(app.search.minimized);
            assert_eq!(app.focus, Some(Control::Content));
            app.pending = true;
            send(Input::Command(Command::Cancel), &mut app, &mut bridge);
            if restore {
                send(Input::Command(Command::Find), &mut app, &mut bridge);
                assert!(app.search.open);
                assert!(app.screen.search.busy);
            }
        }
        release.send(()).unwrap();
        let screen = wait_for(&bridge, &|screen| {
            screen.search.find_submission == Some(submission)
        });
        assert_eq!(screen.search.rows.live, 2);
        assert_eq!(screen.position, before);
        app.update(screen, false);
        assert_eq!(app.focus, Some(Control::Content));
        send(Input::Command(Command::Find), &mut app, &mut bridge);
        assert!(app.search.open);
        assert_eq!(app.screen.search.rows.live, 2);

        faults.hold_reveal.store(true, Ordering::Release);
        send(Input::Command(Command::Newline), &mut app, &mut bridge);
        let submission = bridge.sequence();
        assert!(
            reveal_reached
                .recv_timeout(crate::test_support::timeout())
                .is_ok(),
            "search never reached its reveal read; screen {:?}, events {:?}",
            bridge.screen().map(|screen| (
                screen.tab,
                screen.search.message.clone(),
                screen.search.current.clone()
            )),
            bridge.events.try_iter().collect::<Vec<_>>(),
        );
        send(
            Input::Command(Command::Move(crate::command::Movement::Up, false)),
            &mut app,
            &mut bridge,
        );
        send(Input::Command(Command::Newline), &mut app, &mut bridge);
        assert!(app.search.minimized);
        release_reveal.send(()).unwrap();
        let screen = wait_for(&bridge, &|screen| {
            screen.search.find_submission == Some(submission)
        });
        assert_eq!(screen.search.rows.live, 2);
        assert_eq!(screen.position, before);
        assert_eq!(screen.tab, app.screen.tab);
        app.update(screen, false);

        for (minimize, close) in [(false, false), (false, true), (true, true)] {
            send(Input::Command(Command::Find), &mut app, &mut bridge);
            faults.armed.store(true, Ordering::Release);
            send(Input::Command(Command::Newline), &mut app, &mut bridge);
            let submission = bridge.sequence();
            reached
                .recv_timeout(crate::test_support::timeout())
                .unwrap();
            app.update(wait_for(&bridge, &|screen| screen.search.busy), false);
            if minimize {
                send(
                    Input::Command(Command::Move(crate::command::Movement::Up, false)),
                    &mut app,
                    &mut bridge,
                );
                send(Input::Command(Command::Newline), &mut app, &mut bridge);
            }
            if close {
                let geometry = LayoutSnapshot::for_app(area, &app, 1);
                let (column, row) = (0..area.height)
                    .flat_map(|row| (0..area.width).map(move |column| (column, row)))
                    .find(|&(column, row)| {
                        geometry.hit(column, row)
                            == Some(Control::Search(crate::app::search::CLOSE))
                    })
                    .unwrap();
                for kind in [
                    MouseEventKind::Down(crossterm::event::MouseButton::Left),
                    MouseEventKind::Up(crossterm::event::MouseButton::Left),
                ] {
                    send(
                        Input::Pointer(MouseEvent {
                            kind,
                            column,
                            row,
                            modifiers: KeyModifiers::NONE,
                        }),
                        &mut app,
                        &mut bridge,
                    );
                }
            } else {
                send(Input::Command(Command::Cancel), &mut app, &mut bridge);
            }
            assert!(!app.search.minimized);
            assert_eq!(app.search.open, !close);
            release.send(()).unwrap();
            let screen = wait_for(&bridge, &|screen| {
                !screen.search.busy && screen.search.find_submission == Some(submission)
            });
            assert_eq!(screen.search.rows.count, 0);
            assert_eq!(screen.position, before);
            app.update(screen, false);
        }
        bridge.shutdown().unwrap().join().unwrap();
    }

    /// Closing a busy search requires admission, even if another operation filled the queue.
    #[test]
    fn search_dismissal_waits_for_cancellation_admission() {
        let (mut editor, mut release_entry) = crate::editor::saturated_input_queue();
        let mut app = AppState::new();
        let mut host = Fake::new(vec![]);
        let area = Rect::new(0, 0, 80, 24);
        let layout = LayoutSnapshot::for_app(area, &app, 1);
        app.input(Input::Command(Command::Find), &layout);
        let mut search = crate::editor::search::Status::default();
        search.busy = true;
        app.screen.search = std::sync::Arc::new(search);
        let layout = LayoutSnapshot::for_app(area, &app, 2);
        let outside = |kind| {
            Input::Pointer(MouseEvent {
                kind,
                column: 0,
                row: 1,
                modifiers: KeyModifiers::NONE,
            })
        };
        for admitted in [false, true] {
            use crossterm::event::MouseButton;
            assert!(
                app.input(outside(MouseEventKind::Down(MouseButton::Left)), &layout)
                    .is_none()
            );
            let intent = app
                .input(outside(MouseEventKind::Up(MouseButton::Left)), &layout)
                .unwrap();
            assert!(matches!(intent, Intent::DismissSearch));
            effect(intent, &mut host, &mut app, Some(&mut editor), None).unwrap();
            assert_eq!(app.search.open, !admitted);
            if !admitted {
                // The next screen leaves the reason in the row.
                app.update(app.screen.clone(), false);
                let busy = "Busy: retry closing Find/Replace";
                assert_eq!(app.status, StatusMessage::new(Severity::Warning, busy));
                release_entry();
            }
        }
    }

    /// The mouse acts on what the window shows. A new layout is drawn before it
    /// does, without waiting for the next frame, also for a press that the
    /// terminal left out.
    #[test]
    fn a_new_layout_is_drawn_before_the_mouse_acts() {
        let menu = crate::ui::Control::Menu;
        let small = Rect::new(0, 0, 40, 8);
        let place = LayoutSnapshot::new(small, false, 1).target_area(menu);
        let press = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: place.unwrap().x,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        for press in [
            Input::Pointer(press),
            Input::MissedPress(press, std::time::Instant::now()),
        ] {
            let mut host = Fake::new(vec![Input::Resize(40, 8), press]);
            // Before the next frame is due.
            host.terminate_at = Duration::from_millis(1);
            let (_, inbox) = status::mailbox();
            let mut app = AppState::new();
            event_loop_impl(&mut host, inbox, None, None, &mut app).unwrap();
            assert_eq!(app.focus, Some(menu));
            assert_eq!(host.frames.last().unwrap().2, small);
            assert_ne!(host.focus, Some(menu));
        }
    }

    /// Motion floods cannot starve quit, signals, or a fresh layout before the next pointer.
    #[test]
    fn flood_preserves_quit_and_resize() {
        let motion = Input::Pointer(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        });
        let mut events = vec![motion.clone(); 500];
        events.extend([
            Input::Resize(40, 8),
            motion.clone(),
            Input::Command(Command::Quit),
        ]);
        let mut host = Fake::new(events);
        let (_, inbox) = status::mailbox();
        assert_eq!(event_loop(&mut host, inbox).unwrap().code, 0);
        assert_eq!(host.frames.last().unwrap().2, Rect::new(0, 0, 40, 8));
        assert!(host.frames.len() <= 3);
        // An open but hidden help overlay at tiny sizes must not regenerate layout on every event.
        let mut events = vec![Input::Command(Command::Help), Input::Resize(20, 4)];
        events.extend(vec![motion.clone(); 500]);
        events.push(Input::Command(Command::Quit));
        let mut host = Fake::new(events);
        let (_, inbox) = status::mailbox();
        assert_eq!(event_loop(&mut host, inbox).unwrap().code, 0);
        assert!(host.frames.len() <= 3);
        let mut host = Fake::new(vec![motion; 10_000]);
        let (_, inbox) = status::mailbox();
        assert_eq!(event_loop(&mut host, inbox).unwrap().code, 143);
        assert!(!host.events.is_empty());
    }

    /// Detection is bounded; late/absent replies preserve portable quit and never become text.
    #[test]
    fn keyboard_detection_timeout_and_fallback() {
        for late in [false, true] {
            let mut host = Fake::new(vec![
                Input::KeyboardSupported,
                Input::Command(Command::Quit),
            ]);
            if late {
                host.now.set(Duration::from_millis(501));
                host.terminate_at = Duration::from_secs(1);
            }
            let (_, inbox) = status::mailbox();
            assert_eq!(event_loop(&mut host, inbox).unwrap().code, 0);
            assert_eq!(host.keyboards, usize::from(!late));
        }
        let mut host = Fake::new(vec![Input::Command(Command::Quit)]);
        let (_, inbox) = status::mailbox();
        assert_eq!(event_loop(&mut host, inbox).unwrap().code, 0);
        assert_eq!(host.keyboards, 0);
    }

    /// F15: a producer that keeps the status mailbox full cannot hold off
    /// input or termination. Quit still exits 0 and an idle loop still stops
    /// at termination, and the flood's messages do reach the status line.
    #[test]
    fn a_flooded_status_mailbox_does_not_starve_input_or_signals() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        for quit in [true, false] {
            let (sender, inbox) = status::mailbox();
            let message = |n: u64| StatusMessage::new(Severity::Info, &format!("flood {n}"));
            for n in 0..64 {
                sender.try_send(message(n)).unwrap();
            }
            assert!(sender.try_send(message(64)).is_err(), "the mailbox is full");
            let stop = Arc::new(AtomicBool::new(false));
            let producer = {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut n = 64;
                    while !stop.load(Ordering::Acquire) {
                        if sender.try_send(message(n)).is_ok() {
                            n += 1;
                        } else {
                            std::thread::yield_now();
                        }
                    }
                })
            };
            let mut host = Fake::new(if quit {
                vec![Input::Command(Command::Quit)]
            } else {
                vec![]
            });
            let mut app = AppState::new();
            let exit = event_loop_impl(&mut host, inbox, None, None, &mut app).unwrap();
            stop.store(true, Ordering::Release);
            producer.join().unwrap();
            assert_eq!(exit.code, if quit { 0 } else { 143 });
            // The key that quits also ends the notice.
            let shown = if quit { &app.screen.message } else { "flood " };
            assert!(
                app.status.text().starts_with(shown),
                "{}",
                app.status.text()
            );
        }
    }

    /// Backend failures propagate out of the event loop to the terminal cleanup boundary.
    #[test]
    fn draw_error_is_not_swallowed() {
        let mut host = Fake::new(vec![]);
        host.fail_draw = true;
        let (_, inbox) = status::mailbox();
        assert!(event_loop(&mut host, inbox).is_err());
    }
}
