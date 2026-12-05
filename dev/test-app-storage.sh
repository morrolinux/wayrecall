#!/usr/bin/env bash
# The app's storage tab on headless Sway: connecting a real bucket. Needs the
# release build of the app and the examples, and a bucket as for dev/test-s3.sh:
#   PODMAN_ARGS="$(dev/s3-env)" dev/run dev/test-app-storage.sh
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
: "${WAYRECALL_S3_ENDPOINT:?no bucket given}"
field() { click "$1" "$2" .3; ctrl a; typed "$3"; }

arch=$work/arch; pass=$("$bin/examples/demo" "$arch"); [ -n "$pass" ]; check $? "made-up archive"
"$bin/wayrecall-app" --archive "$arch" >"$work/log" 2>&1 & p=$!; sleep 4
shot 01-locked; click 22 978; click 880 319; shot 02-storage
click 790 360; shot 03-form; over 02-storage 03-form 0.005; check $? "the form for a bucket, while locked"
field 767 344 "$WAYRECALL_S3_ENDPOINT"; field 767 372 "$WAYRECALL_S3_BUCKET"; field 767 400 "$WAYRECALL_S3_REGION"
field 767 428 "$WAYRECALL_S3_WRITE_ID"; field 767 456 "$WAYRECALL_S3_WRITE_SECRET"
field 767 484 "$WAYRECALL_S3_READ_ID"; field 767 512 wrong; shot 04-filled
click 579 677 6; shot 05-refused
[ ! -e "$arch/storage.json" ]; check $? "a wrong key to read: nothing kept"
part 04-filled 05-refused 500 690 1100 720; check $? "and it says why"
# The message moved the panel up.
field 767 497 "$WAYRECALL_S3_READ_SECRET"; click 579 662 6; shot 06-connected
[ -e "$arch/storage.json" ] && [ "$(stat -c %a "$arch/storage.json")" = 600 ]; check $? "connected: kept, private"
jq -e --arg e "$WAYRECALL_S3_ENDPOINT" --arg b "$WAYRECALL_S3_BUCKET" --arg w "$WAYRECALL_S3_WRITE_ID" \
  '.endpoint == $e and .bucket == $b and .write.id == $w and .delay_s == 0 and .buffer_bytes == 21474836480' "$arch/storage.json" >/dev/null; check $? "as typed"
! grep -q "$WAYRECALL_S3_READ_SECRET" "$arch/storage.json" && ! grep -q "$WAYRECALL_S3_READ_ID" "$arch/storage.json"; check $? "the key to read is encrypted"
over 05-refused 06-connected 0.01; check $? "shows the bucket"
key Escape; sleep 1; kill $p; wait $p 2>/dev/null
"$bin/wayrecall-app" --archive "$arch" >"$work/log" 2>&1 & p=$!; sleep 4
click 22 978; click 880 319; shot 07-again; over 02-storage 07-again 0.01 && over 03-form 07-again 0.005; check $? "the bucket is shown again, not the form"
click 562 627 6; shot 08-tried; over 07-again 08-tried 0.0005; check $? "the connection is tried"
kill $p; echo "$fails failures"; [ $fails = 0 ]
