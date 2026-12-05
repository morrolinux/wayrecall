#!/usr/bin/env bash
# End-to-end test of sending the archive to a real bucket, on headless Sway.
# Needs the release build and a bucket with a key that only writes and one
# that only reads (WAYRECALL_S3_* as in crates/storage/tests/garage.rs):
#   PODMAN_ARGS="$(dev/s3-env)" dev/run dev/test-s3.sh
# What it sends is deleted at the end. curl's own SigV4 looks at the bucket,
# independently of wayrecall's.
set -u
here=$(cd "$(dirname "$0")" && pwd); bin=$here/../target/release/wayrecall
: "${WAYRECALL_S3_ENDPOINT:?no bucket given}"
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
local_packs() { ls "$arch/packs" | wc -l; }
s3() { # role method key-or-query
  local id secret; eval "id=\$WAYRECALL_S3_$1_ID secret=\$WAYRECALL_S3_$1_SECRET"
  curl -s -g --aws-sigv4 "aws:amz:$WAYRECALL_S3_REGION:s3" --user "$id:$secret" -X "$2" \
    "$WAYRECALL_S3_ENDPOINT/$WAYRECALL_S3_BUCKET/$3"
}
keys() { s3 READ GET "?list-type=2&prefix=$1" | grep -o '<Key>[^<]*</Key>' | sed 's/<[^>]*>//g'; }

out=$(python3 -I "$here/pty-init.py" - "$bin" init); check $? "init"
IFS='|' read -r pass recovery echoed <<<"$out"
run --count 4; check $? "recorded before any bucket"
[ "$(local_packs)" -ge 2 ]; check $? "packs kept here"
device=$(basename "$(ls "$arch"/manifests/*.log)" .log)

keys_in() { printf '%s\n%s\n%s\n%s\n' "$WAYRECALL_S3_WRITE_ID" "$WAYRECALL_S3_WRITE_SECRET" "$1" "$2"; }
keys_in "$WAYRECALL_S3_READ_ID" wrong | "$bin" storage set --endpoint "$WAYRECALL_S3_ENDPOINT" --bucket "$WAYRECALL_S3_BUCKET" --region "$WAYRECALL_S3_REGION" >"$work/log" 2>&1
[ $? = 1 ] && [ ! -e "$arch/storage.json" ] && grep -q 'key to read does not work' "$work/log"; check $? "set refuses a key to read that does not work"
printf '%s\n%s\n%s\n%s\n' "$WAYRECALL_S3_WRITE_ID" wrong a b | "$bin" storage set --endpoint "$WAYRECALL_S3_ENDPOINT" --bucket "$WAYRECALL_S3_BUCKET" --region "$WAYRECALL_S3_REGION" >"$work/log" 2>&1
[ $? = 1 ] && [ ! -e "$arch/storage.json" ] && grep -q 'does not work' "$work/log"; check $? "set refuses a key to write that does not work"
keys_in "$WAYRECALL_S3_READ_ID" "$WAYRECALL_S3_READ_SECRET" | "$bin" storage set --endpoint "$WAYRECALL_S3_ENDPOINT" --bucket "$WAYRECALL_S3_BUCKET" --region "$WAYRECALL_S3_REGION" >"$work/log" 2>&1
check $? "set"
[ "$(stat -c %a "$arch/storage.json")" = 600 ] && ! grep -q "$WAYRECALL_S3_READ_ID" "$arch/storage.json"; check $? "the key to read is not in clear"
grep -q 'will be sent, then deleted here' "$work/log"; check $? "set says what is here will be sent"
keys_in a b | "$bin" storage set --endpoint https://elsewhere.example --bucket x --region x >"$work/log" 2>&1
[ $? = 1 ] && grep -q 'already' "$work/log"; check $? "set refuses to move to another bucket"

unlock storage check >"$work/check" 2>&1; check $? "storage check"
grep -q 'ok   the key to write cannot read' "$work/check" && grep -q 'ok   the key to read cannot write' "$work/check" && grep -q 'ok   the storage checks what it receives' "$work/check"; check $? "check: keys apart, checksum verified"
grep -q 'WARN the key to write can replace' "$work/check" && grep -q 'WARN the key to write can delete' "$work/check"; check $? "check: what Garage cannot prevent is said"
[ -z "$(keys check/)" ]; check $? "check leaves nothing behind"

