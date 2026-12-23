import sys, os; sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from drv import *
from nat import KIND
fresh()
a=start([f"r{i:03d}.rs" for i in range(1,21)]+[R+"/more/日本語のメモ.md",R+"/more/한국어-노트.txt"],*((120,30) if KIND=="iTerm2" else (160,36))); a.settle(.4)
for i in (1,2): sclick(a,f"r{i:03d}.rs"); a.wait(f"needle {i:03d}"); a.settle(.2); pin(a); a.settle(.2)
for i in range(3,13):
    sclick(a,f"r{i:03d}.rs"); a.wait(f"needle {i:03d}"); a.settle(.15); group(a,["Docs","Build","日本語","Core","Tests","Web","Tools","Notes"][(i-3)%8]); a.settle(.15)
a.wheel(100,1,False,40); a.settle(.3); a.shot("strip"); tabs(a); a.settle(.2); a.key("Home"); a.settle(.2); a.shot("pane")
a.click("[Multi Select: Off]"); a.wait("Select All"); a.key("Down","Space"); a.settle(.2); a.shot("multi"); a.key("Esc"); a.gone("┌ Tabs")
a.rclick("Docs ▸"); a.wait("Collapse Group"); a.settle(.1); a.shot("menu"); a.key("Esc"); a.settle(.1); a.click("Docs ▸"); a.wait("Docs 2 ▾"); a.settle(.2); a.wheel(100,1,True,9); a.settle(.3); a.shot("collapsed"); print("done"); a.quit()
