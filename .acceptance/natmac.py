"""Quartz events on Terminal.app and iTerm2."""
import os, subprocess, time
import Quartz as Q
from nat import KIND, STYLE
CODES = {"F1": 122, "F2": 120, "F3": 99, "F4": 118, "F5": 96, "F6": 97, "F7": 98, "F8": 100, "F9": 101, "F10": 109, "F12": 111, "Enter": 36, "Esc": 53,
         "Up": 126, "Down": 125, "Right": 124, "Left": 123, "Home": 115, "End": 119, "PgUp": 116, "PgDn": 121, "Tab": 48, "BS": 51, "Space": 49}
LET = dict(zip("asdfghzxcv", range(10)))
LET.update(dict(b=11, q=12, w=13, e=14, r=15, y=16, t=17, o=31, u=32, i=34, p=35, l=37, j=38, k=40, n=45, m=46))
SHIFT, CTRL, OPT, FN = Q.kCGEventFlagMaskShift, Q.kCGEventFlagMaskControl, Q.kCGEventFlagMaskAlternate, Q.kCGEventFlagMaskSecondaryFn
A = "Terminal" if KIND == "Terminal" else "iTerm2"
CMD = Q.kCGEventFlagMaskCommand
def windows():
    """The terminal's windows, front to back: (id, (left, top, width, height))."""
    got = Q.CGWindowListCopyWindowInfo(Q.kCGWindowListOptionOnScreenOnly | Q.kCGWindowListExcludeDesktopElements, Q.kCGNullWindowID)
    r = []
    for i in got:
        b = i["kCGWindowBounds"]
        if i.get("kCGWindowOwnerName") in (A, "iTerm") and i["kCGWindowLayer"] == 0 and b["Height"] > 90 and b["Width"] > 200:
            r.append((i["kCGWindowNumber"], tuple(int(b[k]) for k in ("X", "Y", "Width", "Height"))))
    return r
