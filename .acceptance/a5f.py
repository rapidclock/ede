import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh(); cfg(BIND)
w=Win([f"{R}/proj"],80,24); w.wait("src"); w.settle()
def openp(n): w.click(n,row0=2,n=2); w.wait(n+" ×"); w.settle(.2)
w.click("> src"); w.wait("main.rs"); w.settle(.2)
for n in ("app.rs","lib.rs","main.rs","ui.rs"): 
    openp(n)
w.show()
w.click("app.rs ×"); w.wait("needle app"); w.ready(); w.raw(alt("g")); w.wait("to a group"); w.raw("Core"); w.key("Enter"); w.wait("Created Core"); w.settle(.2)
w.click("ui.rs ×"); w.wait("needle ui"); w.raw(alt("p")); w.wait("Pinned ui.rs"); w.settle(.2); w.show(0,10)
w.click("Core ▸"); w.wait("Core 1 ▾"); w.settle(.2); ok("A14 pins and groups beside the panel at 80 columns", w.strip().startswith("│▪ui.rs║")); w.show(0,8)
openp2=w.click("app.rs",row0=2,n=2); w.wait("needle app"); w.settle(.2); ok("A5/A14 folder panel expands the group of an open file", "Core ▸" in w.strip(), w.strip())
w.click("Core ▸"); w.wait("Core 1 ▾"); w.click("> docs"); w.wait("notes.md"); w.settle(.2); w.click("notes.md",row0=2,n=2); w.wait("notes.md ×"); w.settle(.2); ok("A14 opening a new file keeps groups collapsed", "Core 1 ▾" in w.strip()); w.show(0,12)
