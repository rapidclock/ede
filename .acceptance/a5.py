import sys, glob; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
fs=[f"r{i:03d}.rs" for i in range(1,7)]
w=start(fs)
def body(n): return w.wait(f"needle {n:03d}")
for n in (1,2): body(n); w.ready(); group(w,"Docs"); w.settle(.15); w.key("F8")
for n in (3,4): body(n); w.ready(); group(w,"Build"); w.settle(.15); w.key("F8")
body(5); 
def fold():
    w.settle(.2)
    if "needle 005" not in w.text(): w.click("r005.rs"); body(5)
    for g in ("Docs","Build"):
        if f"{g} ▸" in w.strip(): w.click(f"{g} ▸"); w.wait(f"{g} 2 ▾")
    body(5); w.settle(.2)
fold(); print(w.strip())
tabs(w); w.click("r002.rs",row0=2); w.wait("Selected: r002.rs"); w.key("Enter"); body(2); w.settle(.2); ok("A5 Tabs pane", "Docs ▸" in w.strip() and "Build 2 ▾" in w.strip(), w.strip()[:60])
fold(); w.raw(ctrl("o")); w.wait("Open file"); time.sleep(.2); w.click("Path",dx=8); w.key(*["BS"]*60); w.raw(f"{R}/files/r004.rs"); time.sleep(.3); w.key("Enter"); body(4); w.settle(.2); ok("A5 Open of an open file", "Build ▸" in w.strip() and "Docs 2 ▾" in w.strip(), w.strip()[:60]); 
# search result from another tab
fold(); w.raw(ctrl("f")); w.wait("Find:"); w.raw("needle"); w.settle(.2); w.click("Options"); w.settle(.2); time.sleep(.5); w.click("[Current tab]"); w.settle(.2); w.click("[Find]"); w.settle(.4);
s=w.screen(); rows=[l[60:] for l in s if re.search(r"r00\d\.rs",l) and "│" in l[58:62]]; print(rows)
print("strip after Find:", w.strip())
# Find Next walks on and wraps into collapsed groups
seen=[]
for i in range(7):
    w.click("[Next]"); w.settle(.25); m=re.search(r"needle (\d+)", "\n".join(l[:58] for l in w.screen()[2:8])); seen.append((m and m[1], "".join(re.findall(r"(Docs|Build) (?:\d )?([▸▾])", w.strip())[0]), "".join(re.findall(r"(Docs|Build) (?:\d )?([▸▾])", w.strip())[1])))
print(seen); ok("A5 Find Next wraps through collapsed groups", {x[0] for x in seen}=={f"{i:03d}" for i in range(1,7)})
