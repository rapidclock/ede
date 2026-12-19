//! Deliver a pane's explicit editor copy through tmux's client clipboard command.

use super::{ClipboardWrite, TmuxClipboardFailure as Failure};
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

const OUTPUT_LIMIT: u64 = 16 * 1024;

/// Connect only to the server and pane named by a genuine foreground tmux launch.
/// A missing route lets the caller use the ordinary terminal OSC 52 write.
pub(super) fn copy(
    transfer: &ClipboardTransfer,
    interrupted: &impl Fn() -> bool,
) -> Option<ClipboardWrite> {
    let tmux = env::var_os("TMUX")?;
    let pane = env::var("TMUX_PANE").ok()?;
    let (socket, pane) = route(&tmux, &pane)?;
    match copy_to_clients(socket, pane, transfer, interrupted) {
        Ok(outcome) => outcome,
        Err(failure) => Some(ClipboardWrite::TmuxFailed(failure)),
    }
}

/// The server socket and pane from `TMUX` (`socket,pid,session`) and
/// `TMUX_PANE` (`%N`). The socket path may itself contain commas, and must be
/// absolute; anything else means this is not a usable tmux launch.
fn route<'a>(tmux: &'a OsStr, pane: &'a str) -> Option<(&'a Path, &'a str)> {
    let socket = tmux.as_bytes().rsplitn(3, |byte| *byte == b',').nth(2)?;
    let socket = Path::new(OsStr::from_bytes(socket));
    if !socket.is_absolute() || pane.strip_prefix('%')?.parse::<u32>().is_err() {
        return None;
    }
    Some((socket, pane))
}

/// Probe and hand off within one deadline shared by all destinations.
fn copy_to_clients(
    socket: &Path,
    pane: &str,
    transfer: &ClipboardTransfer,
    interrupted: &impl Fn() -> bool,
) -> Result<Option<ClipboardWrite>, Failure> {
    if interrupted() {
        return Err(Failure::Interrupted);
    }
    let deadline = Instant::now()
        .checked_add(transfer.settings.tmux_timeout())
        .ok_or(Failure::Timeout)?;
    let mut probe = command(socket);
    probe.args([
        "display-message",
        "-p",
        "-t",
        pane,
        "#{pane_tty}|#{set-clipboard}|#{version}",
        ";",
        "list-clients",
        "-F",
        "#{pane_id}|#{client_readonly}|#{client_control_mode}|#{client_uid}|#{client_pid}|#{client_tty}|#{client_flags}",
    ]);
    let Ok(probe) = probe.spawn() else {
        return Ok(None);
    };
    let result = match wait(probe, deadline, interrupted) {
        Err(Failure::Command) => return Ok(None),
        result => result?,
    };
    let mut lines = result.lines();
    let Some((pane_tty, mode, version)) = lines.next().and_then(|line| {
        let (tty, settings) = line.split_once('|')?;
        let (mode, version) = settings.split_once('|')?;
        Some((tty, mode, version))
    }) else {
        return Ok(None);
    };
    if !is_tty_path(pane_tty) || !foreground(pane_tty) {
        return Ok(None);
    }
    match mode {
        "external" if supports_load_buffer(version) => {}
        "off" => return Err(Failure::Disabled),
        _ => return Ok(None),
    }

    let clients = eligible_clients(pane, lines);
    let total = clients.len();
    if total == 0 {
        return Err(Failure::NoClient);
    }
    if total > 1 && transfer.settings.tmux_copy_all != Some(true) {
        return Err(Failure::Multiple(total));
    }

    let mut sent = 0;
    let mut failure = None;
    for client in clients {
        match send(
            socket,
            pane,
            pane_tty,
            client,
            transfer,
            deadline,
            interrupted,
        ) {
            Ok(()) => sent += 1,
            Err(reason) => {
                failure = Some(reason);
                if matches!(reason, Failure::Interrupted | Failure::Timeout) {
                    break;
                }
            }
        }
    }
    match (sent, failure) {
        (_, None) => Ok(Some(ClipboardWrite::Sent)),
        (0, Some(failure)) => Err(failure),
        (sent, Some(failure)) => Ok(Some(ClipboardWrite::TmuxPartial {
            sent,
            total,
            failure,
        })),
    }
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

/// Capture the process ID with the tty to reject a later attachment reusing that tty.
struct Client<'a> {
    tty: &'a str,
    pid: u32,
}