run --count 4; check $? "record with the bucket"
grep -q 'sending to the bucket' "$work/log"; [ $? != 0 ]; check $? "no sending errors"
[ "$(local_packs)" = 0 ] && [ -z "$(ls "$arch/open")" ]; check $? "everything sent at stop, nothing left here"
[ "$(keys "epochs/$device/" | wc -l)" = 1 ] && [ -n "$(keys "manifests/$device/")" ] && [ -n "$(keys "retention/$device")" ] && [ -n "$(keys account/account.json)" ]; check $? "keys of months, manifest, rule and account in the bucket"
n=$(keys "packs/$device/" | wc -l); m=$(wc -l <"$arch/manifests/$device.log"); [ "$n" = "$m" ]; check $? "every pack in the bucket ($n of $m)"
for k in $(keys "packs/$device/" | head -3); do
  s3 READ GET "$k" | grep -qaP '\xff\xd8\xff\xe0..JFIF|webm|OpusHead|x-wayrecall'; [ $? != 0 ] || { check 1 "plain content in $k"; }
done
check 0 "nothing readable in the bucket"
[ "$(total)" = 8 ]; check $? "all 8 pictures listed, read from the bucket"
rm -rf "$work/x"; unlock export --level full --out "$work/x" >/dev/null 2>&1 && [ "$(ls "$work/x" | wc -l)" = 8 ]; check $? "export from the bucket"
grim "$work/ref.png"
python3 -I - "$(ls "$work/x"/*-full.png | tail -1)" "$work/ref.png" <<'P'
import sys
from PIL import Image, ImageChops, ImageStat
a, b = (Image.open(p).convert('RGB') for p in sys.argv[1:])
sys.exit(sum(ImageStat.Stat(ImageChops.difference(a, b)).mean) / 3 >= 3)
P
check $? "the picture from the bucket is the screen"
"$bin" verify >"$work/log" 2>&1; check $? "verify without keys: sent packs are not missing"
unlock verify --deep >"$work/log" 2>&1; check $? "verify --deep decrypts everything from the bucket"
unlock storage verify >"$work/log" 2>&1; check $? "storage verify"
"$bin" storage status >"$work/log" 2>&1 && grep -q "$m of $m packs sent" "$work/log" && grep -q 'last sent' "$work/log"; check $? "status"
printf '%s\n' "$recovery" | "$bin" list --recovery --level full >"$work/log" 2>&1 && [ "$(grep -c HEADLESS "$work/log")" = 8 ]; check $? "recovery key reads the bucket too"

# Tampering by the storage is refused.
k=$(keys "packs/$device/full/" | head -1)
s3 READ GET "$k" >"$work/pack"; python3 -I -c 'import sys; b=bytearray(open(sys.argv[1],"rb").read()); b[-5]^=1; open(sys.argv[1],"wb").write(b)' "$work/pack"
curl -s -g --aws-sigv4 "aws:amz:$WAYRECALL_S3_REGION:s3" --user "$WAYRECALL_S3_WRITE_ID:$WAYRECALL_S3_WRITE_SECRET" -X PUT --data-binary @"$work/pack" "$WAYRECALL_S3_ENDPOINT/$WAYRECALL_S3_BUCKET/$k"
unlock verify --deep >"$work/log" 2>&1; [ $? = 1 ]; check $? "a changed pack in the bucket is found"
unlock storage verify >"$work/log" 2>&1; check $? "same size: only decrypting finds it (storage verify compares sizes)"