def post(e): Q.CGEventPost(Q.kCGHIDEventTap, e); time.sleep(.008)
class B:
    last = None; n = 0
    @staticmethod
    def ctl(w, s):
        with open(w.log + ".ctl", "a") as f: f.write(s)
    @staticmethod
    def open(w, sh):
        before = {i for i, _ in windows()}
        c = sh[:-3] + ".command"; open(c, "w").write(f"#!/bin/sh\nexec sh {sh}\n"); os.chmod(c, 0o755)
        subprocess.run(["open", "-a", "Terminal" if KIND == "Terminal" else "/Applications/iTerm.app", c], check=True)
        end = time.time() + 40
        while time.time() < end:
            new = [i for i, _ in windows() if i not in before]
            if new and os.path.getsize(w.log + ".out"): break
            time.sleep(.1)
        else:
            subprocess.run(["screencapture", "-x", f"{os.path.dirname(w.log)}/{KIND}-noopen.png"]); raise RuntimeError(f"no window: {windows()} {before}")
        w.id = new[0]; k = B.n % 2; B.n += 1
        # The second window is that much further to the right, so that the place
        # where title() clicks shows beside the first one, too.
        B.ctl(w, f"\x1b[3;{8 + (140 if KIND == 'iTerm2' else 60) * k};{34 + 90 * k}t"); B.last = w; time.sleep(.5)
    @staticmethod
    def bounds(w):
        for i, (l, t, wd, h) in windows():
            if i == w.id: return l, t, l + wd, t + h
        raise RuntimeError(f"window {w.id} is gone: {windows()}")
    @staticmethod
    def size(w): l, t, r, b = B.bounds(w); return r - l, b - t
    @staticmethod
    def title(w):
        l, t, r, _ = B.bounds(w); p = (r - 90 if KIND == 'iTerm2' else r - 30, t + 10)
        B.ev(Q.kCGEventLeftMouseDown, p, 0); B.ev(Q.kCGEventLeftMouseUp, p, 0); time.sleep(.3)
    asked = 0
    @staticmethod
    def prompt():
        """Refuse a permission that macOS asks for: its window takes all input."""
        if time.time() - B.asked < .7: return
        B.asked = time.time()
        for i in Q.CGWindowListCopyWindowInfo(Q.kCGWindowListOptionOnScreenOnly, Q.kCGNullWindowID):
            b = i["kCGWindowBounds"]
            if i.get("kCGWindowOwnerName") in ("UserNotificationCenter", "UserNotificationCenterAgent", "CoreServicesUIAgent") and b["Height"] > 120:
                p = b["X"] + .27 * b["Width"], b["Y"] + .87 * b["Height"]; print("(prompt refused)", dict(b))
                B.ev(Q.kCGEventMouseMoved, p, 0); time.sleep(.2); B.ev(Q.kCGEventLeftMouseDown, p, 0); time.sleep(.05); B.ev(Q.kCGEventLeftMouseUp, p, 0); time.sleep(.6); B.last = None
    @staticmethod
    def front(w):
        B.prompt()
        if B.last is w: return
        for _ in range(4):
            if windows()[0][0] == w.id: break
            B.ctl(w, "\x1b[5t"); time.sleep(.5)
            # The right end of its title shows beside the other window.
            if windows()[0][0] != w.id: B.title(w)
        else: raise RuntimeError(f"cannot raise the window {w.id}: {windows()}")
        # A raised window takes the keyboard with a click on its title.
        B.title(w); B.last = w
    @staticmethod
    def at(w, x, y):
        if getattr(w, "org", None) is None or time.time() - w.org[2] > 3: l, t, _, _ = B.bounds(w); w.org = (l, t, time.time())
        return w.org[0] + x, w.org[1] + y
    @staticmethod
    def ev(kind, p, b, clicks=1):
        e = Q.CGEventCreateMouseEvent(None, kind, p, b); Q.CGEventSetIntegerValueField(e, Q.kCGMouseEventClickState, clicks); Q.CGEventSetFlags(e, 0); post(e)
    @staticmethod
    def click(w, x, y, b, n):
        B.front(w); p = B.at(w, x, y); B.ev(Q.kCGEventMouseMoved, p, 0); time.sleep(.03)
        d, u, k = (Q.kCGEventLeftMouseDown, Q.kCGEventLeftMouseUp, 0) if b == 0 else (Q.kCGEventRightMouseDown, Q.kCGEventRightMouseUp, 1)
        for i in range(n): B.ev(d, p, k, i + 1); time.sleep(.02); B.ev(u, p, k, i + 1); time.sleep(.04)
    @staticmethod
    def wheel(w, x, y, down, n):
        B.front(w); B.ev(Q.kCGEventMouseMoved, B.at(w, x, y), 0); time.sleep(.03)
        for _ in range(n): post(Q.CGEventCreateScrollWheelEvent(None, Q.kCGScrollEventUnitLine, 1, -1 if down else 1)); time.sleep(.015)
    @staticmethod
    def key(w, k):
        B.front(w); f = 0
        while len(k) > 2 and k[1] == "-": f |= {"S": SHIFT, "C": CTRL, "A": OPT}[k[0]]; k = k[2:]
        c = CODES.get(k); c = LET[k.lower()] if c is None else c
        if k in CODES and (k[0] == "F" or k in ("Up", "Down", "Left", "Right", "Home", "End", "PgUp", "PgDn")): f |= FN
        for d in (True, False): e = Q.CGEventCreateKeyboardEvent(None, c, d); Q.CGEventSetFlags(e, f); post(e)
        time.sleep(.02)
    @staticmethod
    def type(w, s):
        B.front(w)
        for ch in s:
            for d in (True, False): e = Q.CGEventCreateKeyboardEvent(None, 0, d); Q.CGEventSetFlags(e, 0); Q.CGEventKeyboardSetUnicodeString(e, len(ch), ch); post(e)
    @staticmethod
    def resize(w, c, r): B.ctl(w, f"\x1b[8;{r};{c}t"); w.org = None
    @staticmethod
    def shot(w, f):
        B.front(w); time.sleep(.25); l, t, r, b = B.bounds(w); subprocess.run(["screencapture", "-x", "-R", f"{l},{t},{r-l},{b-t}", f])
    @staticmethod
    def rootshot(w, f): subprocess.run(["screencapture", "-x", f])
    @staticmethod
    def close(w):
        subprocess.run(["pkill", "-f", w.name]); end = time.time() + 1.5
        here = lambda: any(i == w.id for i, _ in windows())
        while time.time() < end and here(): time.sleep(.1)
        if here():
            try:
                B.last = None; B.front(w)
                for d in (True, False): e = Q.CGEventCreateKeyboardEvent(None, LET["w"], d); Q.CGEventSetFlags(e, CMD if d else 0); post(e)
                time.sleep(.4)
            except Exception as e: print("close:", e)
        if B.last is w: B.last = None
