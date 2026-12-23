import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
fs=[f"r{i:03d}.rs" for i in range(1,11)]
W,H=int(os.environ.get("AW",120)),int(os.environ.get("AH",30))
w=start(fs,120,30)
def body(n): return w.wait(f"needle {n:03d}")
body(1); w.ready(); pin(w); w.settle(.15); w.key("F8")
body(2); pin(w); w.settle(.15); w.key("F8")
for n in (3,4): body(n); w.ready(); group(w,"Docs"); w.settle(.15); w.key("F8")
for n in (5,6,7): body(n); w.ready(); group(w,"Build"); w.settle(.15); w.key("F8")
body(8); sclick(w,"Docs ▸"); w.settle(.2)
if (W,H)!=(120,30): w.resize(W,H); w.settle(.2)
def buttons(): 
    s=[l for l in w.screen()]; i=[k for k,l in enumerate(s) if "[Back]" in l or ">Back<" in l][0]
    j=i
    out=[]
    for l in s[i-3:i+1]: out+=re.findall(r"[\[>]([A-Z][A-Za-z ]+?)[\]<]", l)
    return [b for b in out if b not in("Session 1","Tabs","Menu","Quit")]
tabs(w); w.settle(.2); w.show()
def sel(name):
    for _ in range(40):
        t=[l for l in w.screen() if "Selected" in l or "└ " in l]
        if any(name in l for l in t if "Selected" in l): return
        w.key("Down"); time.sleep(.05)
    raise AssertionError("cannot select "+name+"\n"+w.text())
w.key("Home"); time.sleep(.1); 
want={"Pinned":["Back","Unpin All","Close Pinned"],"r001.rs":["Back","Details","Unpin","Close"],"Docs":["Back","Rename Group","Ungroup All","Move to Session","Close Group"],"r003.rs":["Back","Details","Add to Group","Ungroup","Close"],"r008.rs":["Back","Details","Pin","Add to Group","Move to Session","Close"]}
for n,b in want.items():
    sel(n); time.sleep(.1); g=buttons(); ok(f"A6 buttons on {n}", g==b if W>=76 else len(g)==len(b), str(g))
    if (W,H)==(40,8): w.show()
w.key("Home"); time.sleep(.1); sel("r008.rs")
w.click("[Details]") if W>=76 else w.click("[Det"); w.wait("Close"); w.settle(.2); w.show(0,12); ok("A6 Details", "r008.rs" in w.text()); w.key("Esc"); w.settle(.2); ok("A6 Details returns to the pane", "┌ Tabs" in w.text())
# Enter switches into the collapsed group
w.key("Home"); time.sleep(.1); sel("r004.rs"); w.key("Enter"); w.gone("┌ Tabs"); body(4); ok("A6 Enter switches", True)
tabs(w); w.settle(.2); ok("A6 the pane opens on the active tab", "Selected: r004.rs" in w.text())
w.key("Home"); time.sleep(.1); sel("Build"); w.key("Enter"); time.sleep(.2); ok("A6 Enter on a group does nothing", "┌ Tabs" in w.text() and "needle 004" in w.text() or W<100)
sel("r005.rs"); w.click("r005.rs",row0=2 if H>8 else 1,n=2); w.gone("┌ Tabs"); body(5); ok("A6 double-click switches", True)
# rename
tabs(w); w.key("Home"); time.sleep(.1); sel("Docs"); w.click("[Rename Group]") if W>=76 else w.click("[Ren"); w.wait("Rename group"); w.settle(.2); w.show(5,16) if H>8 else w.show(); w.raw("Build"); w.key("Enter"); w.settle(.2); ok("A6 rename to a taken name is refused", "already exist" in w.text() or "exists" in w.text());
if H==8: w.show()
w.key(*["BS"]*5); w.raw("Documentation"); w.key("Enter"); w.wait("Renamed Docs to Documentation" if W>=60 else "Renamed"); ok("A6 rename", True)
w.settle(.2); ok("A6 the pane stays open after Rename","┌ Tabs" in w.text())
w.click("[Ungroup All]") if W>=76 else w.click("[Ungr"); w.wait("Ungrouped Doc"); w.settle(.2); ok("A6 Ungroup All", " Documentation  ·" not in w.text(), w.status()[:50]); w.show()
w.key("Home"); time.sleep(.1); w.click("[Unpin All]") if W>=76 else w.click("[Unpin"); w.wait("Unpinned 2 tabs"); w.settle(.2); ok("A6 Unpin All", "▪ Pinned" not in w.text()); w.show(0,14)
# pin two again, close pinned
sel("r001.rs"); w.click("[Pin]"); w.wait("Pinned r001"); w.settle(.2); w.key("Home"); time.sleep(.1); sel("Pinned"); w.click("[Close Pinned]") if W>=76 else w.click("[Close"); w.gone("┌ Tabs"); w.settle(.3); ok("A6 Close Pinned", "r001" not in w.strip() and "▪" not in w.strip(), w.strip()); 
tabs(w); w.key("Home"); time.sleep(.1); sel("Build"); w.click("[Close Group]") if W>=76 else w.click("[Close"); w.gone("┌ Tabs"); w.settle(.3); ok("A6 Close Group", "Build" not in w.text() and "r005" not in w.text(), w.strip())
