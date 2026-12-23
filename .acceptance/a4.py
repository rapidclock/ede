import sys, glob; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
fs=[f"r{i:03d}.rs" for i in range(1,8)]
w=start(fs)
def body(n): return w.wait(f"needle {n:03d}")
for n in (1,2): body(n); w.ready(); group(w,"Docs"); w.settle(.15); w.key("F8")
for n in (3,4,5): body(n); w.ready(); group(w,"Build"); w.settle(.15); w.key("F8")
body(6); w.settle(); print(w.strip()); print(w.screen()[1])
# collapse a group that is not active
w.click("Docs ▸"); w.wait("Docs 2 ▾"); ok("A4 collapse other group keeps the active tab", "needle 006" in w.text()); print(w.strip())
# expand shows first tab
w.click("Docs 2 ▾"); w.wait("Docs ▸"); body(1); ok("A4 expand shows the first tab", True)
# collapse the active group -> next visible after the group
w.click("Docs ▸"); body(3); ok("A4 collapsing the active group shows the next visible tab", True, w.status()[:50])
w.click("Build ▸"); body(6); ok("A4 next after Build is the first ungrouped", True)
seen=[]
for i in range(4): w.key("F8"); time.sleep(.2); seen.append(re.search(r"needle (\d+)",w.text())[1])
ok("A4 F8 over collapsed groups wraps", seen==["007","006","007","006"], str(seen))
seen=[]
for i in range(3): w.key("F7"); time.sleep(.2); seen.append(re.search(r"needle (\d+)",w.text())[1])
ok("A4 F7 over collapsed groups wraps", seen==["007","006","007"], str(seen))
# group the last two, collapse everything -> empty screen
w.settle(); 
for n in (7,6): body(n); group(w,"Rest"); w.settle(.15); w.key("F8"); time.sleep(.2)
w.settle(.2); print(w.strip())
w.raw(alt("c")); w.wait("New Scratch"); w.show(0,5); w.show(-2); ok("A4 empty screen, no error", "Open File" in w.text() and "Details" not in w.text())
w.raw("typed"); time.sleep(.2); w.raw(ctrl("s")); time.sleep(.2); w.raw(alt("p")); time.sleep(.2); print("after typing/save/pin:", w.status()[:80])
# recover: New Scratch
w.raw(ctrl("n")); w.wait("Untitled 1"); w.settle(.2); print(w.strip()); ok("A4 recover with New Scratch", "▾" in w.strip())
close_scratch(w); w.wait("New Scratch"); ok("A4 closing it returns to the empty screen",True)
# recover: Open File
w.raw(ctrl("o")); w.wait("Open file"); time.sleep(.2); w.click("Path",dx=8); w.key(*["BS"]*60); w.raw(f"{R}/more/extra.txt"); time.sleep(.3); w.key("Enter"); w.wait("one too many"); ok("A4 recover with Open File", True); w.settle(.2); print(w.strip())
w.raw(ctrl("w")); w.wait("New Scratch")
# recover: Tabs pane
tabs(w); w.click("r004.rs",row0=2,n=2); body(4); w.settle(.2); print(w.strip()); ok("A4 recover with the Tabs pane expands its group", "Build ▸" in w.strip() and "Docs 2 ▾" in w.strip())
