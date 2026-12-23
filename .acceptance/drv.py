"""Throwaway tmux driver for the live acceptance pass."""
import atexit, os, re, subprocess, time, unicodedata
from wcwidth import wcswidth

R = os.environ.get("ACC_ROOT", "/tmp/ede-tabs")
NEW = os.environ.get("EDE_NEW", "/home/user/ede/target/release/ede")
OLD = os.environ.get("EDE_OLD", "/tmp/ede-032/target/release/ede")
KEYS = {"F7": "\x1b[18~", "F8": "\x1b[19~", "F2": "\x1bOQ", "F6": "\x1b[17~", "S-F10": "\x1b[21;2~",
        "Enter": "\r", "Esc": "\x1b", "Up": "\x1b[A", "Down": "\x1b[B", "Right": "\x1b[C", "Left": "\x1b[D",
        "Home": "\x1b[H", "End": "\x1b[F", "PgDn": "\x1b[6~", "PgUp": "\x1b[5~", "Tab": "\t", "S-Tab": "\x1b[Z",
        "BS": "\x7f", "Space": " "}
def ctrl(c): return chr(ord(c.upper()) - 64)

class Win:
    n = 0
    def __init__(self, args=(), w=120, h=30, state=None, config=None,
                 exe=NEW, cwd=None, stdin=None, env=None):
        Win.n += 1
        state = state or f"{R}/state"; config = config or f"{R}/config"; cwd = cwd or R
        self.sock = f"acc{os.getpid()}_{Win.n}"; time.sleep(0)
        e = dict(os.environ, EDE_STATE_DIR=state, XDG_CONFIG_HOME=config, TERM="xterm-256color")
        e.update(LC_ALL="C.UTF-8"); e.update(env or {})
        cmd = " ".join("'" + a.replace("'", "'\\''") + "'" for a in [exe, *args])
        if stdin: cmd = f"{stdin} | {cmd}"
        cmd = f"{cmd}; echo EXIT=$?; sleep 1000"
        self.w, self.h = w, h
        sh = f"/tmp/acc/{self.sock}.sh"; open(sh, "w").write(cmd + "\n")
        subprocess.run(["tmux", "-u", "-L", self.sock, "-f", "/tmp/acc/tmux.conf", "new-session", "-d", "-x", str(w), "-y", str(h),
                        "-c", cwd, "sh", sh], env=e, check=True)
        self.state = state
        atexit.register(self.kill)
    def tm(self, *a): return subprocess.run(["tmux", "-u", "-L", self.sock, *a], capture_output=True, text=True)
    def screen(self, esc=False):
        a = ["capture-pane", "-p", "-t", "0"] + (["-e"] if esc else [])
        return self.tm(*a).stdout.split("\n")[: self.h]
    def text(self): return "\n".join(self.screen())
    def show(self, a=0, b=None): print("\n".join(self.screen()[a:b])); print("." * 20)
    def raw(self, s):
        for i in range(0, len(s), 400):
            self.tm("send-keys", "-t", "0", "-H", *[format(b, "02x") for b in s[i:i+400].encode()])
    def key(self, *ks):
        for k in ks:
            self.raw(KEYS.get(k, k)); time.sleep(0.03)
    def wait(self, t, timeout=20):
        end = time.time() + timeout
        while time.time() < end:
            s = self.text()
            if (t in s) if isinstance(t, str) else t.search(s): return s
            time.sleep(0.02)
        raise AssertionError(f"missing {t!r}\n{self.text()}")
    def gone(self, t, timeout=20):
        end = time.time() + timeout
        while time.time() < end:
            s = self.text()
            if t not in s: return s
            time.sleep(0.02)
        raise AssertionError(f"still {t!r}\n{self.text()}")
    def pos(self, label, row0=0, nth=0):
        c = 0
        for r, l in enumerate(self.screen()):
            if r < row0: continue
            for m in re.finditer(re.escape(label), l):
                if c == nth: return wcswidth(l[:m.start()]) + 1, r + 1
                c += 1
        raise AssertionError(f"no {label!r}\n{self.text()}")
    def mouse(self, x, y, b=0, n=1):
        self.raw(f"\x1b[<{b};{x};{y}M\x1b[<{b};{x};{y}m" * n); time.sleep(0.05)
    def click(self, label, row0=0, nth=0, b=0, n=1, dx=0):
        end = time.time() + 15
        while True:
            alt_ = ">" + label[1:-1] + "<" if label[:1] == "[" and label[-1:] == "]" else None
            try: x, y = self.pos(label, row0, nth); break
            except AssertionError:
                if alt_:
                    try: x, y = self.pos(alt_, row0, nth); break
                    except AssertionError: pass
                if time.time() > end: raise
                time.sleep(0.03)
        self.mouse(x + dx, y, b, n)
    def rclick(self, label, row0=0, nth=0, dx=0): self.click(label, row0, nth, b=2, dx=dx)
    def wheel(self, x, y, down=True, n=1): self.raw(f"\x1b[<{65 if down else 64};{x};{y}M" * n); time.sleep(0.05)
    def resize(self, w, h):
        self.w, self.h = w, h; self.tm("resize-window", "-x", str(w), "-y", str(h)); time.sleep(0.3)
    def status(self): return self.screen()[self.h - 1]
    def strip(self): return self.screen()[0]
    def ready(self, timeout=30): return self.wait("Ready", timeout)
    def settle(self, quiet=0.5, timeout=30):
        end=time.time()+timeout; last=None; since=time.time()
        while time.time()<end:
            t=self.text()
            if t!=last or re.search(r"[↓…] \w+\.", self.strip()): last=t; since=time.time()
            elif time.time()-since>quiet: return t
            time.sleep(0.03)
        raise AssertionError("never settled\n"+self.text())
    def quit(self, answer=None):
        self.key(ctrl("q"))
        return self.wait("EXIT=", 20)
    def kill(self): self.tm("kill-server")
    def menu(self, item):
        """Menu > Tabs > item by keyboard and mouse."""
        self.click("[Menu]"); self.wait("Actions"); time.sleep(0.1)
        self.click("Tabs", row0=2); time.sleep(0.1)
        self.click(item, row0=2, n=2)

