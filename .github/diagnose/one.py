"""Search for `x` in a file of `x` lines: one.py EDE TEXT SECONDS. Ends with 0
when ede still lives after the search or after SECONDS of it."""
import fcntl, os, pty, re, select, signal, struct, sys, tempfile, termios, time

ede, text, seconds = sys.argv[1], sys.argv[2], float(sys.argv[3])
home = tempfile.mkdtemp()
env = {"HOME": home, "TMPDIR": home, "TERM": "xterm-256color", "PATH": os.environ["PATH"]}
pid, fd = pty.fork()
if pid == 0:
    os.execve(ede, [ede, text], env)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
seen = b""


def until(what, limit):
    global seen
    end = time.time() + limit
    while time.time() < end:
        if select.select([fd], [], [], 0.05)[0]:
            try:
                seen += os.read(fd, 65536)
            except OSError:
                sys.exit(f"ede ended: {os.waitpid(pid, 0)[1]}")
        if re.search(what, seen):
            return True
    return False


if not until(b"Ready", 120):
    sys.exit("not ready")
time.sleep(0.3)
os.write(fd, b"\x06x")
time.sleep(0.2)
seen = b""
start = time.time()
os.write(fd, b"\r")
done = until(b"exact match|[1-9][0-9]* matches", seconds)
print(f"alive, count shown={done} after {time.time() - start:.1f} s", flush=True)
os.kill(pid, signal.SIGKILL)
