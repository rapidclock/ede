import sys, hashlib; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
def snap():
    out={}
    for d,_,fs in os.walk(f"{R}/state"):
        for f in fs:
            p=os.path.join(d,f); 
            try: out[os.path.relpath(p,R)]=hashlib.sha256(open(p,"rb").read()).hexdigest()
            except OSError as e: out[p]=str(e)
    return out
def diff(a,b): return {k for k in a.keys()|b.keys() if a.get(k)!=b.get(k)}
import glob
fs=sorted(glob.glob(f"{R}/files/*"))
V=lambda e: subprocess.run([e,"--version"],capture_output=True,text=True).stdout.strip()
print(V(OLD),"|",V(NEW))
# 1. 0.4 writes a plain profile of 64 tabs with a scratch; 0.3.2 opens it; 0.4 again
w=Win(fs[:63],120,24); w.wait("needle 001"); w.settle(); w.raw(ctrl("n")); w.wait("Untitled 1"); w.settle(.3); w.raw("scratch from 0.4"); w.settle(.3); w.quit(); w.kill()
o=Win([],120,24,exe=OLD); o.wait("New Scratch"); switch(o,"Session 1"); o.wait("scratch from 0.4"); o.settle(.5); print("0.3.2:",o.strip()); o.key("End"); o.raw(" and 0.3.2"); o.settle(.3); o.quit(); o.kill()
w=Win([],120,24); w.wait("New Scratch"); switch(w,"Session 1"); w.wait("scratch from 0.4 and 0.3.2"); w.settle(.5); print("0.4:  ",w.strip()); tabs(w); ok("A12 plain profile, 0.4 to 0.3.2 and back", "64 tabs" in w.text()); w.key("Esc"); w.gone("┌ Tabs"); 
# 2. pin -> 0.3.2 refuses, byte identical
def refuses(what, active):
    a=snap(); o=Win([],120,24,exe=OLD); time.sleep(1.2); t=o.text(); print("\n".join(l for l in t.split("\n") if l.strip())[:700]); o.kill(); time.sleep(.3); b=snap()
    ok(f"A12 0.3.2 refuses a profile with {what}", "invalid" in t.lower() or "damaged" in t.lower() or "unusable" in t.lower()); ok(f"A12 {what}: files byte-identical", not diff(a,b), str(diff(a,b)))
cfgd=BIND; w.quit(); w.kill()
cfg(BIND); w=Win([],120,24); w.wait("New Scratch"); switch(w,"Session 1"); w.settle(.5); pin(w); w.settle(.2); w.quit(); w.kill(); os.remove(f"{R}/config/ede/config.toml"); refuses("a pinned tab",0)
cfg(BIND); w=Win([],120,24); w.wait("New Scratch"); switch(w,"Session 1"); w.settle(.5); w.raw(alt("p")); w.wait("Unpinned"); w.settle(.2); w.quit(); w.kill(); os.remove(f"{R}/config/ede/config.toml")
o=Win([],120,24,exe=OLD); o.wait("New Scratch"); switch(o,"Session 1"); o.settle(.5); ok("A12 0.3.2 opens it again once the pin is gone", "scratch from 0.4 and 0.3.2" in o.text()); o.quit(); o.kill()
cfg(BIND); w=Win([],120,24); w.wait("New Scratch"); switch(w,"Session 1"); w.settle(.5); group(w,"Docs"); w.settle(.2); w.quit(); w.kill(); os.remove(f"{R}/config/ede/config.toml"); refuses("a group",0)
cfg(BIND); w=Win([],120,24); w.wait("New Scratch"); switch(w,"Session 1"); w.settle(.5); w.raw(alt("u")); w.wait("Removed"); w.settle(.2); w.raw(ctrl("n")); w.wait("Untitled 2"); w.settle(.3); w.quit(); w.kill(); os.remove(f"{R}/config/ede/config.toml"); refuses("65 tabs",0)
w=Win([],120,24); w.wait("New Scratch"); switch(w,"Session 1"); w.settle(.5); tabs(w); ok("A12 0.4 still opens it", "65 tabs" in w.text())
