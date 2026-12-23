import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
a=start([f"r{i:03d}.rs" for i in range(1,11)])
b=Win([],120,30); b.wait("New Scratch"); switch(b,"Session 1"); b.settle()
def body(w,n): return w.wait(f"needle {n:03d}")
sclick(b,"r010.rs"); body(b,10); b.ready(); b.raw("typing "); b.wait("typing"); b.key("Down","Down","Right"); b.settle(.2)
cur=lambda w: w.tm("display-message","-p","#{cursor_x},#{cursor_y}").stdout.strip()
c0=cur(b)
def both(what, f, cond):
    f(); t=time.time()
    while time.time()-t<5:
        if cond(b.strip()): break
        time.sleep(.01)
    el=time.time()-t
    if not cond(b.strip()):
        # The change can be scrolled out of view there.
        b.wheel(60,1,False,40); b.settle(.2)
    ok(f"A10 {what} shows in the other window", cond(b.strip()), f"{el:.2f}s  {b.strip()[:80]}")
    ok(f"A10 {what}: caret, text", "typing // needle 010" in b.text() and cur(b)==c0, cur(b))
body(a,1); a.ready()
b.wheel(40,1,False,12); 
both("pin", lambda: pin(a), lambda s: "▪r001.rs║" in s)
a.key("F8"); body(a,2); a.settle(.2)
both("group", lambda: group(a,"Docs"), lambda s: "Docs ▸" in s)
a.key("F8"); body(a,3); a.settle(.2); group(a,"Docs"); a.settle(.2); a.key("F8"); body(a,4); a.settle(.2); group(a,"Build"); a.settle(.2)
b.settle(.3); sclick(b,"Docs ▸"); b.wait("Docs 2 ▾"); ok("A10 collapsed only there", "Docs ▸" in a.strip()); c0=cur(b)
def rename():
    tabs(a); a.settle(.2); a.key("Home"); time.sleep(.1)
    while "group Docs" not in a.text(): a.key("Down"); time.sleep(.05)
    a.click("[Rename Group]"); a.wait("Rename group"); a.raw("Papers"); a.key("Enter"); a.wait("Renamed"); a.key("Esc"); a.gone("┌ Tabs")
both("rename", rename, lambda s: "Papers 2 ▾" in s); ok("A10 stays collapsed after rename", "Papers 2 ▾" in b.strip())
a.settle(.2); sclick(a,"r003.rs"); body(a,3)
both("ungroup", lambda: a.raw(alt("u")), lambda s: "Papers 1 ▾" in s and "r003" in s)
def closeit(): sclick(a,"r005.rs"); body(a,5); a.settle(.2); a.raw(ctrl("w"))
both("close", closeit, lambda s: "r005" not in s and "r006" in s)
def move():
    tabs(a); a.settle(.2); a.key("Home"); time.sleep(.1)
    while "Selected: r006.rs" not in a.text(): a.key("Down"); time.sleep(.05)
    a.click("[Move to Session]"); a.wait("default"); a.click("default",row0=2,n=2); a.gone("Move to session")
both("move", move, lambda s: "r006" not in s and "r007" in s)
# type in b while a pins
import threading
a.settle(.2); sclick(a,"r008.rs"); body(a,8); a.settle(.2); b.key("Home"); 
# One keyboard: type in b right after each change in a, which arrives meanwhile.
for part in ("abcd","efgh","ijkl","mnop","qrst","uvwxyz"):
    a.raw(alt("p")); time.sleep(.05)
    for ch in part: b.raw(ch); time.sleep(.06)
    time.sleep(.3)
b.settle(.3); b.show(0,7); ok("A10 typing during peer pins loses nothing", "abcdefghijklmnopqrstuvwxyz" in b.text())
# different collapsed groups, quit both, relaunch
a.settle(.3); print("a:",a.strip()); 
scroll_to(a,"Build ▸"); a.click("Build ▸"); a.wait("Build 1 ▾"); a.settle(.2); print("a:",a.strip()); print("b:",b.strip())
a.quit(); b.raw(ctrl("q")); b.wait("Unsaved changes"); b.click("[Discard]"); b.wait("EXIT=")
c=Win([],120,30); c.wait("needle 006"); switch(c,"Session 1"); c.settle(.3); print("relaunch:",c.strip()); ok("A10 starting state is what the last window to quit had", "Papers 1 ▾" in c.strip() and "Build ▸" in c.strip())
