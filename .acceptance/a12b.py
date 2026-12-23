import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
# a profile written by 0.3.2: folder session, two sessions, scratch, order
o=Win(files("r003.rs","r001.rs","r002.rs"),120,24,exe=OLD); o.wait("needle 003"); o.settle(); o.raw(ctrl("n")); o.wait("Untitled 1"); o.settle(.3); o.raw("old scratch"); o.settle(.3); o.quit(); o.kill()
o=Win([f"{R}/proj"],120,24,exe=OLD); o.wait("src"); o.settle(); o.click("> src"); o.wait("main.rs"); o.click("main.rs",row0=2,n=2); o.wait("needle main"); o.settle(.3); o.quit(); o.kill()
w=start([],120,24); w.wait("New Scratch"); switch(w,"Session 1"); w.settle(.4); print(w.strip()); ok("A12 0.4.0 opens a profile last written by 0.3.2", "old scratch" in w.text() and re.search(r"r003.*r001.*r002.*Untitled 1",w.strip()) is not None)
switch(w,"proj"); w.settle(.4); w.show(0,8); ok("A12 with its folder session", "main.rs ×" in w.strip()); pin(w); ok("A12 and can pin there", "▪main.rs" in w.strip())
