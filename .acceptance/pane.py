"""Open and close the Tabs pane; time to its last button, chunks and processor time."""
import os,pty,sys,time,select,fcntl,termios,struct,subprocess,statistics as S
new,old,here=sys.argv[1:4]; W,H=120,30; root="/tmp/ede-acc-pane"
def start(exe,k):
    r=root+k; subprocess.run(["sh",here+"/fixtures.sh",r],stdout=subprocess.DEVNULL,check=True)
    names=sorted(os.listdir(r+"/files"))[:64]; pid,fd=pty.fork()
    if pid==0:
        os.environ.update(EDE_STATE_DIR=r+"/state",XDG_CONFIG_HOME=r+"/config",TERM="xterm-256color",LC_ALL="en_US.UTF-8")
        os.chdir(r); fcntl.ioctl(0,termios.TIOCSWINSZ,struct.pack('HHHH',H,W,0,0)); os.execv(exe,[exe]+[r+"/files/"+n for n in names])
    import pyte
    s=pyte.Screen(W,H); pyte.ByteStream(s).feed(quiet(fd,5)+quiet(fd,2)); print(s.display[0]); print(s.display[-1],flush=True)
    return pid,fd
def quiet(fd,t):
    out=b""
    while select.select([fd],[],[],t)[0]: out+=os.read(fd,65536); t=.12
    return out
def cpu(pid):
    t=subprocess.run(["ps","-o","time=","-p",str(pid)],capture_output=True,text=True).stdout.strip().replace("-",":").split(":")
    return sum(float(v)*60**i for i,v in enumerate(reversed(t)))*1000
misses=[]
def run(p,sleep,n=60):
    pid,fd=p; times=[]; chunks=[]; size=[]; first=[]; c=cpu(pid); X=int(os.environ.get("X","0")) or 0
    for i in range(n):
        t=time.perf_counter(); os.write(fd,CLICK); got=b""; k=0; f=None
        while b"[Back]" not in got:
            if time.perf_counter()-t>3: misses.append(got); assert len(misses)<20,misses[-3:]; quiet(fd,.5); os.write(fd,CLICK); t=time.perf_counter(); got=b""; k=0; f=None
            if sleep: time.sleep(.001); 
            if select.select([fd],[],[],0 if sleep else 1)[0]:
                b=os.read(fd,65536); got+=b; k+=1; f=f or time.perf_counter()-t
        times.append((time.perf_counter()-t)*1000); chunks.append(k); size.append(len(got)); first.append(f*1000)
        quiet(fd,.12); os.write(fd,b"\x1b"); quiet(fd,.12)
    times.sort()
    return "first chunk %.1f, all p50 %.1f p95 %.1f ms; chunks %s; %d bytes; cpu %.2f ms per open+close"%(S.median(first),S.median(times),times[int(n*.95)],sorted(set(chunks)),S.median(size),(cpu(pid)-c)/n)
P1=start(new,"n"); P0=start(old,"o"); x=0
# The header is the same in both: `[Tabs]` ends 14 cells before the right edge.
x=W-len("[Tabs] [Menu] [Quit]")+3; CLICK=f"\x1b[<0;{x};1M\x1b[<0;{x};1m".encode()
for r in range(3):
    for s in (False,True):
        for name,p in (("new",P1),("old",P0)) if r%2==0 else (("old",P0),("new",P1)):
            print(name,"reader sleeps 1 ms" if s else "reader waits     ",run(p,s),flush=True)
print('clicks without an answer:',len(misses))
for p in (P1,P0): os.kill(p[0],9)
