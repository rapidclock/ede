import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
w=start([f"r{i:03d}.rs" for i in range(1,11)])
def body(n): return w.wait(f"needle {n:03d}")
body(1); w.ready(); pin(w); w.settle(.15); w.key("F8")
for n in (2,3): body(n); w.ready(); group(w,"Docs"); w.settle(.15); w.key("F8")
body(4); w.settle(.2)
def btns():
    s=w.screen(); i=[k for k,l in enumerate(s) if re.search(r"[\[>]Back[\]<]",l)][0]
    return re.findall(r"[\[>]([A-Z][A-Za-z ]+?(?: \d+)?)[\]<]", " ".join(s[i-1:i+1]))
def box(n): return re.search(r"\[(.)\].*"+re.escape(n), "\n".join(w.screen()[2:]))[1]
tabs(w); w.settle(.2); w.key("Space"); w.wait("Multi Select: On"); w.settle(.15); w.show()
ok("A7 Space turns Multi Select on and checks the row", box("r004.rs")=="x", str(btns()))
w.key("Down"); w.key("Enter"); w.settle(.15); ok("A7 Enter checks", box("r005.rs")=="x" and "Selected: 2 tabs" in w.text())
w.click("r006.rs",row0=2); w.settle(.15); ok("A7 click checks", box("r006.rs")=="x", str(btns()))
ok("A7 buttons for ungrouped", btns()==["Back","Pin","Add to Group","Move to Session","Close 3"], str(btns()))
w.click("Docs",row0=2); w.settle(.15); ok("A7 group box checks its tabs", box("r002.rs")=="x" and box("r003.rs")=="x" and box(" Docs")=="x"); ok("A7 mixed buttons", btns()==["Back","Add to Group","Move to Session","Close 5"], str(btns()))
w.click("[Move to Session]"); w.settle(.2); ok("A7 mixed Move refused", "Unpin or ungroup 2 tabs to move" in w.text() and "┌ Tabs" in w.text(), w.status()[:60])
w.click("r002.rs",row0=2); w.settle(.15); print("group box partly:", box(" Docs")); 
w.click("[Clear Selection]"); w.settle(.15); ok("A7 Clear Selection", btns()==["Back"] and "[x]" not in w.text(), str(btns()))
w.click("[Select All]"); w.settle(.15); ok("A7 Select All", "Selected: 10 tabs" in w.text(), str(btns()))
w.click("[Clear Selection]"); w.settle(.15); w.click("r001.rs",row0=2); w.settle(.15); ok("A7 pinned only", btns()==["Back","Unpin","Close 1"], str(btns()))
w.click("r002.rs",row0=2); w.settle(.15); ok("A7 pinned and grouped", btns()==["Back","Close 2"], str(btns())); w.click("r001.rs",row0=2); w.settle(.15); ok("A7 grouped only", btns()==["Back","Add to Group","Ungroup","Close 1"], str(btns()))
w.click("[Clear Selection]"); w.settle(.15)
# Pin, boxes stay
w.click("r007.rs",row0=2); w.click("r008.rs",row0=2); w.settle(.15); w.click("[Pin]"); w.wait("Pinned 2 tabs"); w.settle(.2); ok("A7 boxes stay after Pin", box("r007.rs")=="x" and "Unpin" in btns(), str(btns())); w.click("[Unpin]"); w.wait("Unpinned 2 tabs"); w.settle(.2)
w.click("[Add to Group]"); w.wait("Add 2 tabs to a group"); w.click("Docs",row0=[i for i,l in enumerate(w.screen()) if "to a group" in l][0],n=2); w.wait("Added 2 tabs to Docs"); w.settle(.2); ok("A7 Add to Group returns with boxes", "┌ Tabs" in w.text() and box("r007.rs")=="x", str(btns())); w.click("[Ungroup]"); w.wait("Ungrouped 2 tabs"); w.settle(.2); w.show()
# make two dirty and cancel close midway
w.key("Esc"); w.gone("┌ Tabs")
for n in (5,6): sclick(w,f"r{n:03d}.rs"); body(n); w.ready(); w.raw("dirty "); w.wait("dirty"); w.settle(.2)
tabs(w); w.settle(.2); w.click("[Multi Select: Off]"); w.wait("Multi Select: On"); 
for n in (4,5,6): w.click(f"r{n:03d}.rs",row0=2); w.settle(.1)
w.click("[Close 3]"); w.wait("Unsaved changes"); w.settle(.2); w.show(5,12); w.click("[Discard]"); w.wait("3 of 3"); w.click("[Cancel]"); w.gone("Unsaved changes"); w.settle(.2); w.show()
ok("A7 cancelled close returns with boxes kept", "┌ Tabs" in w.text() and "Selected: 1 tab" in w.text() or box("r006.rs")=="x", w.status()[:50])
# menu for the checked
w.rclick("r006.rs",row0=2); w.settle(.2); w.show(8); w.key("Esc"); w.settle(.1)
w.rclick("r010.rs",row0=2); w.settle(.2); ok("A7 no menu on an unchecked row", "Pin Tab" not in w.text() and "Close 1 Tab" not in w.text())
w.click("[Multi Select: On]"); w.settle(.2); ok("A7 off clears the boxes", "[ ]" not in w.text()); w.click("[Multi Select: Off]"); w.settle(.2); ok("A7 on again starts empty", "[x]" not in w.text())
