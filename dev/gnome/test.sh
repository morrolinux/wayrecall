#!/usr/bin/env bash
# End-to-end test of the portal backend on a headless GNOME with two screens.
# Runs in the wayrecall-gnome container and needs the release build:
#   IMAGE=wayrecall-gnome dev/run dev/gnome/test.sh
# The consent dialog is the real one, answered through the accessibility bus.
set -u
here=$(cd "$(dirname "$0")" && pwd); bin=$here/../../target/release/wayrecall

if [ "${1:-}" != inner ]; then
  export HOME=$(mktemp -d) XDG_RUNTIME_DIR=$(mktemp -d) XDG_CURRENT_DESKTOP=GNOME XDG_SESSION_TYPE=wayland
  # Opens the Eval and Screenshot D-Bus methods, in this throwaway session only.
  ext=$HOME/.local/share/gnome-shell/extensions/unsafe@test; mkdir -p "$ext"
  echo '{"uuid":"unsafe@test","name":"t","description":"t","shell-version":["49","50","51"]}' >"$ext/metadata.json"
  cat >"$ext/extension.js" <<'J'
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
export default class T extends Extension { enable() { global.context.unsafe_mode = true; Main.overview.hide(); } disable() {} }
J
  # gnome-shell needs logind on the system bus.
  export DBUS_SYSTEM_BUS_ADDRESS=$(dbus-daemon --session --fork --print-address)
  python3 -m dbusmock --system --template logind >/dev/null 2>&1 & sleep 1.5
  exec dbus-run-session -- bash "$0" inner 2>&1
fi

work=$(mktemp -d); fails=0
check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; fails=$((fails+1)); fi; }
gsettings set org.gnome.shell enabled-extensions "['unsafe@test']"
gsettings set org.gnome.shell welcome-dialog-last-shown-version 999
gsettings set org.gnome.desktop.session idle-delay 0
gsettings set org.gnome.desktop.interface enable-animations false
gsettings set org.gnome.desktop.interface toolkit-accessibility true
pipewire >"$work/pw.log" 2>&1 & sleep .5; wireplumber >"$work/wp.log" 2>&1 &
gnome-shell --headless --no-x11 --wayland-display wayland-7 --virtual-monitor 1280x720 --virtual-monitor 800x600 >"$work/shell.log" 2>&1 &
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/wayland-7" ] && break; sleep .1; done; sleep 4
export WAYLAND_DISPLAY=wayland-7; dbus-update-activation-environment --all
/usr/libexec/xdg-desktop-portal-gnome >"$work/xdpg.log" 2>&1 & sleep 2
/usr/libexec/xdg-desktop-portal >"$work/xdp.log" 2>&1 & sleep 2

