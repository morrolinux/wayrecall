#!/usr/bin/env bash
# Headless end-to-end test against Sway. Run through: dev/run dev/test-sway.sh
set -uo pipefail
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then exec dbus-run-session -- "$0" "$@"; fi
bin=/src/target/release/wayrecall
work=$(mktemp -d)
export HOME=$work/home XDG_RUNTIME_DIR=$work/run XDG_CURRENT_DESKTOP=sway
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman WLR_HEADLESS_OUTPUTS=2
mkdir -p -m 700 "$HOME/.config/xdg-desktop-portal" "$HOME/.config/xdg-desktop-portal-wlr" "$XDG_RUNTIME_DIR"
printf '[preferred]\ndefault=wlr\n' > "$HOME/.config/xdg-desktop-portal/portals.conf"
# xdg-desktop-portal-wlr without a chooser picks a screen by itself.
printf '[screencast]\nchooser_type=none\n' > "$HOME/.config/xdg-desktop-portal-wlr/config"
# No symmetry, so a wrong rotation or mirror cannot pass unnoticed.
python3 -I - "$work" <<'P'
import sys
from PIL import Image
w=sys.argv[1]
def make(path, k):
    im=Image.new('RGB',(640,360)); px=im.load()
    for y in range(360):
        for x in range(640):
            px[x,y]=(x*255//640, y*255//360, (k*255 if x<200 and y<90 else 0))
    im.save(path)
make(w+'/a.png',1); make(w+'/b.png',0)
P
cat > "$work/sway.conf" <<C
output HEADLESS-1 resolution 1280x720 position 0 0 bg $work/a.png stretch
output HEADLESS-2 resolution 800x600 position 1280 0 bg $work/b.png stretch
C
fails=0
check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; fails=$((fails+1)); fi; }
sway -c "$work/sway.conf" >"$work/sway.log" 2>&1 &
for _ in $(seq 50); do WAYLAND_DISPLAY=$(cd "$XDG_RUNTIME_DIR" && ls | grep -m1 -E '^wayland-[0-9]+$') && break; sleep .1; done
export WAYLAND_DISPLAY SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.*.sock)
sleep 2
$bin probe

