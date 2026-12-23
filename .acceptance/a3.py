import sys, glob; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
fs=[f"r{i:03d}.rs" for i in range(1,31)]
w=start(fs)
colors=[]
def chip_color(name):
    l=w.screen(esc=True)[0]
    i=l.index(name); m=re.findall(r"48;5;(\d+)", l[:i]); return int(m[-1])
# keyboard: first group
w.raw(alt("g")); w.wait("to a group"); w.show(4,24)
w.key("Enter"); time.sleep(.2); print("empty name:", [l for l in w.screen() if "Name" in l or "name" in l])
w.raw("pinned"); w.key("Enter"); time.sleep(.2); ok("A3 reserved name", "reserved" in w.text(), [l.strip() for l in w.screen() if "eserved" in l])
w.key(*["BS"]*6); w.raw("Docs"); time.sleep(.2); w.show(4,24)
pv=[l for l in w.screen(esc=True) if "random color" in l][0]; print("preview", re.findall(r"48;5;(\d+)",pv))
w.key("Enter"); w.wait("Created Docs"); colors.append(chip_color("Docs")); ok("A3 color preview is the color given", re.findall(r"48;5;(\d+)",pv)[-1]==str(colors[0]))
w.key("F8"); time.sleep(.2)
# mouse: duplicate name error, then join
w.menu("Add Tab to Group"); w.wait("to a group"); w.click("+ New Group"); w.raw("docs"); w.click("[Add Here]"); w.wait("already exists"); w.show(4,24); ok("A3 duplicate name error", True)
r=[i for i,l in enumerate(w.screen()) if "to a group" in l][0]
w.click("Docs",row0=r+1); w.click("[Add Here]"); w.wait("to Docs"); ok("A3 join by mouse", True, w.status()[:40])
w.key("F8"); time.sleep(.2); w.raw(alt("g")); w.wait("to a group"); r=[i for i,l in enumerate(w.screen()) if "to a group" in l][0]; w.click("Docs",row0=r+1,n=2); w.wait("to Docs"); ok("A3 join by double-click", "Added r003.rs to Docs" in w.text(), w.status()[:40])
w.key("F8"); time.sleep(.2); w.raw(alt("g")); w.wait("to a group"); w.click("+ New Group"); w.raw("x"*30); time.sleep(.2); print([l for l in w.screen() if "Name" in l or "cells" in l]); w.key("Enter"); time.sleep(.2); print([l for l in w.screen() if "Name" in l or "cells" in l]); w.key("Esc"); w.gone("to a group")
for n in ("Build","Tests","Web","API","Infra","日本語","Data"):
    w.key("F8"); time.sleep(.15); w.settle(.15)
    w.raw(alt("g")); w.wait("to a group"); 
    w.click("+ New Group"); w.raw(n); time.sleep(.1); w.key("Enter"); w.wait(f"Created {n}"); w.settle(.15); colors.append(chip_color(n))
    print(w.strip())
ok("A3 eight groups, eight colors", len(set(colors))==8, str(colors))
w.key("F8"); time.sleep(.2); w.raw(alt("g")); w.wait("to a group"); w.click("+ New Group"); w.raw("Ninth"); w.key("Enter"); w.wait("Created Ninth"); w.settle(.2); c=chip_color("Ninth"); ok("A3 ninth reuses a color", c in colors, str(c))
tabs(w); w.show()
