#!/usr/bin/env bash
# End-to-end test of the encrypted archive on headless Sway. Needs the release
# build. With a small tmpfs on /small it also tests a full disk:
#   PODMAN_ARGS="--tmpfs /small:size=3m" dev/run dev/test-archive.sh
set -u
here=$(cd "$(dirname "$0")" && pwd); bin=$here/../target/release/wayrecall
work=$(mktemp -d); export HOME=$work/home XDG_RUNTIME_DIR=$work/rt XDG_DATA_HOME=$work/data
mkdir -p "$HOME"; mkdir -m 700 "$XDG_RUNTIME_DIR"; fails=0
check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; fails=$((fails+1)); fi; }
python3 -I -c 'import sys
from PIL import Image
a=Image.radial_gradient("L").resize((800,600)); b=Image.linear_gradient("L").resize((800,600))
Image.merge("RGB",(a,b,a.transpose(Image.Transpose.FLIP_LEFT_RIGHT))).save(sys.argv[1])' "$work/a.png"
echo "output * mode 800x600
output * bg $work/a.png stretch" >"$work/sway.conf"
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c "$work/sway.conf" >"$work/sway.log" 2>&1 & sway=$!
for _ in $(seq 100); do WAYLAND_DISPLAY=$(ls "$XDG_RUNTIME_DIR" | grep -m1 -E '^wayland-[0-9]+$') && break; sleep .1; done
export WAYLAND_DISPLAY; sleep 2
arch=$XDG_DATA_HOME/wayrecall
run() { "$bin" run --verbose --keep-all --interval 0.3 "$@" >"$work/log" 2>&1; }
unlock() { printf '%s\n' "$pass" | "$bin" "$@"; }
total() { unlock list --level full --from 2020-01-01 --to 2099-01-01 2>/dev/null | wc -l; }

"$bin" shot >"$work/log" 2>&1; [ $? = 3 ] && grep -q 'wayrecall init' "$work/log"; check $? "no archive: says to run init"
"$bin" init </dev/null >"$work/log" 2>&1; [ $? = 1 ] && [ ! -e "$arch" ]; check $? "init without a terminal creates nothing"
out=$(python3 -I "$here/pty-init.py" - "$bin" init); check $? "init"
IFS='|' read -r pass recovery echoed <<<"$out"
[ "$(wc -w <<<"$pass")" = 7 ] && [ "$echoed" = 1 ]; check $? "passphrase shown once, not echoed when typed"
[ "$(ls "$XDG_DATA_HOME")" = wayrecall ]; check $? "no leftovers of init"
python3 -I "$here/pty-init.py" - "$bin" init >/dev/null 2>&1; [ $? != 0 ]; check $? "init never replaces an archive"

