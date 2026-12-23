import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
w=start([f"r{i:03d}.rs" for i in range(1,11)])
def body(n): return w.wait(f"needle {n:03d}")
def items():
    s=w.screen(); t=[i for i,l in enumerate(s) if "┌────" in l]; i=t[0]; c=s[i].index("┌"); out=[]
    for l in s[i+1:]:
        if l[c:c+1]=="└": break
        out.append(l[c+1:l.index("│",c+1)].strip(" >"))
    return out
def menu_at(f):
    f(); w.wait("┌────"); w.settle(.15); r=items(); return r
body(1); w.ready(); pin(w); w.settle(.15); w.key("F8")
for n in (2,3,4): body(n); w.ready(); group(w,"Docs"); w.settle(.15); w.key("F8")
body(5); w.settle(.2); scroll_to(w,"Docs"); w.settle(.2); print(w.strip())
def esc(): w.key("Esc"); w.gone("┌────"); w.settle(.1)
r=menu_at(lambda: w.rclick("▪r001.rs")); w.show(0,8); ok("A8 pinned heading", r==["Unpin Tab","Close Tab"], str(r)); esc()
r=menu_at(lambda: w.rclick("r003.rs")); ok("A8 grouped heading", r==["Add to Another Group…","Remove from Group","Close Tab","Close Tabs to the Left","Close Tabs to the Right"], str(r)); w.show(0,10); esc()
r=menu_at(lambda: w.rclick("r002.rs")); ok("A8 first in its group", r==["Add to Another Group…","Remove from Group","Close Tab","Close Tabs to the Right"], str(r)); esc()
r=menu_at(lambda: w.rclick("r005.rs ×",dx=8)); ok("A8 on the × of an ungrouped tab", r==["Pin Tab","Add to Group…","Close Tab","Close Tabs to the Right"], str(r)); esc()
r=menu_at(lambda: w.rclick("Docs ▸")); ok("A8 chip", r==["Collapse Group","Rename Group…","Ungroup All","Close Group"], str(r)); w.click("Collapse Group"); w.wait("Docs 3 ▾"); w.settle(.2)
r=menu_at(lambda: w.rclick("Docs 3 ▾")); ok("A8 collapsed chip", r[0]=="Expand Group", str(r)); w.click("Expand Group"); w.wait("Docs ▸"); body(2); w.settle(.2)
# dirty 6 and 8, close to the right of 5, cancel midway
for n in (7,9): sclick(w,f"r{n:03d}.rs"); body(n); w.ready(); w.raw("dirty "); w.wait("dirty"); w.settle(.2)
scroll_to(w,"r005.rs"); w.settle(.2); w.rclick("r005.rs"); w.wait("Close Tabs to the Right"); w.click("Close Tabs to the Right"); w.wait("Unsaved changes"); w.settle(.2); w.show(5,10); w.click("[Discard]"); w.wait("r009"); w.wait("4 of 5"); w.click("[Cancel]"); w.gone("Unsaved"); w.settle(.3)
tabs(w); w.settle(.2); w.show(2,20); t=w.text(); ok("A8 cancel midway: closed 6 7 8, kept 9 10 and other sections", all(x not in t for x in("r006","r007","r008")) and all(x in t for x in ("r001","r002","r003","r004","r005","r009","r010"))); w.key("Esc"); w.gone("┌ Tabs")
# Left from a grouped tab
scroll_to(w,"r004.rs"); w.settle(.2); w.rclick("r004.rs"); w.wait("Close Tabs to the Left"); w.click("Close Tabs to the Left"); w.wait("Closed 2 tabs"); w.settle(.2); tabs(w); w.settle(.2); t=w.text(); ok("A8 left of a grouped tab stays in the group", "r002" not in t and "r003" not in t and all(x in t for x in("r001","r004","r005","r009","r010")))
# Shift+F10
w.key("Home"); w.key("Down"); w.settle(.1); print([l for l in w.screen() if "Selected" in l]); w.key("S-F10"); w.wait("┌────"); w.settle(.2); w.show(2,14); ok("A8 Shift+F10 in the pane", items()==["Unpin Tab","Close Tab"], str(items())); w.key("Down"); w.key("Enter") if False else esc()
w.rclick("Docs",row0=2); w.wait("┌────"); w.settle(.2); print(items()); esc()
w.rclick("r009.rs",row0=2); w.wait("┌────"); w.settle(.2); print(items()); ok("A8 pane row menu", items()==["Pin Tab","Add to Group…","Close Tab","Close Tabs to the Left","Close Tabs to the Right"]); w.click("Pin Tab"); w.wait("Pinned r009.rs"); w.settle(.2); ok("A8 the pane stays after a menu action","┌ Tabs" in w.text()); w.show(2,16)
