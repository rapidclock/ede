import sys, time; sys.path.insert(0, "/tmp/acc")
import Quartz as Q
from natmac import B
end = time.time() + float(sys.argv[1])
while time.time() < end: B.prompt(); time.sleep(1)
print(sorted({i.get("kCGWindowOwnerName") for i in Q.CGWindowListCopyWindowInfo(Q.kCGWindowListOptionOnScreenOnly, Q.kCGNullWindowID)}))
