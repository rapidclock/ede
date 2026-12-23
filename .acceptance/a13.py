import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
# mouse never used here: Menu (F2), bindings, Tabs pane only
w=start([f"r{i:03d}.rs" for i in range(1,9)])
def body(n): return w.wait(f"needle {n:03d}")
def act(item):
    w.key("F2"); w.wait("Actions"); w.settle(.1)
    for _ in range(12):
        l=[l for l in w.screen()[2:] if re.search(r"[›>]Tabs", l)]
        if l: break
        w.key("Down"); time.sleep(.05)
    w.key("Right"); time.sleep(.05)
    for _ in range(20):
        if f">{item}<" in w.text(): break
        w.key("Down"); time.sleep(.05)
    else: raise AssertionError("no "+item+"\n"+w.text())
    w.key("Enter")
body(1); act("Pin / Unpin Tab"); w.wait("Pinned r001.rs"); w.settle(.2); ok("A13 pin", "▪r001.rs" in w.strip())
w.key("F8"); body(2); w.settle(.2); act("Add Tab to Group"); w.wait("to a group"); w.raw("Docs"); w.key("Enter"); w.wait("Created Docs"); w.settle(.2); w.key("F8"); body(3); w.settle(.2); act("Add Tab to Group"); w.wait("to a group"); w.key("Enter"); w.wait("to Docs"); w.settle(.2); ok("A13 group", True)
act("Collapse Tab Group"); w.wait("Docs 2 ▾"); w.settle(.2); ok("A13 collapse", True, w.strip()[:60])
act("Tabs"); w.wait("┌ Tabs"); w.settle(.2); w.key("Home"); w.key("Down","Down","Down"); w.settle(.2); print([l for l in w.screen() if "Selected" in l]); w.key("Enter"); w.gone("┌ Tabs"); w.settle(.2); ok("A13 expand from the pane", "Docs ▸" in w.strip(), w.strip()[:60])
act("Remove Tab from Group"); w.wait("Removed"); w.settle(.2); ok("A13 remove from group", True, w.status()[:50])
act("Tab Context Menu"); w.wait("┌────"); w.settle(.2); w.show(0,9); w.key("Down"); w.key("Enter"); w.settle(.2); print([l for l in w.screen() if "to a group" in l]); w.key("Esc"); w.settle(.2)
w.key("F8"); w.settle(.2); print(w.screen()[2]); act("Close Tabs to the Left"); w.settle(.3); print(w.status()[:60]); act("Close Tabs to the Right"); w.wait("Closed"); w.settle(.2); print(w.strip(), w.status()[:50])
# pane by keyboard: buttons with Tab
act("Tabs"); w.wait("┌ Tabs"); w.settle(.2); w.key("Home"); 
while "Selected: group" not in w.text(): w.key("Down"); time.sleep(.05)
def press(b):
    for _ in range(12):
        if f">{b}<" in w.text(): break
        w.key("Tab"); time.sleep(.05)
    else: raise AssertionError(b+"\n"+w.text())
    w.key("Enter")
press("Rename Group"); w.wait("Rename group"); w.raw("Papers"); w.key("Enter"); w.wait("Renamed Docs to Papers"); w.settle(.2); ok("A13 rename by keyboard", True)
press("Ungroup All"); w.wait("Ungrouped Papers"); w.settle(.2); ok("A13 ungroup all by keyboard", True)
w.key("Home"); time.sleep(.1); w.key("Tab"); press("Unpin All"); w.wait("Unpinned"); w.settle(.2); ok("A13 unpin all by keyboard", True); w.show(2,14)
w.key("S-F10"); time.sleep(.3); print("┌───" in w.text())
