//! Deliver a pane's explicit editor copy through tmux's client clipboard command.

use super::ClipboardWrite;
use crate::editor::ClipboardTransfer;
use nix::{
    fcntl::{FcntlArg, OFlag, fcntl},
    unistd::{Uid, getpgrp, tcgetpgrp},
};
use std::{
    env,
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TIMEOUT: Duration = Duration::from_millis(150);
const OUTPUT_LIMIT: u64 = 16 * 1024;

/// Connect only to the server and pane named by a genuine foreground tmux launch.
/// A missing route lets the caller use the ordinary terminal OSC 52 write.
pub(super) fn copy(
    transfer: &ClipboardTransfer,
    interrupted: &impl Fn() -> bool,
) -> Option<ClipboardWrite> {
    let tmux = env::var_os("TMUX")?;
    let socket = tmux.as_bytes().rsplitn(3, |byte| *byte == b',').nth(2)?;
    let socket = Path::new(OsStr::from_bytes(socket));
    let pane = env::var("TMUX_PANE").ok()?;
    if !socket.is_absolute() || pane.strip_prefix('%')?.parse::<u32>().is_err() {
        return None;
    }
    if interrupted() {
        return Some(ClipboardWrite::Unavailable);
    }

    let deadline = Instant::now() + TIMEOUT;
    let mut probe = command(socket);
    probe.args([
        "display-message",
        "-p",
        "-t",
        &pane,
        "#{pane_tty}|#{set-clipboard}|#{version}",
        ";",
        "list-clients",
        "-F",
        "#{pane_id}|#{client_readonly}|#{client_control_mode}|#{client_uid}|#{client_tty}",
    ]);
    let result = wait(probe.spawn().ok()?, deadline, interrupted).ok()?;
    let mut lines = result.lines();
    let (pane_tty, settings) = lines.next()?.split_once('|')?;
    let (mode, version) = settings.split_once('|')?;
    if !is_tty_path(pane_tty) || !foreground(pane_tty) {
        return None;
    }
    match mode {
        "external" if supports_load_buffer(version) => {}
        "off" => return Some(ClipboardWrite::Unavailable),
        _ => return None,
    }
    let client = unique_client(&pane, lines);
    let outcome = client.and_then(|client| {
        send(
            socket,
            &pane,
            pane_tty,
            client,
            transfer,
            deadline,
            interrupted,
        )
    });
    Some(outcome.unwrap_or(ClipboardWrite::Unavailable))
}

/// Older tmux builds can crash in OSC 52 terminfo expansion with newer ncurses.
fn supports_load_buffer(version: &str) -> bool {
    let Some((major, rest)) = version.split_once('.') else {
        return false;
    };
    let suffix = rest.trim_start_matches(|character: char| character.is_ascii_digit());
    let minor = &rest[..rest.len() - suffix.len()];
    matches!(
        (major.parse::<u32>(), minor.parse::<u32>()),
        (Ok(3), Ok(4..)) | (Ok(4..), Ok(_))
    )
}

/// Require exactly one interactive, writable client with this pane active.
fn unique_client<'a>(pane: &str, clients: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let uid = Uid::current().to_string();
    let mut clients = clients.filter_map(|line| {
        let mut fields = line.splitn(5, '|');
        let active = fields.next()?;
        if fields.next()? != "0" || fields.next()? != "0" {
            return None;
        }
        let owner = fields.next()?;
        let tty = fields.next()?;
        // Older tmux versions do not expose client_uid and restrict access to the server owner.
        (active == pane && (owner.is_empty() || owner == uid) && is_tty_path(tty)).then_some(tty)
    });
    let client = clients.next()?;
    clients.next().is_none().then_some(client)
}

/// Check policy and client routing inside the server immediately before loading the selection.
fn send(
    socket: &Path,
    pane: &str,
    pane_tty: &str,
    client: &str,
    transfer: &ClipboardTransfer,
    deadline: Instant,
    interrupted: &impl Fn() -> bool,
) -> Option<ClipboardWrite> {
    // Resolve policy and the client's pane again at admission, before tmux reads the spool.
    // A session named after the client tty would shadow the client in pane lookup.
    let same_pane = format!("#{{&&:#{{==:#{{pane_id}},{pane}}},#{{==:#{{pane_tty}},{pane_tty}}}}}");
    let policy = format!("#{{&&:#{{==:#{{set-clipboard}},external}},#{{==:#{{N/s:{client}}},0}}}}");
    let allowed = format!("#{{&&:{policy},{same_pane}}}");
    // Use a named buffer so the handoff does not evict automatic buffers from tmux history.
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let buffer = format!(
        "ede-clipboard-{}-{}-{time}",
        std::process::id(),
        transfer.sequence
    );
    let handoff = format!("load-buffer -w -t {client} -b {buffer} - ; delete-buffer -b {buffer}");
    let mut command = command(socket);
    command
        .args([
            "if-shell",
            "-F",
            "-t",
            &format!("{client}:"),
            &allowed,
            &handoff,
            "display-message -p rejected",
        ])
        // Keep selection text out of command arguments and tmux's command log.
        .stdin(transfer.spool.input_file().ok()?);
    let child = transfer
        .admit(|| {
            if interrupted() || Instant::now() >= deadline || !foreground(pane_tty) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            command.spawn()
        })
        .ok()?;
    let output = wait(child, deadline, interrupted).ok()?;
    output.is_empty().then_some(ClipboardWrite::Sent)
}

/// tmux yields OS tty paths. Restrict characters before inserting one into a command.
fn is_tty_path(path: &str) -> bool {
    path.starts_with("/dev/")
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/_-".contains(&byte))
}

fn foreground(path: &str) -> bool {
    use std::os::unix::fs::OpenOptionsExt;

    File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOCTTY | nix::libc::O_NONBLOCK)
        .open(path)
        .is_ok_and(|tty| tcgetpgrp(&tty).is_ok_and(|group| group == getpgrp()))
}

fn command(socket: &Path) -> Command {
    let mut command = Command::new("tmux");
    command
        .arg("-S")
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

/// Bound how long clipboard handoff can occupy the terminal owner and always reap the helper.
fn wait(
    mut child: Child,
    deadline: Instant,
    interrupted: &impl Fn() -> bool,
) -> io::Result<String> {
    let result = (|| {
        loop {
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    return Err(io::Error::other("tmux clipboard command failed"));
                }
                let stdout = child.stdout.take().expect("piped tmux output");
                fcntl(&stdout, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
                let mut output = String::new();
                stdout.take(OUTPUT_LIMIT + 1).read_to_string(&mut output)?;
                if output.len() as u64 > OUTPUT_LIMIT {
                    return Err(io::Error::other("tmux clipboard response too large"));
                }
                return Ok(output);
            }
            if interrupted() || Instant::now() >= deadline {
                return Err(io::ErrorKind::Interrupted.into());
            }
            thread::sleep(Duration::from_millis(2));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::supports_load_buffer;

    #[test]
    fn clipboard_command_requires_tmux_3_4_or_later() {
        for version in ["", "3.1c", "3.2", "3.2a", "3.3a", "next", "4.x"] {
            assert!(!supports_load_buffer(version), "{version}");
        }
        for version in ["3.4", "3.7b", "3.10", "4.0"] {
            assert!(supports_load_buffer(version), "{version}");
        }
    }
}
