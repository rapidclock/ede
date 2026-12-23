import sys, http.server, threading; sys.path.insert(0, "/tmp/acc")
from drv import *
fresh()
import glob
cfg(BIND+'''[remote]
enabled = true
[remote.http]
allowed_domains = ["127.0.0.1"]
''')
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        b=b"remote body\n"; self.send_response(200); self.send_header("Content-Type","text/plain"); self.send_header("Content-Length",str(len(b))); self.end_headers(); self.wfile.write(b)
    def log_message(self,*a): pass
# HTTPServer looks its own name up, for which macOS asks the user.
import socketserver
s=socketserver.ThreadingTCPServer(("127.0.0.1",0),H); port=s.server_address[1]; threading.Thread(target=s.serve_forever,daemon=True).start()
w=Win(files("r001.rs","r002.rs","r003.rs","r004.rs")+[f"http://127.0.0.1:{port}/note.txt"],130,30,stdin="(echo piped text; sleep 22)"); w.wait("note.txt ×"); w.settle(); sclick(w,"Stdin"); w.wait("piped text"); w.settle(.3); print(w.strip()); print(w.status()[:80])
def act(n,t): sclick(w,n); w.wait(t); w.settle(.2)
pin(w); w.settle(.2)
act("r001.rs","needle 001"); pin(w); w.settle(.2)
act("r002.rs","needle 002"); group(w,"Docs"); w.settle(.2)
act("note.txt","remote body"); group(w,"Docs"); w.settle(.2)
w.raw(ctrl("n")); w.wait("Untitled 3"); w.settle(.2); w.raw("in a group"); w.settle(.2); group(w,"Notes"); w.settle(.2)
w.raw(ctrl("n")); w.wait("Untitled 4"); w.settle(.2); w.raw("also there"); w.settle(.2); group(w,"Notes"); w.settle(.2)
sclick(w,"r003.rs"); w.wait("needle 003"); group(w,"Build"); w.settle(.2); sclick(w,"r004.rs"); w.wait("needle 004"); w.settle(.2)
sclick(w,"Notes ▸"); w.wait("Notes 2 ▾"); w.settle(.2); w.wheel(60,1,False,20); w.settle(.2); print("before:",w.strip()); tabs(w); w.settle(.2); w.show(1,24); w.key("Esc"); w.gone("┌ Tabs")
w.raw(ctrl("q")); time.sleep(.5); print(w.text()[:0]); 
if "EXIT" not in w.text(): w.click("[Discard]")
w.wait("EXIT",30); w.kill()
c=Win([],130,30); c.wait("New Scratch"); switch(c,"Session 1"); c.settle(.5); print("after:",c.strip()); tabs(c); c.settle(.2); c.show(1,24); t=c.text()
ok("A11 everything but stdin returns", all(x in t for x in("r001.rs","r002.rs","r003.rs","r004.rs","note.txt","Untitled 3","Untitled 4","▪ Pinned · 1 tab","Docs  · 2","Notes  · 2","Build  · 1","collapsed")) and "Stdin" not in t)
c.key("Esc"); c.gone("┌ Tabs"); sclick(c,"Notes 2 ▾"); c.wait("in a group"); ok("A11 scratch text returns", True); sclick(c,"note.txt"); c.wait("remote body"); ok("A11 remote text from its cache", "Cached copy" in c.text(), c.status()[:60])
