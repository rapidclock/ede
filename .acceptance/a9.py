import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
import glob
# Session 1: a full-ish session of 148 for the refusal
x=Win(sorted(glob.glob(f"{R}/more/b/*"))[:148],100,24); x.wait("needle b 1"); x.settle(); x.quit(); x.kill()
w=start([f"r{i:03d}.rs" for i in range(1,11)])   # Session 2
def body(n): return w.wait(f"needle {n:03d}")
body(1); w.ready(); pin(w); w.settle(.15); w.key("F8")
for n in (2,3): body(n); w.ready(); group(w,"Docs"); w.settle(.15); w.key("F8")
for n in (4,5,6): body(n); w.ready(); group(w,"Build"); w.settle(.15); w.key("F8")
body(7); w.settle(.2)
# unsaved tab in Docs
sclick(w,"r003.rs"); body(3); w.settle(); w.raw("dirty "); w.wait("dirty"); w.settle(.2); sclick(w,"r007.rs"); body(7); w.settle(.2)
def sel(name):
    w.key("Home"); time.sleep(.1)
    for _ in range(40):
        if any(name in l for l in w.screen() if "Selected" in l): return
        w.key("Down"); time.sleep(.05)
    raise AssertionError("cannot select "+name+"\n"+w.text())
tabs(w); w.settle(.2); sel("group Build"); w.click("[Move to Session]"); w.wait("Move group Build · 3 tabs to session"); w.settle(.2); w.show(4,26)
w.click("Session 1",row0=2); w.click("[Move Here]"); w.settle(.4); ok("A9 full session refused", "room for" in w.text() or "150" in w.text(), [l for l in w.screen() if "room" in l or "150" in l]); w.show(4,26); w.key("Esc"); w.settle(.2); ok("A9 cancel returns to the group's row", "Selected: group Build" in w.text())
sel("group Docs"); w.click("[Move to Session]"); w.wait("Move group Docs"); w.click("default",row0=2,n=2); w.gone("Move group"); w.settle(.3); print(w.status()); ok("A9 group with an unsaved tab moved", "Docs" not in w.strip(), w.strip()[:70])
# name collision: make Docs again and move to default
sclick(w,"r007.rs"); body(7); group(w,"Docs"); w.settle(.2); tabs(w); sel("group Docs"); w.click("[Move to Session]"); w.wait("Move group Docs"); w.click("default",row0=2,n=2); w.gone("Move group"); w.settle(.3); print(w.status()); ok("A9 name collision", "Docs (2)" in w.status())
switch(w,"default"); w.settle(.3); print(w.strip()); tabs(w); w.settle(.2); w.show(1,18); w.key("Esc"); w.gone("┌ Tabs")
sclick(w,"r003.rs"); w.wait("dirty"); w.settle(); w.raw("\x1a"); w.settle(.2); w.raw("\x1a"); w.settle(.2); body(3); ok("A9 unsaved text and undo moved along", "dirty" not in w.text(), w.status()[:50]); 
switch(w,"Session 2"); w.settle(.3); print(w.strip())
# single grouped and pinned tabs cannot move
tabs(w); sel("r004.rs"); t=w.text(); ok("A9 no Move for one grouped tab", "[Move" not in t); sel("r001.rs"); ok("A9 no Move for a pinned tab", "[Move" not in w.text()); w.key("Esc"); w.gone("┌ Tabs")
# Close Session, Move All: pinned and grouped scratches
w.raw(ctrl("n")); w.wait("Untitled 1"); w.ready(); w.raw("scratch one"); w.settle(.2); pin(w); w.settle(.2)
w.raw(ctrl("n")); w.wait("Untitled 2"); w.ready(); w.raw("scratch two"); w.settle(.2); group(w,"Build"); w.settle(.2)
w.raw(ctrl("n")); w.wait("Untitled 3"); w.ready(); w.raw("scratch three"); w.settle(.2); print(w.strip())
sessions(w); w.settle(.2); w.click("Session 2",row0=2); w.click("[Close Session]"); w.settle(.3); w.show(4,26); w.click("[Move All]"); w.settle(.3); w.show(4,26); w.click("default",row0=2,n=2); w.settle(.6); w.show(0,6); w.show(-1)
tabs(w); w.settle(.2); w.show(1,24)
