import sys, glob; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
fs = sorted(glob.glob(f"{R}/files/*"))
w = Win(fs, 120, 30)
w.wait("needle 001"); w.ready(); w.wait(re.compile(r"m006.md ×.*›"))
time.sleep(4)  # every tab loaded, so headings keep their width
def counts(s):
    l, r = re.search(r"‹(\d+)", s), re.search(r"(\d+)›", s)
    shown = len(re.findall(r"[mpr]\d\d\d\.\w+", s.split("[")[0]))
    return int(l[1]) if l else 0, int(r[1]) if r else 0, shown
bad=[]; steps=0
last=None
while last != w.strip():
    last=w.strip(); w.wheel(30,1,True); time.sleep(.03); a,b,n=counts(w.strip()); steps+=1
    if a+b+n!=150: bad.append(w.strip())
ok("A1 wheel to the end, counts always add to 150", not bad and "›" not in w.strip(), f"{steps} steps; {bad[:1]}"); print(w.strip())
steps=0
while "‹" in w.strip():
    w.click("‹", dx=1); steps+=1; a,b,n=counts(w.strip())
    if a+b+n!=150: bad.append(w.strip())
ok("A1 arrow back to the start", not bad and "‹" not in w.strip(), f"{steps} clicks; {bad[:1]}")
w.click("needle 001"); time.sleep(.2); w.key("Home"); w.raw("edit "); w.raw(ctrl("s")); w.wait("Saved")
c0=open(fs[0]).read(); print("at Saved:",repr(c0[:40]),w.status()); time.sleep(.3)
ok("A1 save first", open(fs[0]).read().startswith("edit # needle 001"), repr(open(fs[0]).read()[:40]))
w.key("F7"); w.wait("needle 050"); w.ready(); w.raw("edit "); w.raw(ctrl("s")); w.wait("Saved"); print(w.strip())
ok("A1 save last", open(fs[-1]).read().startswith("edit // needle 050"))
w.raw(ctrl("n")); time.sleep(.5); ok("A1 151st scratch refused", "150" in w.status(), w.status()); w.key("Enter"); w.gone("Details")
w.raw(ctrl("o")); w.wait("┌ Open"); time.sleep(.3); w.raw(ctrl("a")); w.raw(f"{R}/more/extra.txt"); time.sleep(.3); w.key("Enter"); time.sleep(.8); w.show(); 
w.key("Esc"); time.sleep(.3); w.key("Esc"); time.sleep(.3)
w.quit(); w.kill()
