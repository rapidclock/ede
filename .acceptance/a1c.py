import sys, glob; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
for d,t in ((f"{R}/files/*","needle 001"),(f"{R}/more/b/*","needle b 1"),(f"{R}/more/c/*","needle c 1")):
    x=Win(sorted(glob.glob(d)),120,30); x.wait(t); x.ready(); x.quit(); x.kill()
w=Win([],120,30); w.wait("New Scratch"); time.sleep(.3)
for n,t in ((1,"needle 001"),(2,"needle b"),(3,"needle c"),(1,"needle")):
    switch(w,f"Session {n}"); t0=time.time(); w.wait(t,30); w.ready(60); print(n, w.strip(), round(time.time()-t0,2))
ok("A1 three full sessions in one window", True)
w.show(-3)