# Mean absolute difference per channel against grim, 0..255.
compare() {
python3 -I - "$1" "$2" <<'P'
import sys
from PIL import Image, ImageChops, ImageStat
a=Image.open(sys.argv[1]).convert('RGB'); b=Image.open(sys.argv[2]).convert('RGB')
if a.size!=b.size: print('size',a.size,b.size); sys.exit(1)
d=sum(ImageStat.Stat(ImageChops.difference(a,b)).mean)/3
print('diff %.2f'%d); sys.exit(0 if d<3 else 1)
P
}
negative() {
  rm -rf "$work/out"; $bin shot --backend ext --output HEADLESS-1 --debug-plain "$work/out" >/dev/null 2>&1
  for op in FLIP_LEFT_RIGHT FLIP_TOP_BOTTOM ROTATE_180; do
    python3 -I -c 'import sys; from PIL import Image; Image.open(sys.argv[1]).transpose(getattr(Image.Transpose,sys.argv[3])).save(sys.argv[2])' "$work"/out/*.jpg "$work/neg.png" $op
    ! compare "$work"/out/*.jpg "$work/neg.png" >"$work/neg.log"; check $? "control: $op is detected ($(cat "$work/neg.log"))"
  done
}
one() { # backend label
  rm -rf "$work/out"; $bin shot --backend "$1" --output HEADLESS-1 --quality 95 --debug-plain "$work/out" >"$work/log" 2>&1
  local rc=$?; [ $rc = 0 ] || { cat "$work/log"; check 1 "$2"; return; }
  grim -o HEADLESS-1 "$work/ref.png"
  r=$(compare "$work"/out/*HEADLESS-1.jpg "$work/ref.png"); check $? "$2 ($r)"
}
negative
for t in normal 90 180 270 flipped flipped-90 flipped-180 flipped-270; do
  swaymsg -q output HEADLESS-1 transform $t; sleep .7
  for b in ext wlr; do one $b "$b transform $t"; done
done
swaymsg -q output HEADLESS-1 transform normal; sleep .5
swaymsg -q output HEADLESS-1 scale 1.5; sleep .7; for b in ext wlr; do one $b "$b scale 1.5"; done
swaymsg -q output HEADLESS-1 scale 1; sleep .5
[ "$($bin shot --dry-run 2>/dev/null | wc -l)" = 2 ]; check $? "auto captures both screens"
$bin shot --dry-run >"$work/log" 2>&1; grep -q 'backend: ext' "$work/log"; check $? "auto picks ext"
! $bin shot --dry-run --output NOPE >/dev/null 2>&1; check $? "unknown screen fails"
[ "$(stat -c %a "$work/out")$(stat -c %a "$work"/out/*.jpg | head -1)" = 700600 ]; check $? "private file modes"

# Hotplug while running.
for b in ext wlr; do
  $bin run --verbose --dry-run --backend $b --interval 0.5 --count 14 >"$work/hot" 2>"$work/hot.err" & p=$!
  sleep 1.5; swaymsg -q create_output; sleep 2; new=$(swaymsg -t get_outputs -r | grep -o '"name": "HEADLESS-[0-9]*"' | tail -1 | grep -o 'HEADLESS-[0-9]*')
  swaymsg -q output "$new" unplug; wait $p; rc=$?
  n=$(grep -c "^$new " "$work/hot"); t=$(tail -2 "$work/hot" | grep -c "^$new ")
  [ $rc = 0 ] && [ "$n" -ge 2 ] && [ "$t" = 0 ]; check $? "$b hotplug add/remove (rc=$rc seen=$n)"
  swaymsg -q output HEADLESS-2 power off; sleep .5
  $bin shot --dry-run --backend $b >"$work/dpms" 2>"$work/dpms.err"; rc=$?
  grep -q '^HEADLESS-1' "$work/dpms" && [ $rc = 0 ]; check $? "$b survives a powered-off screen ($(grep HEADLESS-2 "$work/dpms" "$work/dpms.err" | tail -1 | cut -c1-90))"
  swaymsg -q output HEADLESS-2 power on; sleep .5
done

# Portal.
pipewire >"$work/pw.log" 2>&1 & sleep .5; wireplumber >"$work/wp.log" 2>&1 & sleep 1.5
dbus-update-activation-environment --all
libexec=/usr/libexec
$libexec/xdg-desktop-portal-wlr -l DEBUG >"$work/xdpw.log" 2>&1 & sleep 1
$libexec/xdg-desktop-portal -v >"$work/xdp.log" 2>&1 & sleep 2
rm -rf "$work/out"; timeout 60 $bin shot --backend portal --quality 95 --debug-plain "$work/out" >"$work/log" 2>&1; rc=$?
cat "$work/log"; check $rc "portal shot"
if [ $rc = 0 ]; then
  f=$(ls "$work"/out/*.jpg | head -1); o=$(basename "$f" .jpg | cut -d- -f2-); grim -o "$o" "$work/ref.png"
  r=$(compare "$f" "$work/ref.png"); check $? "portal content matches $o ($r)"
fi
ls -l "$HOME/.local/state/wayrecall" 2>/dev/null
# Content that changes while the stream runs must show up.
rm -rf "$work/out"; timeout 60 $bin run --verbose --backend portal --interval 2 --count 3 --quality 95 --debug-plain "$work/out" >"$work/log" 2>&1 & p=$!
sleep 3; swaymsg -q "output * bg #00ff00 solid_color"; wait $p; rc=$?
set -- "$work"/out/*.jpg
if [ $rc = 0 ] && [ $# -ge 3 ]; then
  o=$(basename "$3" .jpg | cut -d- -f2-); grim -o "$o" "$work/ref.png"; r=$(compare "$3" "$work/ref.png"); check $? "portal follows changes ($r)"
  ! compare "$1" "$3" >"$work/neg.log"; check $? "control: content did change ($(cat "$work/neg.log"))"
else cat "$work/log"; check 1 "portal run"; fi
$bin shot --dry-run --backend portal >"$work/log" 2>&1; rc=$?; cat "$work/log"; check $rc "portal second start"
swaymsg -q "output * bg $work/a.png stretch"
for t in 90 180 270 flipped flipped-90 flipped-180 flipped-270; do
  swaymsg -q output HEADLESS-1 transform $t; sleep .7
  one portal "portal transform $t"
done
[ $fails = 0 ] || { tail -15 "$work/xdpw.log"; tail -8 "$work/xdp.log"; }
echo "failures: $fails"; kill $(jobs -p) 2>/dev/null; exit $((fails>0))