/// Snapshot interactive, writable clients from this user with this pane active.
fn eligible_clients<'a>(pane: &str, clients: impl Iterator<Item = &'a str>) -> Vec<Client<'a>> {
    let uid = Uid::current().to_string();
    clients
        .filter_map(|line| {
            let mut fields = line.splitn(7, '|');
            let active = fields.next()?;
            if fields.next()? != "0" || fields.next()? != "0" {
                return None;
            }
            let owner = fields.next()?;
            let pid = fields.next()?.parse().ok()?;
            let tty = fields.next()?;
            // tmux reports the window's shared pane even for clients with independent focus.
            if fields
                .next()?
                .split(',')
                .any(|flag| matches!(flag, "active-pane" | "suspended"))
            {
                return None;
            }
            (active == pane && owner == uid && is_tty_path(tty)).then_some(Client { tty, pid })
        })
        .collect()
}

/// Check policy and client routing inside the server immediately before loading the selection.
fn send(
    socket: &Path,
    pane: &str,
    pane_tty: &str,
    client: Client<'_>,
    transfer: &ClipboardTransfer,
    deadline: Instant,
    interrupted: &impl Fn() -> bool,
) -> Result<(), Failure> {
    // Resolve policy and the client's pane again at admission, before tmux reads the spool.
    // A session named after the client tty would shadow the client in pane lookup.
    let same_pane = format!("#{{&&:#{{==:#{{pane_id}},{pane}}},#{{==:#{{pane_tty}},{pane_tty}}}}}");
    let Client { tty, pid } = client;
    let policy = format!("#{{&&:#{{==:#{{set-clipboard}},external}},#{{==:#{{N/s:{tty}}},0}}}}");
    // L iterates all tmux clients. Compare identity and permissions on the same client.
    let identity = format!("#{{&&:#{{==:#{{client_tty}},{tty}}},#{{==:#{{client_pid}},{pid}}}}}");
    let writable = "#{&&:#{==:#{client_readonly},0},#{==:#{client_control_mode},0}}";
    let shared_focus = "#{==:#{m:*#,active-pane#,*,#,#{client_flags}#,},0}";
    let awake = "#{==:#{m:*#,suspended#,*,#,#{client_flags}#,},0}";
    let uid = Uid::current();
    let owner = format!("#{{==:#{{client_uid}},{uid}}}");
    let allowed_client =
        format!("#{{&&:{writable},#{{&&:{shared_focus},#{{&&:{awake},{owner}}}}}}}");
    let eligible = format!("#{{L:#{{?#{{&&:{identity},{allowed_client}}},1,}}}}");
    let allowed = format!("#{{&&:{policy},#{{&&:{same_pane},#{{==:{eligible},1}}}}}}");
    // Use a named buffer so the handoff does not evict automatic buffers from tmux history.
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::Command)?
        .as_nanos();
    let buffer = format!(
        "ede-clipboard-{}-{}-{time}",
        std::process::id(),
        transfer.sequence
    );
    let handoff = format!("load-buffer -w -t {tty} -b {buffer} - ; delete-buffer -b {buffer}");
    let mut command = command(socket);
    command
        .args([
            "if-shell",
            "-F",
            "-t",
            &format!("{tty}:"),
            &allowed,
            &handoff,
            "display-message -p rejected",
        ])
        // Keep selection text out of command arguments and tmux's command log.
        .stdin(transfer.spool.input_file().map_err(|_| Failure::Command)?);
    let child = transfer
        .admit(|| {
            if interrupted() || !foreground(pane_tty) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            command.spawn()
        })
        .map_err(classify)?;
    let output = wait(child, deadline, interrupted)?;
    if output.is_empty() {
        Ok(())
    } else {
        Err(Failure::Rejected)
    }
}

