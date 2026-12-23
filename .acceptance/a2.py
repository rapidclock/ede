import sys, glob; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
fs=[f"r{i:03d}.rs" for i in range(1,31)]
w=start(fs)
# Pin from the Actions menu
w.menu("Pin / Unpin Tab"); w.wait("Pinned r001.rs"); ok("A2 pin from Actions menu", w.strip().startswith("│▪r001.rs║"), w.strip()[:60])
# from a context menu
w.rclick("r002.rs"); w.wait("Pin Tab"); w.click("Pin Tab"); w.wait("Pinned r002.rs"); ok("A2 pin from context menu", w.strip().startswith("│▪r001.rs│▪r002.rs║"), w.strip()[:60])
# from the pane
tabs(w); w.click("r003.rs",row0=2); w.wait("Selected: r003.rs"); w.click("[Pin]"); w.wait("Pinned r003.rs"); w.show(0,14); w.key("Esc"); w.gone("┌ Tabs")
ok("A2 pin from Tabs pane", w.strip().startswith("│▪r001.rs│▪r002.rs│▪r003.rs║"), w.strip()[:60])
w.wheel(80,1,True,12); time.sleep(.4); s=w.strip(); print(s); ok("A2 pinned stay while the rest scrolls", s.startswith("│▪r001.rs│▪r002.rs│▪r003.rs║") and "‹" in s)
# Pin until the slot
for i in range(4,16):
    tabs(w); w.click(f"r{i:03d}.rs",row0=2) if f"r{i:03d}.rs" in "\n".join(w.screen()[2:]) else None
    w.wait(f"Selected: r{i:03d}.rs"); w.click("[Pin]"); w.wait(f"Pinned r{i:03d}.rs"); w.key("Esc"); w.gone("┌ Tabs")
s=w.strip(); print(s); m=re.search(r"▪\+(\d+)",s); area=s.index("║")+1; stripw=s.index(" [Session")
ok("A2 slot appears and area is at most half", bool(m) and wcswidth(s[:area])*2<=stripw+1, f"area {wcswidth(s[:area])} of {stripw}")
shown=len(re.findall(r"▪[^+\s]",s)); ok("A2 slot counts the rest", shown+int(m[1])==15, f"{shown}+{m[1]}")
w.click("▪+",dx=1); w.wait("┌ Tabs"); w.show(0,12); ok("A2 slot opens the pane", True); w.key("Esc"); w.gone("┌ Tabs")
for wd in (110,100,90,80,70,60,50,45,40,60,80,120):
    w.resize(wd,30); w.settle(.2); print(f"{wd:4}", w.strip()); print("    ", w.screen()[1])
ok("A2 back at 120 as before", w.strip().replace(">Tabs<","[Tabs]")==s.replace(">Tabs<","[Tabs]"))
# active pinned tab is always shown
w.key("F7"); 
for i in range(8): w.key("F7"); time.sleep(.05)
w.settle(.2); print(w.strip(), w.screen()[2]); 
tabs(w); print([l for l in w.screen() if "active" in l]); w.key("Esc")
