#!/usr/bin/env bash
# The app on headless Sway, driven with keyboard and mouse, on made-up days.
# Needs the release build of the app and all the examples (cargo build
# --release --workspace --examples). Pictures go to $SHOTS.
#   dev/run dev/test-app.sh
set -u
here=$(cd "$(dirname "$0")" && pwd); bin=$here/../target/release
work=$(mktemp -d); export HOME=$work/home XDG_RUNTIME_DIR=$work/rt TZ=Europe/Rome LIBGL_ALWAYS_SOFTWARE=1
mkdir -p "$HOME"; mkdir -m 700 "$XDG_RUNTIME_DIR"; fails=0; shots=${SHOTS:-$work/shots}; mkdir -p "$shots"
check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; fails=$((fails+1)); fi; }
printf 'output * mode 1600x1000\ndefault_border none\n' >"$work/sway.conf"
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c "$work/sway.conf" >"$work/sway.log" 2>&1 &
for _ in $(seq 100); do WAYLAND_DISPLAY=$(ls "$XDG_RUNTIME_DIR" | grep -m1 -E '^wayland-[0-9]+$') && break; sleep .1; done
export WAYLAND_DISPLAY; sleep 1; export SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc*)
# Without a keyboard that stays, the first key of each wtype is lost.
wtype -s 2000000 & sleep .5
shot() { grim "$shots/$1.png"; }
# Share of the picture that differs.
differ() { python3 -I -c 'import sys
from PIL import Image, ImageChops
a,b=(Image.open(p).convert("L") for p in sys.argv[1:3])
d=ImageChops.difference(a,b).point(lambda v: 255*(v>24)); print("%.3f"%(sum(1 for v in d.getdata() if v)/(d.width*d.height)))' "$shots/$1.png" "$shots/$2.png"; }
over() { awk -v x="$(differ "$1" "$2")" -v y="$3" 'BEGIN {exit !(x>y)}'; }
# Whether a part of two pictures differs: X0 Y0 X1 Y1.
part() { python3 -I -c 'import sys
from PIL import Image, ImageChops
box=tuple(int(v) for v in sys.argv[3:7])
a,b=(Image.open(p).convert("L").crop(box) for p in sys.argv[1:3])
sys.exit(ImageChops.difference(a,b).getbbox() is None)' "$shots/$1.png" "$shots/$2.png" "$3" "$4" "$5" "$6"; }
mkfifo "$work/mouse"; "$bin/examples/pointer" 1600 1000 <"$work/mouse" & exec 9>"$work/mouse"
at() { echo "move $1 $2" >&9; sleep .4; }
click() { at "$1" "$2"; echo click >&9; sleep "${3:-1.5}"; }
drag() { at "$1" "$2"; echo down >&9; echo "drag $3 $4" >&9; echo up >&9; sleep 1.5; }
typed() { wtype -s 200 -d 15 "$1"; sleep .5; }
key() { wtype -s 200 -k "$1"; sleep 1; }
ctrl() { wtype -s 200 -M ctrl "$1" -m ctrl; sleep .5; }

arch=$work/arch; pass=$("$bin/examples/demo" "$arch"); [ -n "$pass" ]; check $? "made-up archive"
"$bin/wayrecall-app" --archive "$work/none" >"$work/log" 2>&1; [ $? = 1 ] && grep -q 'wayrecall init' "$work/log"; check $? "no archive: says so"
"$bin/wayrecall-app" --archive "$arch" --lock-after 1 >"$work/log" 2>&1 & p=$!; sleep 4
swaymsg -t get_tree | grep -q '"app_id": "io.github.morrolinux.wayrecall.app"'; check $? "a window"
shot 01-locked; click 22 978; shot 01a-settings; over 01-locked 01a-settings 0.005; check $? "settings open while locked"
click 697 319; shot 01b-screens; click 816 319; shot 01d-keep; click 760 319; shot 01c-audio
click 607 360; click 1059 678; at 800 900; shot 01e-closed; over 01-locked 01e-closed 0.002; [ $? = 1 ]; check $? "saved, and closed"
jq -e '.audio == ["mic"] and .slot_minutes == 5' "$arch/settings.json" >/dev/null; check $? "as the settings say"
typed "abacus abacus"; key Return; sleep 4; shot 02-refused; over 01-locked 02-refused 0.0005; check $? "a wrong passphrase is refused"
printf '%s\n' "$pass" | wl-copy; sleep 1; ctrl v; shot 02b-pasted; key Return; sleep 10; shot 03-home; over 02-refused 03-home 0.03; check $? "unlocked with a pasted passphrase: cards"
click 1312 20; shot 03b-menu; over 03-home 03b-menu 0.0005; check $? "menu of the thumbnails"
prefs=$HOME/.config/wayrecall/app.json
click 1311 48; click 1311 97; key Escape; at 1400 700; sleep 4; shot 03c-two; over 03-home 03c-two 0.02; check $? "two screens in the thumbnails"
[ "$(jq -c .hidden "$prefs")" = '["DP-1","DP-3"]' ]; check $? "the choice is kept"
click 1312 20; shot 03d; click 1311 72; click 1311 121; key Escape; at 1400 700; sleep 1; [ "$(jq '.hidden | length' "$prefs")" = 3 ]; check $? "the last screen stays ($(jq -c .hidden "$prefs"))"
click 1312 20; click 1311 48; click 1311 72; click 1311 97; key Escape; at 1400 700; sleep 2; jq -c .hidden "$prefs"
at 380 130; sleep 2; shot 04-hover
python3 -I -c 'import sys
from PIL import Image
im=Image.open(sys.argv[1]).convert("RGB")
r,g,b=max((im.getpixel((x,175)) for x in range(376,385)), key=lambda p: p[0]-p[2]); print(r,g,b); sys.exit(not (r>150 and r-b>90))' "$shots/04-hover.png" >/dev/null; check $? "the progress line is above the pictures"
echo 'wheel 30' >&9; sleep 4; shot 05-scrolled; over 03-home 05-scrolled 0.05; check $? "scrolls"
click 1570 900 4; shot 06-oldest; over 05-scrolled 06-oldest 0.02; check $? "the dates go to the oldest day"
ctrl f; typed "fattura marco"; sleep 6; shot 06b-none; ctrl a; typed "margine marco"; sleep 6; shot 07-found; over 06b-none 07-found 0.004; check $? "only where both are in one scene"
 over 06-oldest 07-found 0.02; check $? "seen and said together"
click 150 160 5; shot 08-result; over 07-found 08-result 0.1; check $? "a result opens its scene"
at 400 400; echo "wheel -8" >&9; sleep 2; shot 08b-zoomed; over 08-result 08b-zoomed 0.1; check $? "the wheel magnifies a screen"
echo "down middle" >&9; echo "drag 600 500" >&9; sleep .6; echo "up middle" >&9; sleep 1; shot 08c-moved; over 08b-zoomed 08c-moved 0.05; check $? "the middle button moves it"
echo "wheel 40" >&9; sleep 2; shot 08d-back; over 08-result 08d-back 0.01; [ $? = 1 ]; check $? "magnified no more: as at first"
at 400 400; echo "click right" >&9; sleep 1; at 440 415; echo click >&9; sleep 3; wl-paste --list-types | grep -q image/png; check $? "the picture is copied"
at 1450 200; sleep 1; shot 08e-text; echo "wheel 25" >&9; sleep 3; shot 08f-text; part 08e-text 08f-text 0 820 90 850; check $? "scrolling the text moves the time"
sleep 3; shot 08g-text; part 08f-text 08g-text 1300 40 1600 800; [ $? = 1 ]; check $? "and the text stays where it was put"
at 400 400
key Escape; sleep 2; shot 09-scene
click 40 874; at 400 400; sleep 1; shot 09h-hidden; over 09-scene 09h-hidden 0.02; check $? "a click on its lane hides a screen"
click 40 874; at 400 400; sleep 1; shot 09i-shown; over 09-scene 09i-shown 0.005; [ $? = 1 ]; check $? "and shows it again"
key a; key a; sleep 1; shot 09j-faster; key space; sleep 1; part 09-scene 09j-faster 820 825 960 850; check $? "A plays faster, and says how much"
key Escape; sleep 1; shot 10-back; over 09-scene 10-back 0.05; check $? "Escape: all screens, then back"
click 150 160 4; key Escape; sleep 2; shot 11-scene; drag 436 560 600 560; shot 11b-resized; over 11-scene 11b-resized 0.02; check $? "an edge can be dragged"
key Escape; sleep 1; ctrl f; ctrl a; key BackSpace; sleep 2; click 420 160 5; shot 12-scene; over 10-back 12-scene 0.05; check $? "a card opens its scene"
key space; sleep 2; shot 13-playing; kill -0 $p; check $? "playing without a sound card does no harm"
key Escape; sleep 1; key Escape; sleep 1
at 800 600; sleep 1; shot 15-all
# Applied at once: Escape only closes the options.
click 995 20; click 804 127; key Escape; sleep 2; shot 15b-week; over 15-all 15b-week 0.05; check $? "a range without words: only those days"
part 15-all 15b-week 500 40 1100 66; check $? "and what they take, under the search"
click 995 20; click 835 101; key Escape; sleep 2; shot 15d-minutes; over 15b-week 15d-minutes 0.01; check $? "the last 30 minutes: nothing recorded then"
click 995 20; click 740 101; key Escape; sleep 2; shot 15c-all; part 15-all 15c-all 500 40 1100 66; [ $? = 1 ]; check $? "any time again: all of them"
day=$(date -u -d yesterday +%F)
click 995 20; click 740 153; click 760 187; typed "$day"; click 760 213; typed "$day"; key Escape; sleep 2; shot 15e-day; over 15c-all 15e-day 0.01; check $? "between: one whole day"
click 995 20; click 886 187; typed "9:30"; click 886 213; typed "10:00"; shot 15f-typed; key Escape; sleep 2; shot 15g-times; over 15e-day 15g-times 0.01; check $? "between two times of it: fewer scenes"
click 995 20; click 915 252; key Escape; sleep 2; shot 15h-reset; part 15-all 15h-reset 500 40 1100 66; [ $? = 1 ]; check $? "reset: all of them"
sleep 65; at 500 500; sleep 1; shot 14-relocked; over 01-locked 14-relocked 0.02; [ $? = 1 ]; check $? "locked again after a minute without use"
kill -0 $p; check $? "still running"
grep -i -E 'panic|error' "$work/log" | head; ! grep -qi panic "$work/log"; check $? "no panic"
kill $p; wait $p 2>/dev/null
echo "failures: $fails"; kill $(jobs -p) 2>/dev/null; exit $((fails>0))
