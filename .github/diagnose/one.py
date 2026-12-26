"""Replace All of `one` by `ONE` in a file of lines `one two`:
one.py EDE TEXT SECONDS [TIMES]. Ends with 0 when ede still lives after it."""
import fcntl, os, pty, re, select, signal, struct, sys, tempfile, termios, time

ede, text, seconds = sys.argv[1], sys.argv[2], float(sys.argv[3])
times = int(sys.argv[4]) if len(sys.argv) > 4 else 1
home = tempfile.mkdtemp()
env = {"HOME": home, "TMPDIR": home, "TERM": "xterm-256color", "PATH": os.environ["PATH"]}
pid, fd = pty.fork()
if pid == 0:
    os.execve(ede, [ede, text], env)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
cells, row, column = {}, 1, 1
rest = b""


def read(wait):
    """Take what ede draws, for the few sequences that it uses."""
    global row, column, rest
    if not select.select([fd], [], [], wait)[0]:
        return
    try:
        rest += os.read(fd, 65536)
    except OSError:
        sys.exit(f"ede ended: {os.waitpid(pid, 0)[1]}")
    text = rest.decode("utf-8", "ignore")
    end = 0
    for part in re.finditer(r"\x1b\[(\d*);?(\d*)H|\x1b\[[^@-~]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[^\[\]]|[^\x1b]", text):
        end = part.end()
        if part[0].endswith("H") and part[0].startswith("\x1b["):
            row, column = int(part[1] or 1), int(part[2] or 1)
        elif part[0] == "\x1b[2J":
            cells.clear()
        elif part[0] >= " ":
            cells[row, column] = part[0]
            column += 1
    rest = text[end:].encode()


def screen():
    return ["".join(cells.get((r, c), " ") for c in range(1, 101)) for r in range(1, 31)]


def until(what, limit):
    end = time.time() + limit
    while time.time() < end:
        read(0.05)
        if any(re.search(what, line) for line in screen()):
            return True
    return False


def need(what, limit):
    if not until(what, limit):
        print("\n".join(screen()))
        os.kill(pid, signal.SIGKILL)
        sys.exit(f"no {what}")


need("Ready", 60)
for i in range(times):
    old, new = (b"one", b"ONE") if i % 2 == 0 else (b"ONE", b"one")
    os.write(fd, b"\x08" + b"\x7f" * 5 + old + b"\t" + b"\x7f" * 5 + new)
    need(new.decode() + r"\b", 10)
    need(r"\[Replace All\]", 10)
    line = next(n for n, l in enumerate(screen()) if "[Replace All]" in l)
    at = screen()[line].index("[Replace All]") + 3
    os.write(fd, f"\x1b[<0;{at};{line + 1}M\x1b[<0;{at};{line + 1}m".encode())
    need("confirm scope", 30)
    start = time.time()
    os.write(fd, b"\t\r")
    need(rf"^ +1 {new.decode()} two", seconds)
    print(f"alive after {time.time() - start:.1f} s", end="; ", flush=True)
    os.write(fd, b"\x1b")
    time.sleep(0.5)
    read(0.1)
print("\n".join(l.rstrip() for l in screen()) if "-v" in sys.argv else "")
os.kill(pid, signal.SIGKILL)
