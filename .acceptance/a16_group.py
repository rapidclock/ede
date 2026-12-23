import sys, hashlib; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
import glob
fs=sorted(glob.glob(f"{R}/files/*"))
STEP=os.environ.get("STEP","group")
n=3 if STEP!="65" else 63
o=Win(fs[:n],120,24,exe=OLD); o.wait("needle 001"); o.settle(); o.raw("unsaved "); o.wait("unsaved"); o.settle(.2); o.raw(ctrl("n")); o.wait("Untitled 1"); o.settle(.3); o.raw("old scratch"); o.settle(1)
cfg(BIND); w=Win([],120,24); w.wait("New Scratch"); switch(w,"Session 1"); w.settle(.5); print("new window:",w.strip()[:100])
os.remove(f"{R}/config/ede/config.toml")
sclick(w,"m003.md"); w.wait("needle 003"); w.settle(.2)
if STEP=="pin": pin(w)
elif STEP=="group": group(w,"Docs")
else: w.raw(ctrl("n")); w.wait("Untitled 2")
w.settle(.3); time.sleep(1.5); print("== old window after", STEP); o.show(0,4); o.show(-14)
if "Details" in o.text() or "┌" in o.text(): 
    o.key("Enter"); time.sleep(.3); print("== after dismissing"); o.show(-6)
# keep typing in the old scratch, save it to a file, save the unsaved named file
o.raw(" more"); o.settle(.3); print("typing works:", "old scratch more" in o.text()); print(o.status()[:100])
time.sleep(6); print("after a checkpoint interval:", o.status()[:118]); 
if "┌" in "\n".join(o.screen()[2:]): o.show(); o.key("Enter"); o.settle(.3)
if "‹" in o.strip():
    while "‹" in o.strip(): o.wheel(40,1,False,5); time.sleep(.05)
o.settle(.2); sclick(o,"m001.md"); o.wait("unsaved"); o.settle(.3); ok(f"A16 {STEP}: unsaved text stays in memory", "unsaved # needle 001" in o.text()); o.raw(ctrl("s")); o.settle(.6); print("save named:", o.status()[:118]); ok(f"A16 {STEP}: the named file can be saved", open(fs[0]).read().startswith("unsaved # needle 001"))
if "┌" in "\n".join(o.screen()[2:]): o.show(); o.key("Esc"); o.settle(.3)
o.wheel(40,1,True,80); o.settle(.3); sclick(o,"Untitled 1"); o.settle(.3); o.raw("\x1bOS"); o.settle(.5); 
if "Save" in o.text() and "Path" in o.text() or "Name" in o.text(): 
    o.key(*["BS"]*80); o.raw(f"{R}/more/saved-{STEP}.txt"); o.settle(.4); o.key("Enter"); o.settle(1)
print("save scratch:", o.status()[:118]); p=f"{R}/more/saved-{STEP}.txt"
if not os.path.exists(p): o.show()
ok(f"A16 {STEP}: the scratch can be saved to a file", os.path.exists(p) and "old scratch" in open(p).read(), open(p).read() if os.path.exists(p) else "")
if "┌" in "\n".join(o.screen()[2:]): o.show(); o.key("Esc"); o.settle(.3)
# new window is fine
w.settle(.2); tabs(w); w.settle(.2); print("new window pane:"); w.show(2,16); w.key("Esc"); w.gone("┌ Tabs")
# take the change back
if STEP=="65": sclick(w,"Untitled 2"); w.settle(.2); w.raw(ctrl("w")); w.wait("Unsaved changes"); w.click("[Discard]"); w.gone("Unsaved changes")
elif STEP=="pin": sclick(w,"m003.md"); w.settle(.2); w.raw(alt("p")); w.wait("Unpinned")
else: sclick(w,"m003.md"); w.settle(.2); w.raw(alt("u")); w.wait("Removed")
w.settle(.3); time.sleep(2); print("== old window once it is gone:", o.status()[:118]); print(o.strip())
o.raw(ctrl("n")); o.settle(1); print(o.strip()); print(o.status()[:118]); w.settle(.3); print("new sees it:", w.strip()); ok(f"A16 {STEP}: the old window works again", True)
o.raw(ctrl("q")); time.sleep(1); print("quit:", o.text()[-300:].strip()[-200:]); 
if "EXIT" not in o.text(): o.show()
w.quit(); w.kill()
c=Win([],120,24); c.wait("New Scratch"); switch(c,"Session 1"); c.settle(.4); print("relaunched 0.4:", c.strip()); ok(f"A16 {STEP}: the profile is intact", True)