# Without network: kept here, sent later.
cp "$arch/storage.json" "$work/storage.json"
python3 -I -c 'import json,sys; p=sys.argv[1]; c=json.load(open(p)); c["endpoint"]="https://127.0.0.1:9"; json.dump(c,open(p,"w"))' "$arch/storage.json"
before=$(local_packs); run --count 4; check $? "records while the bucket cannot be reached"
grep -q 'trying again later' "$work/log" && [ "$(grep -c 'trying again later' "$work/log")" = 1 ]; check $? "said once"
[ "$(local_packs)" -gt "$before" ]; check $? "kept here meanwhile"
# A limit of 1 byte: recording pauses.
python3 -I -c 'import json,sys; p=sys.argv[1]; c=json.load(open(p)); c["buffer_bytes"]=1; json.dump(c,open(p,"w"))' "$arch/storage.json"
# Paused until sent, like a locked screen: rounds do not count meanwhile.
"$bin" run --verbose --keep-all --interval 0.3 --count 6 >"$work/log" 2>&1 & p=$!; sleep 4; kill -TERM $p; wait $p; check $? "full buffer pauses, and stopping still works"
grep -q 'reached its limit' "$work/log" && [ "$(grep -c '^HEADLESS-1 ' "$work/log")" -le 1 ]; check $? "full buffer pauses recording"
cp "$work/storage.json" "$arch/storage.json"; chmod 600 "$arch/storage.json"
run --count 2; check $? "back online"
[ "$(local_packs)" = 0 ]; check $? "what waited is sent"
unlock storage verify >"$work/log" 2>&1; check $? "the bucket matches the manifest"
unlock list --level text >"$work/log" 2>/dev/null; grep -q buffer "$work/log" || unlock export --level text --out "$work/ev" >/dev/null 2>&1; grep -qs '"buffer"' "$work"/ev/*recorder* ; check $? "the pause is noted with its reason"

# Back to this PC only.
"$bin" run --verbose --keep-all --interval 0.3 >"$work/log" 2>&1 & p=$!; sleep 3
unlock storage leave >"$work/leave" 2>&1; [ $? = 1 ] && grep -q 'stop it first' "$work/leave"; check $? "leave waits for the recorder to stop"
kill -TERM $p; wait $p
n=$(keys "packs/$device/" | wc -l)
unlock storage leave >"$work/leave" 2>&1; [ $? = 1 ] && grep -q 'differs from the manifest' "$work/leave"; check $? "leave refuses the pack the bucket changed"
[ "$(keys "packs/$device/" | wc -l)" = "$n" ] && [ -e "$arch/storage.json" ]; check $? "and deletes nothing in the bucket"
python3 -I -c 'import sys; b=bytearray(open(sys.argv[1],"rb").read()); b[-5]^=1; open(sys.argv[1],"wb").write(b)' "$work/pack"
curl -s -g --aws-sigv4 "aws:amz:$WAYRECALL_S3_REGION:s3" --user "$WAYRECALL_S3_WRITE_ID:$WAYRECALL_S3_WRITE_SECRET" -X PUT --data-binary @"$work/pack" "$WAYRECALL_S3_ENDPOINT/$WAYRECALL_S3_BUCKET/$k"
before=$(total)  # the pack the bucket changed is whole again
unlock storage leave >"$work/leave" 2>&1; check $? "leave"
grep -q 'brought back; the bucket is forgotten' "$work/leave"; check $? "leave says what it did"
[ -z "$(keys "packs/$device/")$(keys "manifests/$device/")$(keys "epochs/$device/")$(keys "retention/$device")$(keys "account/certificates/$device")" ]; check $? "nothing of this PC left in the bucket"
[ ! -e "$arch/storage.json" ] && [ ! -e "$arch/upload.json" ]; check $? "the bucket is forgotten"
[ "$(local_packs)" = "$(wc -l <"$arch/manifests/$device.log")" ]; check $? "every pack here"
after=$(total); [ "$after" = "$before" ]; check $? "all pictures listed, from here ($before, $after)"
unlock verify --deep >"$work/log" 2>&1; check $? "verify --deep, here"
run --count 2; check $? "records here again"
[ "$(local_packs)" -gt "$n" ] && [ -z "$(keys "packs/$device/")" ]; check $? "and keeps it here"

# Clean up what this test sent.
for p in "packs/$device/" "manifests/$device/" "epochs/$device/" "retention/$device" "account/certificates/$device"; do
  for k in $(keys "$p"); do s3 WRITE DELETE "$k"; done
done
[ -z "$(keys "packs/$device/")$(keys "manifests/$device/")" ]; check $? "cleaned up"
kill $sway; echo "$fails failures"; [ $fails = 0 ]