ev() { gdbus call --session -d org.gnome.Shell -o /org/gnome/Shell -m org.gnome.Shell.Eval "$1"; }
layout() { python3 -I "$here/displays.py" "$@"; }
both() { layout Meta-0:0,0,1,0,1 Meta-1:1280,0,1,0,0; }
dialog_open() { ev 'global.get_window_actors().some(a => a.meta_window.title == "Share Screen")' | grep -q "'true'"; }
# Asymmetric test picture on every screen, filling it, with a given left/top hue.
paint() { ev "(()=>{const St=imports.gi.St;global._p?.forEach(w=>w.destroy());global._p=[];for(const m of Main.layoutManager.monitors){const add=(x,y,w,h,c)=>{const a=new St.Widget({style:'background-color:'+c,x:m.x+x,y:m.y+y,width:w,height:h});Main.uiGroup.add_child(a);global._p.push(a)};add(0,0,m.width,m.height,'$1');add(0,0,m.width/2,m.height/3,'#202020');add(m.width*.8,m.height*.7,m.width*.1,m.height*.2,'#f0f0f0')}return 1})()" >/dev/null; sleep 1.5; }
# Newest image of a screen in a directory against the shell's own screenshot.
compare() { # dir screen
  local f; f=$(ls "$1"/*-"$2".jpg 2>/dev/null | tail -1); [ -n "$f" ] || { echo "no image"; return 1; }
  gdbus call --session -d org.gnome.Shell -o /org/gnome/Shell/Screenshot -m org.gnome.Shell.Screenshot.Screenshot false false "$work/ref.png" >/dev/null
  layout >"$work/layout"
  python3 -I - "$work/ref.png" "$f" "$2" "$work/layout" <<'P'
import ast,sys
from PIL import Image,ImageChops,ImageStat
ref=Image.open(sys.argv[1]).convert('RGB'); got=Image.open(sys.argv[2]).convert('RGB')
lm=ast.literal_eval(open(sys.argv[4]).read())
sizes={'Meta-0':(1280,720),'Meta-1':(800,600)}
def phys(m):
    w,h=sizes[m[5][0][0]]; return (h,w) if m[3]%2 else (w,h)
m=next(m for m in lm if m[5][0][0]==sys.argv[3])
if got.size!=phys(m): print('size',got.size,'expected',phys(m)); sys.exit(1)
# The shell's screenshot covers the whole stage, at the largest scale.
top=max(x[2] for x in lm); w,h=phys(m)
box=[round(v*top) for v in (m[0],m[1],m[0]+w/m[2],m[1]+h/m[2])]
crop=ref.crop(box).resize(got.size)
d=sum(ImageStat.Stat(ImageChops.difference(crop,got)).mean)/3
print('diff %.2f'%d); sys.exit(0 if d<4 else 1)
P
}
same() { local s r; for s in Meta-0 Meta-1; do r=$(compare "$1" "$s"); check $? "$2 $s ($r)"; done; }
start() { out=$work/$1; timeout 90 "$bin" run --verbose --interval 1 --count "$2" --quality 95 --debug-plain "$out" >"$work/log" 2>&1 & pid=$!; sleep 4; }
finish() { wait $pid; rc=$?; }

"$bin" probe
paint '#1060c0'
timeout 60 "$bin" shot --quality 95 --debug-plain "$work/first" >"$work/log" 2>&1 & pid=$!
python3 -I "$here/consent.py"; finish; check $rc "consent given, two screens"
[ $rc = 0 ] || cat "$work/log"
grep -q 'backend: portal' "$work/log"; check $? "auto picks the portal"
same "$work/first" "first capture"
[ "$(stat -c %a "$HOME/.local/state/wayrecall/portal-token")" = 600 ]; check $? "private token"

timeout 20 "$bin" shot --quality 95 --debug-plain "$work/again" >"$work/log" 2>&1 & pid=$!
sleep 2; dialog_open && d=1 || d=0; finish
[ $rc$d = 00 ]; check $? "second start asks nothing"

start content 8; paint '#c02060'; finish; check $rc "content run"; same "$work/content" "follows changes"
! compare "$work/first" Meta-0 >"$work/neg"; check $? "control: content did change ($(cat "$work/neg"))"

for t in 1 2 3; do
  x=1280; [ $((t%2)) = 1 ] && x=720
  start "rot$t" 12; layout "Meta-0:0,0,1,$t,1" "Meta-1:$x,0,1,0,0"; sleep 2; paint '#20a040'; dialog_open && d=1 || d=0; finish
  [ $rc$d = 00 ]; check $? "transform $t while running, no dialog"; same "$work/rot$t" "transform $t"
  timeout 20 "$bin" shot --quality 95 --debug-plain "$work/rots$t" >"$work/log" 2>&1; same "$work/rots$t" "transform $t at start"
  both; sleep 2
done
start scale 12; layout Meta-0:0,0,1.25,0,1 Meta-1:1024,0,1,0,0; sleep 2; paint '#a0a020'; finish; check $rc "scale while running"
same "$work/scale" "scale 1.25"
both; sleep 2; paint '#3060a0'

start unplug 16; layout Meta-0:0,0,1,0,1; sleep 3; a=$(ls "$out"/*-Meta-1.jpg | wc -l); sleep 2; b=$(ls "$out"/*-Meta-1.jpg | wc -l)
[ "$a" = "$b" ]; check $? "unplugged screen is not captured any more ($a, $b)"
both; sleep 2; paint '#8010e0'; dialog_open && d=1 || d=0; finish
[ $rc$d = 00 ]; check $? "replugged without dialog"; same "$work/unplug" "after replug"

# Session lock, through a mocked logind.
m() { gdbus call --system -d org.freedesktop.login1 -o "$1" -m "$2" "${@:3}" >/dev/null; }
sess=/org/freedesktop/login1/session/test
m /org/freedesktop/login1 org.freedesktop.DBus.Mock.AddObject "$sess" org.freedesktop.login1.Session "{'LockedHint': <false>}" "@a(ssss) []"
m /org/freedesktop/login1 org.freedesktop.DBus.Mock.AddObject /org/freedesktop/login1/user/self org.freedesktop.login1.User "{'Display': <('test', objectpath '$sess')>}" "@a(ssss) []"
locked() { m "$sess" org.freedesktop.DBus.Properties.Set org.freedesktop.login1.Session LockedHint "<$1>"; }
start lock 10; locked true; sleep 2; a=$(ls "$out" | wc -l); sleep 3; b=$(ls "$out" | wc -l)
timeout 20 "$bin" shot --dry-run >"$work/shot" 2>&1; [ $? = 1 ] && grep -q 'screen is locked' "$work/shot"; check $? "shot refuses when locked"
locked false; finish; c=$(ls "$out" | wc -l)
[ "$a" = "$b" ] && [ "$a" -gt 0 ] && [ "$c" -gt "$b" ] && [ $rc = 0 ]; check $? "paused while locked ($a, $b, $c)"
grep -q 'capture paused' "$work/log" && grep -q 'capture resumed' "$work/log"; check $? "pause and resume are reported"
! grep -q 'NOT captured' "$work/log"; check $? "control: no warning with every screen chosen"

# Only one screen chosen: the other one must be reported.
mv "$HOME/.local/state/wayrecall/portal-token" "$work/token"
timeout 60 "$bin" shot --dry-run >"$work/log" 2>&1 & pid=$!
python3 -I "$here/consent.py" 1; finish
[ $rc = 0 ] && grep -q '^Meta-0 ' "$work/log" && grep -q 'Meta-1 is connected but NOT captured' "$work/log" && ! grep -q '^Meta-1 [0-9]' "$work/log"; check $? "unchosen screen is reported"

start stop 30; before=$(date +%s); ev 'Main.panel.statusArea.screenSharing._stopSharing()' >/dev/null; finish
[ $rc = 3 ] && [ $(($(date +%s) - before)) -lt 6 ] && grep -q 'sharing was stopped' "$work/log"; check $? "stop from the panel ends the run"
timeout 20 "$bin" shot --dry-run >"$work/log" 2>&1; check $? "can be started again after a stop"

# PipeWire restarting is not the user stopping.
start pipewire 20; pkill -x wireplumber; pkill -x pipewire; sleep 3
pipewire >"$work/pw.log" 2>&1 & sleep .5; wireplumber >"$work/wp.log" 2>&1 &
sleep 14; paint '#407040'; dialog_open && d=1 || d=0; finish
[ $rc$d = 00 ]; check $? "survives a PipeWire restart, no dialog (rc=$rc)"
# Only this screen was chosen above.
r=$(compare "$work/pipewire" Meta-0); check $? "after a PipeWire restart Meta-0 ($r)"

# The portal knows us by name, when the desktop file is there.
grep -q 'does not know wayrecall' "$work/log"; check $? "control: unknown without a desktop file"
mkdir -p "$HOME/.local/share/applications"
printf '[Desktop Entry]\nType=Application\nName=Wayrecall\nExec=/bin/true\nNoDisplay=true\n' >"$HOME/.local/share/applications/io.github.morrolinux.wayrecall.desktop"
sleep 2; rm -f "$HOME/.local/state/wayrecall/portal-token"
timeout 60 "$bin" shot --dry-run >"$work/log" 2>&1 & pid=$!; sleep 4
gdbus call --session -d org.gnome.Shell -o /org/gnome/Shell/Screenshot -m org.gnome.Shell.Screenshot.Screenshot false false "${OUT:-$work}/dialog.png" >/dev/null
python3 -I "$here/consent.py"; finish
[ $rc = 0 ] && ! grep -q 'does not know' "$work/log"; check $? "registered with the portal"
timeout 20 "$bin" shot --dry-run >"$work/log" 2>&1; check $? "its token works"
gdbus call --session -d org.freedesktop.impl.portal.PermissionStore -o /org/freedesktop/impl/portal/PermissionStore -m org.freedesktop.impl.portal.PermissionStore.List screencast
id=$(cat "$HOME/.local/state/wayrecall/portal-token")
gdbus call --session -d org.freedesktop.impl.portal.PermissionStore -o /org/freedesktop/impl/portal/PermissionStore -m org.freedesktop.impl.portal.PermissionStore.Lookup screencast "$id" | cut -c1-300

# Declining the dialog is final too.
rm -f "$HOME/.local/state/wayrecall/portal-token"
timeout 60 "$bin" shot --dry-run >"$work/log" 2>&1 & pid=$!
python3 -I "$here/consent.py" cancel; finish; [ $rc = 3 ] && grep -q declined "$work/log"; check $? "declining is final (rc=$rc)"

[ $fails = 0 ] || { cat "$work/log"; tail -8 "$work/xdpg.log" "$work/xdp.log"; }
echo "failures: $fails"; exit $((fails>0))
