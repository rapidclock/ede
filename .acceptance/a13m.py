import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh(); src=open("/tmp/acc/a13.py").read()
KEY = "Alt+x"
if os.environ.get("ACC_NATIVE"):
    import nat
    if nat.MAC: KEY = nat.MACNAME["x"]
BIND = BIND.replace("[keybindings.dialog]", f'mouse_capture = ["{KEY}"]\n[keybindings.dialog]')
import drv; drv.BIND = BIND
_start = drv.start
def start(*a, **k):
    w=_start(*a, **k); w.raw(alt("x")); w.settle(.3); print("capture:", w.status()[:80])
    s=w.strip(); w.mouse(20,1); w.settle(.3); w.rclick("r003.rs"); time.sleep(.5)
    if hasattr(w, "b"): w.shot("a13m-menu"); w.b.key(w, "Esc"); time.sleep(.4)  # the terminal's own menu
    w.settle(.3); ok("A13 with capture off the mouse does nothing", w.strip()==s and "Pin Tab" not in w.text()); return w
exec(compile(src.replace("from drv import *",""), "a13", "exec"))