fn classify(error: io::Error) -> Failure {
    match error.kind() {
        io::ErrorKind::TimedOut => Failure::Timeout,
        io::ErrorKind::Interrupted | io::ErrorKind::PermissionDenied => Failure::Interrupted,
        _ => Failure::Command,
    }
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
) -> Result<String, Failure> {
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
            if interrupted() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            thread::sleep(Duration::from_millis(2));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result.map_err(classify)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_requires_same_owner_shared_focus_and_writable_client() {
        let uid = Uid::current();
        let other = u64::from(uid.as_raw()) + 1;
        let rows = format!(
            "%1|0|0|{uid}|123|/dev/pts/1|attached\n\
             %1|0|0||124|/dev/pts/2|attached\n\
             %1|0|0|{other}|125|/dev/pts/3|attached\n\
             %1|0|0|{uid}|126|/dev/pts/4|attached,active-pane\n\
             %1|1|0|{uid}|127|/dev/pts/5|attached,read-only\n\
             %1|0|1|{uid}|128|/dev/pts/6|attached,control-mode\n\
             %2|0|0|{uid}|129|/dev/pts/7|attached\n\
             %1|0|0|{uid}|130|/dev/pts/8|attached,suspended\n\
             %1|0|0|{uid}|131|/dev/pts/9;kill|attached\n\
             %1|0|0|{uid}|132|/tmp/pts10|attached\n\
             %1|0|0|{uid}|x|/dev/pts/11|attached\n\
             %1|0|0|{uid}|134"
        );
        let clients = eligible_clients("%1", rows.lines());
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].pid, 123);
    }

    /// A tty path goes into tmux format strings and commands, so only plain
    /// device paths are accepted.
    #[test]
    fn tty_paths_reject_format_and_command_metacharacters() {
        for path in ["/dev/pts/1", "/dev/ttys004", "/dev/pts/my_tty-2"] {
            assert!(is_tty_path(path), "{path}");
        }
        for path in [
            "/dev/pts/1;kill-server",
            "/dev/pts/1}",
            "/dev/pts/#{pane_id}",
            "/dev/pts/1 x",
            "/dev/pts/1,2",
            "/tmp/pts1",
            "dev/pts/1",
            "",
            "/dev/pts/\u{e9}",
        ] {
            assert!(!is_tty_path(path), "{path:?}");
        }
    }

    /// `TMUX` names the socket before its last two fields; the pane must be
    /// `%` and a number.
    #[test]
    fn the_tmux_route_needs_an_absolute_socket_and_a_numbered_pane() {
        fn route(tmux: &str, pane: &str) -> Option<(std::path::PathBuf, String)> {
            super::route(OsStr::new(tmux), pane)
                .map(|(socket, pane)| (socket.to_path_buf(), pane.to_owned()))
        }
        assert_eq!(
            route("/tmp/tmux-0/default,123,0", "%4"),
            Some(("/tmp/tmux-0/default".into(), "%4".into()))
        );
        assert_eq!(
            route("/tmp/with,comma/sock,123,0", "%0"),
            Some(("/tmp/with,comma/sock".into(), "%0".into()))
        );
        assert_eq!(route("relative/sock,123,0", "%4"), None);
        assert_eq!(route("/tmp/sock,123", "%4"), None);
        assert_eq!(route("/tmp/sock", "%4"), None);
        assert_eq!(route("", "%4"), None);
        for pane in ["4", "%", "%x", "%-1", "% 4", ""] {
            assert_eq!(route("/tmp/sock,123,0", pane), None, "{pane:?}");
        }
    }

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
