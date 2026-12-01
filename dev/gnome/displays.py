"""displays.py '<name>:<x>,<y>,<scale>,<transform>,<primary>' ...  apply a mutter layout."""
import sys
from gi.repository import Gio,GLib
bus=Gio.bus_get_sync(Gio.BusType.SESSION)
N='org.gnome.Mutter.DisplayConfig';P='/org/gnome/Mutter/DisplayConfig'
st=bus.call_sync(N,P,N,'GetCurrentState',None,None,0,-1,None).unpack()
modes={m[0][0]:next(x[0] for x in m[1] if x[6].get('is-current') or x[6].get('is-preferred')) for m in st[1]}
if len(sys.argv)==1: print(st[2]); sys.exit()
lm=[]
for a in sys.argv[1:]:
    n,r=a.split(':');x,y,s,t,p=r.split(',')
    lm.append((int(x),int(y),float(s),int(t),p=='1',[(n,modes[n],{})]))
bus.call_sync(N,P,N,'ApplyMonitorsConfig',GLib.Variant('(uua(iiduba(ssa{sv}))a{sv})',(st[0],1,lm,{})),None,0,-1,None)