run --count 4; check $? "run into the archive"
[ "$(total)" = 4 ]; check $? "four records listed"
grim "$work/ref.png"; unlock export --out "$work/x" >/dev/null 2>&1; check $? "export today"
f=$(ls "$work/x"/*-full.png | head -1); t=$(ls "$work/x"/*-thin.jpg | head -1)
python3 -I - "$f" "$work/ref.png" <<'P'
import sys
from PIL import Image, ImageChops, ImageStat
a, b = (Image.open(p).convert('RGB') for p in sys.argv[1:])
d = sum(ImageStat.Stat(ImageChops.difference(a, b)).mean) / 3 if a.size == b.size else 999
print('diff %.2f' % d); sys.exit(d >= 3)
P
check $? "exported picture is the screen"
[ "$(ls "$work/x"/*-thin.jpg | wc -l)" = 1 ]; check $? "one reduced picture in a minute"
# 800x600 is below the limit: same size, lower quality.
[ "$(python3 -I -c 'import sys; from PIL import Image; print(*Image.open(sys.argv[1]).size)' "$t")" = "800 600" ] && [ "$(stat -c %s "$t")" -lt "$(stat -c %s "$f")" ]; check $? "reduced picture"
[ "$(stat -c %a "$work/x")$(stat -c %a "$f")" = 700600 ]; check $? "exported files are private"
# JPEGs start with ff d8 ff e0; nothing like that may be in the archive.
! grep -rqaP '\xff\xd8\xff\xe0..JFIF' "$arch"; check $? "no plain picture in the archive"
grep -qaP '\xff\xd8\xff\xe0..JFIF' "$t"; check $? "control: the search finds a plain picture"

(pass="abacus abacus abacus abacus abacus abacus abacus"; unlock list) >"$work/log" 2>&1; [ $? = 1 ] && ! grep -q HEADLESS "$work/log"; check $? "wrong passphrase"
printf '%s\n' "$recovery" | "$bin" list --level full --recovery >"$work/log" 2>&1 && [ "$(grep -c HEADLESS "$work/log")" = 4 ]; check $? "recovery key"
unlock list --level text >"$work/log" 2>/dev/null; [ "$(grep -c x-wayrecall-event "$work/log")" = 3 ]; check $? "start, screens and stop are noted"
unlock export --level text --out "$work/ev" >/dev/null 2>&1; cat "$work"/ev/*recorder* >"$work/log"; grep -q started "$work/log" && grep -q '"HEADLESS-1","place":\[0,0,800,600\],"pixels":\[800,600\]' "$work/log" && grep -q stopped "$work/log"; check $? "with the place of the screens"
"$bin" verify >"$work/log" && unlock verify --deep >"$work/log"; check $? "verify"

# Stopped politely: nothing left open. Killed: repaired at the next start.
for sig in TERM INT HUP; do
  "$bin" run --verbose --keep-all --interval 0.3 >"$work/log" 2>&1 & p=$!; sleep 1.5; kill -$sig $p; wait $p; rc=$?
  [ $rc = 0 ] && [ -z "$(ls "$arch/open")" ]; check $? "SIG$sig closes the pack (rc=$rc)"
done
# Unchanged pictures are left out, changes are kept.
before=$(total); thin() { unlock list --level thin --from 2020-01-01 --to 2099-01-01 2>/dev/null | wc -l; }; tb=$(thin)
"$bin" run --verbose --interval 0.3 --count 14 >"$work/log" 2>&1 & p=$!; sleep 1.8
export SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.*.sock); swaymsg -q "output * bg #204080 solid_color"; wait $p; check $? "run with deduplication"
n=$(($(total) - before)); u=$(grep -c unchanged "$work/log")
# The background may change in two steps.
[ $n -ge 2 ] && [ $n -le 4 ] && [ $((u + n)) = 14 ]; check $? "14 pictures, $n kept, $u unchanged"
[ $(($(thin) - tb)) = 1 ]; check $? "one reduced picture"
grim "$work/ref.png"; rm -rf "$work/y"; unlock export --level full --out "$work/y" >/dev/null 2>&1
python3 -I - "$(ls "$work/y"/* | tail -1)" "$work/ref.png" <<'P'
import sys
from PIL import Image, ImageChops, ImageStat
a, b = (Image.open(p).convert('RGB') for p in sys.argv[1:])
sys.exit(sum(ImageStat.Stat(ImageChops.difference(a, b)).mean) / 3 >= 3)
P
check $? "the last picture kept is the current screen"
# Video: a period starting mid-pack is decoded from the pack's key picture.
"$bin" run --verbose --keep-all --interval 1 --count 4 >"$work/log" 2>&1 & p=$!; sleep 2.5; mid=$(date +%FT%T); wait $p
rm -rf "$work/m"; unlock export --level full --from "$mid" --out "$work/m" >"$work/log" 2>&1; rc=$?; n=$(ls "$work/m"/*-full.png 2>/dev/null | wc -l)
[ $rc = 0 ] && [ $n -ge 1 ] && [ $n -le 2 ]; check $? "export from the middle of a pack ($n pictures, rc=$rc)"
"$bin" settings --codec jpeg >"$work/log" && grep -qx 'codec: jpeg' "$work/log"; check $? "codec setting"
! "$bin" settings --codec h264 >/dev/null 2>&1; check $? "unknown codec refused"
sleep 1; from=$(date +%FT%T); sleep 1; run --count 2; rm -rf "$work/j"; unlock export --level full --from "$from" --out "$work/j" >/dev/null 2>&1
[ "$(ls "$work/j"/*-full.jpg 2>/dev/null | wc -l)" = 2 ] && [ -z "$(ls "$work/j"/*-full.png 2>/dev/null)" ]; check $? "JPEG when set so"
"$bin" settings --codec av1 >/dev/null; check $? "back to AV1"
"$bin" run --verbose --interval 0.3 >"$work/log" 2>&1 & p=$!; sleep 1; "$bin" retention --apply >"$work/two" 2>&1; rc=$?; kill $p; wait $p
[ $rc = 1 ] && grep -q 'applies it by itself' "$work/two"; check $? "retention is not applied under a running recorder"
"$bin" retention --full 7 --text forever >/dev/null && "$bin" retention >"$work/log" && grep -qx 'full: 7 days' "$work/log" && grep -qx 'text: forever' "$work/log" && grep -qx 'thin: 90 days' "$work/log"; check $? "retention settings"
! "$bin" retention --full 5 --text 4 >/dev/null 2>&1 && ! "$bin" retention --audio forever --text 90 >/dev/null 2>&1; check $? "nothing is kept longer than text"
"$bin" settings --slot 2 | grep -q '2 minutes' && ! "$bin" settings --slot 3 >/dev/null 2>&1 && "$bin" settings --slot 5 >/dev/null; check $? "slot settings"
"$bin" settings --interval 2 --ocr off --audio mic,system --quality 70 >"$work/log" && grep -qx 'audio: mic,system' "$work/log" && grep -qx 'ocr: off' "$work/log" && ! "$bin" settings --audio radio >/dev/null 2>&1 && ! "$bin" settings --interval 0 >/dev/null 2>&1 && "$bin" settings --interval 5 --ocr on --audio none --quality 85 | grep -qx 'audio: none'; check $? "how to record"
! "$bin" retention --full 0 >/dev/null 2>&1 && ! "$bin" retention --full x >/dev/null 2>&1; check $? "bad retention is refused"
now=$(total); "$bin" retention --apply | grep -q '^0 packs deleted' && [ "$(total)" = "$now" ]; check $? "nothing recent is deleted"
before=$(total)
"$bin" run --verbose --keep-all --interval 0.3 >"$work/log" 2>&1 & p=$!; sleep 1.5
"$bin" run --verbose >"$work/two" 2>&1; [ $? = 3 ] && grep -q already "$work/two"; check $? "a second recorder is refused"
[ "$(total)" = "$before" ]; check $? "readable while recording"
"$bin" status >"$work/two"; grep -q 'being recorded' "$work/two"; check $? "status shows what is being recorded"
sleep 1; kill -KILL $p; wait $p 2>/dev/null; n=$(grep -c '^HEADLESS-1 [0-9]' "$work/log")
run --count 1; grep -q recovered "$work/log"; check $? "recovery after kill -9 is reported"
after=$(total); [ $((after - before)) -ge $((n + 1)) ] && [ $((after - before)) -le $((n + 2)) ]; check $? "nothing lost by kill -9 ($before + $n + 1 -> $after)"
unlock verify --deep >"$work/log" 2>&1; check $? "verify after kill -9"

old=$pass; out=$(python3 -I "$here/pty-init.py" "$old" "$bin" change-passphrase); check $? "change passphrase"
IFS='|' read -r pass _ _ <<<"$out"
[ "$(total)" = "$after" ] && [ "$(pass=$old; total)" = 0 ]; check $? "only the new passphrase works"

p=$(ls "$arch"/packs/*.pack | head -1); cp "$p" "$work/saved"
printf 'x' | dd of="$p" bs=1 seek=500 conv=notrunc 2>/dev/null
"$bin" verify >"$work/log" 2>&1; [ $? = 1 ] && grep -q differs "$work/log"; check $? "damage is found without the passphrase"
unlock verify --deep >"$work/log" 2>&1; [ $? = 1 ]; check $? "damage is found with it"
cp "$work/saved" "$p"

# Text is read and found.
show() { LC_ALL=C.UTF-8 foot -o colors.background=ffffff -o colors.foreground=202020 -f 'DejaVu Sans Mono:size=14' sh -c "printf '$1'; sleep 30" >/dev/null 2>&1 & shown=$!; sleep 1.5; }
show 'Fattura 2026/0412 del fornitore Rossi\n\nPerche la riunione era venerdi\n'
"$bin" run --interval 0.5 --count 6 >"$work/log" 2>&1; check $? "run with text reading"; kill $shown
show 'Promemoria: comprare il pane\n'; "$bin" run --interval 0.5 --count 4 >"$work/log" 2>&1; kill $shown
unlock search fattura >"$work/s" 2>"$work/log"; check $? "search"
grep -q 'HEADLESS' "$work/s" && grep -q '    .*Fattura' "$work/s"; check $? "found ($(grep -m1 Fattura "$work/s" | tr -s ' '))"
unlock search perché riunione 2>/dev/null | grep -q riunione; check $? "found whatever the accents"
[ -z "$(unlock search fattura promemoria 2>/dev/null)" ]; check $? "not together, not found"
unlock search promemoria --export "$work/hit" >/dev/null 2>&1; f=$(ls "$work/hit"/*-full.png 2>/dev/null | head -1); [ -n "$f" ]; check $? "the picture of a moment"
[ "$(unlock search "del fornitore" 2>/dev/null | grep -c HEADLESS)" = 1 ] && [ -z "$(unlock search "fornitore del" 2>/dev/null)" ]; check $? "phrases"
! grep -rqa -e Fattura -e Promemoria "$arch"; check $? "no plain text in the archive or index"
rm -rf "$arch/index"; unlock search fattura 2>/dev/null | grep -q Fattura; check $? "the index is rebuilt"
unlock export --level text --out "$work/t" >/dev/null 2>&1; grep -qr Promemoria "$work/t"; check $? "text export"
before=$(unlock list --level text 2>/dev/null | grep -c x-wayrecall-text); "$bin" run --no-ocr --interval 0.5 --count 3 >"$work/log" 2>&1
[ "$(unlock list --level text 2>/dev/null | grep -c x-wayrecall-text)" = "$before" ]; check $? "--no-ocr"

# The recorder must not fill the archive with its own output.
before=$(total)
timeout 60 foot sh -c "seq 1 100; '$bin' run --interval 0.5 --count 12 >/dev/tty 2>&1" >/dev/null 2>&1
n=$(($(total) - before)); [ $n -ge 1 ] && [ $n -le 3 ]; check $? "quiet in a visible terminal ($n of 12 kept)"
before=$(total)
timeout 60 foot sh -c "seq 1 100; '$bin' run --verbose --interval 0.5 --count 12 >/dev/tty 2>&1" >/dev/null 2>&1
n=$(($(total) - before)); [ $n -ge 8 ]; check $? "control: verbose does change the screen ($n of 12 kept)"
after=$(total)

if [ -d /small ]; then
  cp -r "$arch" /small/w; need=$(df --output=avail -k /small | tail -1)
  head -c $(((need - 120) * 1024)) /dev/urandom >/small/fill
  # JPEG: an unchanging screen in AV1 takes almost nothing, and never fills it.
  timeout 20 "$bin" --archive /small/w run --verbose --keep-all --codec jpeg --interval 0.1 --count 60 >"$work/log" 2>&1; rc=$?
  grep -q 'No space' "$work/log"; check $? "full disk is reported (rc=$rc)"
  n=$(grep -c '^HEADLESS-1 [0-9]' "$work/log"); rm /small/fill
  timeout 20 "$bin" --archive /small/w run --verbose --keep-all --interval 0.1 --count 1 >"$work/log" 2>&1; check $? "works again with space"
  got=$(unlock --archive /small/w list --level full --from 2020-01-01 --to 2099-01-01 2>/dev/null | wc -l)
  [ "$got" = $((after + n + 1)) ]; check $? "a full disk loses only what did not fit ($after + $n + 1 = $got)"
  unlock --archive /small/w verify --deep >"$work/log" 2>&1; check $? "verify after a full disk"
else echo "skip full disk: no /small"; fi

[ $fails = 0 ] || tail -20 "$work/log"
# Chosen screens.
export SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc* | head -1); swaymsg -q create_output; sleep 2
"$bin" settings --screens HEADLESS-2 >"$work/log" 2>&1 && grep -qx 'screens: HEADLESS-2' "$work/log"; check $? "screens can be chosen"
from=$(date +%FT%T); sleep 1; run --count 2; unlock list --level full --from "$from" >"$work/two" 2>/dev/null
[ "$(grep -c HEADLESS-2 "$work/two")" = 2 ] && ! grep -q HEADLESS-1 "$work/two"; check $? "only they are captured"
rm -rf "$work/ev"; unlock export --level text --from "$from" --out "$work/ev" >/dev/null 2>&1; cat "$work"/ev/*recorder* | grep screens >"$work/log"; grep -q HEADLESS-2 "$work/log" && ! grep -q HEADLESS-1 "$work/log"; check $? "and noted"
from=$(date +%FT%T); sleep 1; run --count 1 --output HEADLESS-1; unlock list --level full --from "$from" 2>/dev/null | grep -q HEADLESS-1; check $? "--output comes first"
"$bin" settings --screens DP-9 2>&1 | grep -q 'DP-9 is not connected now'; check $? "a screen that is not there is pointed out"
(timeout 4 "$bin" run --interval 0.3 2>&1; true) >"$work/log"; [ "$(grep -c 'no matching screen' "$work/log")" = 1 ]; check $? "said once"
! "$bin" settings --screens all,HEADLESS-1 >/dev/null 2>&1 && "$bin" settings --screens all | grep -qx 'screens: all'; check $? "all again"
from=$(date +%FT%T); sleep 1; run --count 1; [ "$(unlock list --level full --from "$from" 2>/dev/null | grep -c HEADLESS)" = 2 ]; check $? "both are captured"
echo "failures: $fails"; kill $sway; exit $((fails>0))
