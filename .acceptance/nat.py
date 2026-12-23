"""Native mouse and keyboard in real terminal windows, for the shared scenario scripts."""
import atexit, os, re, subprocess, sys, time
import pyte
from pyte.screens import wcwidth as _w
HERE = os.path.dirname(os.path.abspath(__file__))
KIND = os.environ.get("ACC_NATIVE", "")          # ptyxis gnome vte xterm kitty | Terminal iTerm2
STYLE = os.environ.get("ACC_STYLE", "dark")
OUT = os.environ.get("ACC_OUT", "/tmp/acc/out"); os.makedirs(OUT, exist_ok=True)
MAC = sys.platform == "darwin"
SEQ = {"\x1b[18~": "F7", "\x1b[19~": "F8", "\x1bOQ": "F2", "\x1bOS": "F4", "\x1b[17~": "F6", "\x1b[21;2~": "S-F10", "\x1b[15~": "F5",
       "\x1b[A": "Up", "\x1b[B": "Down", "\x1b[C": "Right", "\x1b[D": "Left", "\x1b[H": "Home", "\x1b[F": "End", "\x1b[6~": "PgDn", "\x1b[5~": "PgUp",
       "\x1b[Z": "S-Tab", "\t": "Tab", "\r": "Enter", "\x1b": "Esc", "\x7f": "BS", " ": "Space"}
# macOS terminals do not send Alt as Meta by default: other keys there.
MACALT = {"p": "C-p", "g": "C-k", "u": "C-u", "r": "C-r", "c": "F9", "l": "F10", "m": "F3", "x": "F12"}
MACNAME = {"p": "Ctrl+P", "g": "Ctrl+K", "u": "Ctrl+U", "r": "Ctrl+R", "c": "F9", "l": "F10", "m": "F3", "x": "F12"}
def q(a): return "'" + a.replace("'", "'\\''") + "'"
def tokens(s):
    i = 0
    while i < len(s):
        for t in sorted(SEQ, key=len, reverse=True):
            if s.startswith(t, i) and not (t == "\x1b" and i + 1 < len(s)) and t != " ": yield ("key", SEQ[t]); i += len(t); break
        else:
            c = s[i]
            if c == "\x1b": yield ("alt", s[i + 1]); i += 2
            elif ord(c) < 32: yield ("key", "C-" + chr(ord(c) + 96)); i += 1
            else:
                j = i
                while j < len(s) and ord(s[j]) >= 32 and s[j] != "\x7f": j += 1
                yield ("text", s[i:j]); i = j

class Screen(pyte.Screen):
    def report_device_attributes(self, *a, **k): pass