if os.environ.get("ACC_NATIVE"):
    import nat
    if nat.MAC: from natmac import B
    else: from natx import B
    Win = nat.native(Win, B)

def fresh():
    import shutil
    if not os.path.exists(f"{R}/.ede-tabs"): subprocess.run(["sh", os.path.dirname(os.path.abspath(__file__)) + "/fixtures.sh", R], check=True, stdout=subprocess.DEVNULL)
    for d in ("state", "config", "state2", "config2"):
        shutil.rmtree(f"{R}/{d}", ignore_errors=True); os.makedirs(f"{R}/{d}", mode=0o700)
def files(*names): return [n if n.startswith("/") else f"{R}/files/{n}" for n in names]
def ok(name, cond, detail=""):
    print(("PASS " if cond else "FAIL ") + name + (f"  {detail}" if detail else ""))
def cfg(text, d="config"):
    os.makedirs(f"{R}/{d}/ede", exist_ok=True); open(f"{R}/{d}/ede/config.toml", "w").write(text)
BIND = '''[keybindings.global]
toggle_pin_tab = ["Alt+p"]
add_tab_to_group = ["Alt+g"]
remove_tab_from_group = ["Alt+u"]
collapse_tab_group = ["Alt+c"]
close_tabs_to_left = ["Alt+l"]
close_tabs_to_right = ["Alt+r"]
tab_context_menu = ["Alt+m"]
[keybindings.dialog]
tab_context_menu = ["Shift+F10", "Alt+m"]
'''
if os.environ.get("ACC_NATIVE") and nat.MAC:
    for k, v in nat.MACNAME.items(): BIND = BIND.replace(f'"Alt+{k}"', f'"{v}"')
def alt(c): return "\x1b" + c
def group(w, name, tab=None):
    """Group the active tab with the bound command."""
    w.raw(alt("g")); w.wait("to a group"); time.sleep(0.05)
    s = w.text()
    import re as _re
    if _re.search(r"[ >] +" + _re.escape(name) + r" +\d+ tabs?", s):
        w.click(name, row0=[i for i,l in enumerate(w.screen()) if "to a group" in l][0] + 1)
        w.key("Enter"); w.wait(f"to {name}")
    else:
        w.click("+ New Group"); w.raw(name); w.key("Enter"); w.wait(f"Created {name}")
def sessions(w):
    end=time.time()+20
    while time.time()<end:
        if "┌ Sessions" in w.text(): return
        s=w.strip(); m=re.search(r"[\]<](?= [\[>]Tabs)", s)
        if m: w.mouse(wcswidth(s[:m.start()])+1,1); time.sleep(.2)
        time.sleep(.03)
    raise AssertionError("no Sessions\n"+w.text())
def switch(w,name):
    sessions(w); w.click(name,row0=1); w.click("[Switch]"); w.gone("┌ Sessions")
def tabs(w):
    end=time.time()+20
    while time.time()<end:
        if "┌ Tabs" in w.text(): return w.text()
        s=w.strip(); m=re.search(r"[\[>]Tabs[\]<]", s)
        if m: w.mouse(wcswidth(s[:m.start()])+2,1); time.sleep(.2)
        time.sleep(.03)
    raise AssertionError("no Tabs\n"+w.text())
def start(names, w=120, h=30, bind=True, **k):
    if bind: cfg(BIND)
    x=Win(files(*names) if names else [], w, h, **k); x.settle(); return x
def pin(w): w.raw(alt("p")); w.wait("inned")
def close_scratch(w):
    w.raw(ctrl("w")); w.wait("Unsaved changes"); w.click("[Discard]"); w.gone("Unsaved changes")

def scroll_to(w, label):
    for _ in range(200):
        if label in w.strip(): return
        b=w.strip(); w.wheel(60,1,False); time.sleep(.03)
        if w.strip()==b: break
    for _ in range(200):
        if label in w.strip(): return
        b=w.strip(); w.wheel(60,1,True); time.sleep(.03)
        if w.strip()==b: break
    raise AssertionError("no "+label+" in strip\n"+w.text())
def sclick(w, label, **k): scroll_to(w,label); w.settle(.15); w.click(label, **k)
