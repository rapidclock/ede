"""Pass a terminal's bytes to and from a program, recording both directions."""
import fcntl, os, pty, select, signal, sys, termios, tty
log = sys.argv[1]
out = open(log + ".out", "ab", 0); inp = open(log + ".in", "ab", 0)
def size(): return fcntl.ioctl(0, termios.TIOCGWINSZ, b"\0" * 8)
def put(fd, b):
    while b: b = b[os.write(fd, b):]
def note():
    import struct
    r, c, _, _ = struct.unpack("HHHH", size()); out.write(b"\x1b]777;%d;%d\x07" % (c, r))
pid, fd = pty.fork()
if pid == 0: os.execvp(sys.argv[2], sys.argv[2:])
def winch(*_):
    note(); fcntl.ioctl(fd, termios.TIOCSWINSZ, size())
note(); fcntl.ioctl(fd, termios.TIOCSWINSZ, size()); signal.signal(signal.SIGWINCH, winch)
old = termios.tcgetattr(0); tty.setraw(0)
# Window requests of the driver (move, resize, raise), for terminals without a tool for that.
ctl = log + ".ctl"; done = 0; wait = .05 if sys.platform == "darwin" else None
try:
    while True:
        try: r, _, _ = select.select([0, fd], [], [], wait)
        except InterruptedError: continue
        if not r and os.path.exists(ctl):
            with open(ctl, "rb") as f: f.seek(done); b = f.read()
            if b: done += len(b); put(1, b)
        if 0 in r:
            b = os.read(0, 65536)
            if not b: break
            inp.write(b); put(fd, b)
        if fd in r:
            try: b = os.read(fd, 65536)
            except OSError: break
            if not b: break
            out.write(b); put(1, b)
finally: termios.tcsetattr(0, termios.TCSADRAIN, old)
_, st = os.waitpid(pid, 0); code = os.waitstatus_to_exitcode(st)
line = b"\r\nEXIT=%d\r\n" % code; out.write(line); os.write(1, line)