def native(Base, backend):
    class Win(Base):
        def __init__(self, args=(), w=120, h=30, state=None, config=None, exe=None, cwd=None, stdin=None, env=None):
            from drv import R, NEW
            Win.n += 1; exe = exe or NEW
            self.w, self.h = w, h; self.state = state = state or f"{R}/state"; config = config or f"{R}/config"
            self.name = f"ede{os.getpid()}-{Win.n}"; self.log = f"{OUT}/{self.name}"
            e = dict(EDE_STATE_DIR=state, XDG_CONFIG_HOME=config, LC_ALL="en_US.UTF-8" if MAC else "C.UTF-8", **(env or {}))
            cmd = " ".join(q(a) for a in [exe, *args]); cmd = f"{stdin} | {cmd}" if stdin else cmd
            sh = self.log + ".sh"
            py = sys.executable if MAC else "python3"
            open(sh, "w").write("unset NO_COLOR\n" + "".join(f"export {k}={q(v)}\n" for k, v in e.items()) + f"cd {q(cwd or R)}\n"
                + f"{py} {HERE}/ptyrec.py {q(self.log)} sh -c {q(cmd)}\nsleep 1000\n")
            open(self.log + ".out", "wb").close(); open(self.log + ".in", "wb").close()
            self.scr = Screen(w, h); self.stream = pyte.ByteStream(self.scr); self.read = 0; self.gotsize = None
            self.b = backend; self.win = backend.open(self, sh)
            atexit.register(self.kill)
            end = time.time() + 20
            while not self.gotsize and time.time() < end: self.pump(); time.sleep(.05)
            if self.gotsize != (w, h): self.resize(w, h)
            self.wait(lambda s: "[Quit]" in s or "Resize" in s or "EXIT=" in s)
            cf = f"{OUT}/cal-{KIND}-{STYLE}.txt"
            if os.path.exists(cf): self.cal = tuple(map(float, open(cf).read().split()))
            else:
                self.cal = self.calibrate(); open(cf, "w").write(" ".join(map(str, self.cal)))
                self.b.key(self, "C-Home"); time.sleep(.2)
        def pump(self):
            with open(self.log + ".out", "rb") as f: f.seek(self.read); b = f.read()
            if not b: return
            cut = b.rfind(b"\x1b") if b"\x1b" in b[-24:] else len(b)
            # Hold back an escape sequence that is still being written.
            if cut < len(b) and re.fullmatch(rb"\x1b(\[[0-9;?]*|\][^\x07]*)?", b[cut:]): b = b[:cut]
            self.read += len(b)
            pos = 0
            for m in re.finditer(rb"\x1b\]777;(\d+);(\d+)\x07", b):
                self.stream.feed(b[pos:m.start()]); pos = m.end()
                self.gotsize = int(m[1]), int(m[2]); self.scr.resize(self.gotsize[1], self.gotsize[0])
            self.stream.feed(b[pos:].replace(b"\x1b[4:3m", b"\x1b[4m"))
        def screen(self, esc=False):
            self.pump(); rows = []
            if esc: return [self.colored(y) for y in range(self.scr.lines)]
            for y in range(self.scr.lines):
                line = self.scr.buffer[y]; s = ""; skip = False
                for x in range(self.scr.columns):
                    if skip: skip = False; continue
                    c = line[x].data; s += c or ""; skip = bool(c) and _w(c[0]) == 2
                rows.append(s.rstrip())
            return rows
        def colored(self, y):
            """The row with the background colors that tmux would print."""
            s = ""; last = None
            for x in range(self.scr.columns):
                c = self.scr.buffer[y][x]
                if c.bg != last: last = c.bg; s += f"\x1b[48;5;{pyte.graphics.FG_BG_256.index(c.bg) if len(c.bg) == 6 and c.bg in pyte.graphics.FG_BG_256[16:] else c.bg}m"
                s += c.data
            return s
        def wait(self, t, timeout=20):
            end = time.time() + timeout
            while time.time() < end:
                s = self.text()
                if t in s if isinstance(t, str) else (t(s) if callable(t) else t.search(s)): return s
                time.sleep(.03)
            self.shot("missing"); raise AssertionError(f"missing {t!r}\n{self.text()}")
        def tm(self, *a):
            """The one thing scripts ask tmux for: the cursor."""
            self.pump()
            class R: stdout = f"{self.scr.cursor.x},{self.scr.cursor.y}"
            return R
        # -- native input
        def calibrate(self):
            """Click over the text; the reports name the cells. Fit the origin and the cell size."""
            W, H = self.b.size(self); got = []
            for i in range(26):
                fx, fy = .08 + .84 * (i * 7 % 26) / 25, .3 + .5 * (i * 11 % 26) / 25
                x, y = int(W * fx), int(H * fy)
                n = os.path.getsize(self.log + ".in"); self.b.click(self, x, y, 0, 1); time.sleep(.08)
                for _ in range(20):
                    m = re.search(rb"\x1b\[<0;(\d+);(\d+)M", open(self.log + ".in", "rb").read()[n:])
                    if m: got.append((x, y, int(m[1]), int(m[2]))); break
                    time.sleep(.03)
            assert len(got) > 12, f"mouse reports: {got}"
            def fit(pairs, span, cells):
                best = None
                for k in range(-80, 81):
                    c = span / (cells + 2) * (1 + k / 800)
                    lo = max(p - n * c for p, n in pairs); hi = min(p - (n - 1) * c for p, n in pairs)
                    if best is None or hi - lo > best[0]: best = (hi - lo, (hi + lo) / 2, c)
                return best
            fx = max((fit([(g[0], g[2]) for g in got], W * s, self.w) for s in (1, .98, .96, 1.02)), key=lambda b: b[0])
            fy = max((fit([(g[1], g[3]) for g in got], H * s, self.h) for s in (1, .96, .92, .88, 1.04)), key=lambda b: b[0])
            assert fx[0] >= 0 and fy[0] >= 0, (fx, fy, got)
            return fx[1], fy[1], fx[2], fy[2]
        def mouse(self, x, y, b=0, n=1):
            x0, y0, cw, ch = self.cal
            self.b.click(self, x0 + (x - .5) * cw, y0 + (y - .5) * ch, b, n); time.sleep(.08)
        def wheel(self, x, y, down=True, n=1, slow=None):
            x0, y0, cw, ch = self.cal
            self.b.wheel(self, x0 + (x - .5) * cw, y0 + (y - .5) * ch, down, n); time.sleep(.1)
        def raw(self, s):
            for kind, v in tokens(s):
                if kind == "key": self.b.key(self, v)
                elif kind == "text": self.b.type(self, v)
                elif MAC: self.b.key(self, MACALT[v])
                else: self.b.key(self, "A-" + v)
        def key(self, *ks):
            for k in ks:
                if k == "S-F10" and KIND in ("ptyxis", "gnome", "vte"):
                    before = self.text(); n = os.path.getsize(self.log + ".in"); self.b.key(self, k); time.sleep(.5)
                    print(f"({KIND}: Shift+F10 reached ede: {os.path.getsize(self.log + '.in') > n}; the screen changed: {self.text() != before})")
                    self.b.rootshot(self, f"{OUT}/{KIND}-{STYLE}-shift-f10.png"); self.b.key(self, "Esc"); time.sleep(.4)
                    self.b.key(self, "A-m")
                elif k in SEQ.values(): self.b.key(self, k)
                else: self.raw(k)
                time.sleep(.03)
        def resize(self, w, h):
            self.w, self.h = w, h
            for _ in range(3):
                self.b.resize(self, w, h); end = time.time() + 1.5
                while time.time() < end:
                    self.pump()
                    if self.gotsize == (w, h): time.sleep(.25); return
                    time.sleep(.05)
            print(f"(window stops at {self.gotsize}, wanted {(w, h)})"); self.w, self.h = self.gotsize; time.sleep(.3)
        def shot(self, name): self.b.shot(self, f"{OUT}/{KIND}-{STYLE}-{name}.png")
        def kill(self): self.b.close(self)
    return Win
