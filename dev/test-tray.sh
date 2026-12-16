#!/usr/bin/env bash
# The icon in the tray, on headless Sway with a tray faked in Python:
#   dev/run dev/test-tray.sh       (the release build, or BIN)
set -u
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then exec dbus-run-session -- "$0" "$@"; fi
here=$(cd "$(dirname "$0")" && pwd); bin=${BIN:-$here/../target/release/wayrecall}
work=$(mktemp -d); export HOME=$work/home XDG_RUNTIME_DIR=$work/rt XDG_DATA_HOME=$work/data
mkdir -p "$HOME"; mkdir -m 700 "$XDG_RUNTIME_DIR"; fails=0
check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; fails=$((fails+1)); fi; }
echo "output * mode 800x600" >"$work/sway.conf"
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c "$work/sway.conf" >"$work/sway.log" 2>&1 &
for _ in $(seq 100); do WAYLAND_DISPLAY=$(ls "$XDG_RUNTIME_DIR" | grep -m1 -E '^wayland-[0-9]+$') && break; sleep .1; done
export WAYLAND_DISPLAY; sleep 2
python3 -I "$here/pty-init.py" - "$bin" init >/dev/null; check $? "init"

# A tray: notes who registers.
watcher() {
python3 -I - "$work/registered" <<'P' &
import sys
from gi.repository import Gio, GLib
out = sys.argv[1]
xml = '''<node><interface name="org.kde.StatusNotifierWatcher">
<method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
</interface></node>'''
def call(conn, sender, path, iface, method, args, inv):
    with open(out, 'a') as f: f.write(args.unpack()[0] + '\n')
    inv.return_value(None)
def acquired(conn, name):
    conn.register_object('/StatusNotifierWatcher', Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0], call)
Gio.bus_own_name(Gio.BusType.SESSION, 'org.kde.StatusNotifierWatcher', 0, acquired, None, None)
GLib.MainLoop().run()
P
watcher_pid=$!
}
# The menu as a host sees it, and clicks: ask NAME what [args].
ask() {
python3 -I - "$@" <<'P'
import sys
from gi.repository import Gio, GLib
name, what = sys.argv[1], sys.argv[2]
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
def call(path, iface, method, sig, args, reply=None):
    r = bus.call_sync(name, path, iface, method, GLib.Variant(sig, args) if sig else None,
                      GLib.VariantType(reply) if reply else None, 0, 5000, None)
    return r.unpack() if r else None
def prop(path, iface, p):
    return call(path, 'org.freedesktop.DBus.Properties', 'Get', '(ss)', (iface, p))[0]
def labels(node, depth=0):
    id, props, children = node
    if 'label' in props:
        print('  ' * depth + props['label'] + ('' if props.get('visible', True) else ' (hidden)'))
    for c in children: labels(c, depth + 1)
if what == 'icon':
    print(prop('/StatusNotifierItem', 'org.kde.StatusNotifierItem', 'IconName'))
elif what == 'menu':
    path = prop('/StatusNotifierItem', 'org.kde.StatusNotifierItem', 'Menu')
    rev, layout = call(path, 'com.canonical.dbusmenu', 'GetLayout', '(iias)', (0, -1, []), '(u(ia{sv}av))')
    labels(layout)
elif what == 'click':
    call('/MenuBar', 'com.canonical.dbusmenu', 'Event', '(isvu)',
         (int(sys.argv[3]), 'clicked', GLib.Variant('s', ''), 0))
elif what == 'open':
    print(call('/MenuBar', 'com.canonical.dbusmenu', 'AboutToShow', '(i)', (0,), '(b)')[0])
P
}

watcher; sleep 1
"$bin" run --verbose --keep-all --interval 0.5 >"$work/log" 2>&1 & rec=$!
for _ in $(seq 100); do [ -s "$work/registered" ] && break; sleep .1; done
item=$(head -1 "$work/registered" 2>/dev/null)
[ "$item" = "org.kde.StatusNotifierItem-$rec-1" ]; check $? "registers with the tray ($item)"
sleep 1; [ "$(ask "$item" icon)" = media-record ]; check $? "icon: recording"
ask "$item" menu >"$work/menu"; cat "$work/menu"
grep -q '^  Recording$' "$work/menu" && grep -q '^    For 5 minutes$' "$work/menu" && grep -q '^    The last hour$' "$work/menu" \
  && grep -q '^  Resume recording (hidden)$' "$work/menu"; check $? "the menu"

ask "$item" click 101; sleep 1.5
"$bin" status | grep -q 'recorder: paused until [0-9]'; check $? "pause for 30 minutes"
[ "$(ask "$item" icon)" = media-playback-pause ]; check $? "icon: paused"
ask "$item" menu | grep -q '^  Paused until [0-9]'; check $? "the menu says until when"
ask "$item" click 3; sleep 1.5
"$bin" status | grep -q 'recorder: recording$' && [ "$(ask "$item" icon)" = media-record ]; check $? "resume"
ask "$item" click 199; sleep 1.5
"$bin" status | grep -q 'paused until `wayrecall resume`'; check $? "pause until resumed"
ask "$item" click 3; sleep 1
ask "$item" click 200; sleep 2
grep -q 'forgot what was recorded' "$work/log"; check $? "forget the last 5 minutes"

# The settings change while it runs.
"$bin" settings --pause-minutes 2,240 >/dev/null
[ "$(ask "$item" open)" = True ] && ask "$item" menu | grep -q '^    For 4 hours$'; check $? "minutes read when the menu opens"
[ "$(ask "$item" open)" = False ]; check $? "unchanged after"

# The tray starts again.
kill $watcher_pid; wait $watcher_pid 2>/dev/null; : >"$work/registered"; watcher
for _ in $(seq 100); do [ -s "$work/registered" ] && break; sleep .1; done
[ "$(head -1 "$work/registered")" = "$item" ]; check $? "registers again with a new tray"
kill $rec; wait $rec; check $? "stops cleanly"

# Without a tray, and without one asked.
kill $watcher_pid; wait $watcher_pid 2>/dev/null
"$bin" run --verbose --interval 0.5 --count 3 >"$work/log" 2>&1; check $? "records without a tray"
grep -q 'no tray on this desktop' "$work/log"; check $? "and says so"
"$bin" run --no-tray --interval 0.5 --count 2 >"$work/log" 2>&1 && ! grep -q tray "$work/log"; check $? "--no-tray"
echo "failures: $fails"; kill $(jobs -p) 2>/dev/null; exit $((fails>0))
