"""Answer the Share Screen dialog of the headless test session: consent.py [screens|cancel]."""
import gi,time,sys
gi.require_version('Atspi','2.0')
from gi.repository import Atspi
def walk(n):
    yield n
    for i in range(n.get_child_count()):
        c=n.get_child_at_index(i)
        if c: yield from walk(c)
def app():
    d=Atspi.get_desktop(0)
    for k in range(d.get_child_count()):
        a=d.get_child_at_index(k)
        if a and a.get_name()=='xdg-desktop-portal-gnome': return a
for _ in range(60):
    try:
        ns=[(n.get_role_name(),n.get_name(),n) for n in walk(app())]
        tog=[n for r,_,n in ns if r=='toggle button']; share=[n for r,m,n in ns if (r,m)==('button','Share')]
        if tog and share: break
    except Exception: pass
    time.sleep(.25)
else: sys.exit('no dialog')
time.sleep(.5)
if sys.argv[1:]==["cancel"]:
    next(n for r,m,n in ns if (r,m)==("button","Cancel")).get_action_iface().do_action(0); sys.exit()
for n in tog[:int(sys.argv[1]) if len(sys.argv)>1 else 9]: n.get_action_iface().do_action(0); time.sleep(.3)
share[0].get_action_iface().do_action(0); time.sleep(.5)
