import sys; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
w=Win(files("r001.rs"),100,30); w.wait("needle 001"); w.settle(.5)
for k in ("F9","F10","S-F5","S-F6","S-F7","S-F8","S-F9","S-F10","S-F12"):
    n=os.path.getsize(w.log+".in"); w.b.key(w,k); time.sleep(.6)
    print("KEY",k,open(w.log+".in","rb").read()[n:]); w.b.key(w,"Esc"); time.sleep(.6)
w.kill()
