#!/usr/bin/env bash
# Pausing the recorder, on headless Sway: dev/run dev/test-pause.sh
# Uses the release build, or BIN.
set -u
here=$(cd "$(dirname "$0")" && pwd); bin=${BIN:-$here/../target/release/wayrecall}
work=$(mktemp -d); export HOME=$work/home XDG_RUNTIME_DIR=$work/rt XDG_DATA_HOME=$work/data
mkdir -p "$HOME"; mkdir -m 700 "$XDG_RUNTIME_DIR"; fails=0
check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; fails=$((fails+1)); fi; }
echo "output * mode 800x600" >"$work/sway.conf"
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c "$work/sway.conf" >"$work/sway.log" 2>&1 &
for _ in $(seq 100); do WAYLAND_DISPLAY=$(ls "$XDG_RUNTIME_DIR" | grep -m1 -E '^wayland-[0-9]+$') && break; sleep .1; done
export WAYLAND_DISPLAY; sleep 2
out=$(python3 -I "$here/pty-init.py" - "$bin" init); check $? "init"
IFS='|' read -r pass _ <<<"$out"
unlock() { printf '%s\n' "$pass" | "$bin" "$@"; }
shots() { grep -c '^HEADLESS' "$work/log"; }
start() { "$bin" run --verbose --keep-all --interval 0.5 >>"$work/log" 2>&1 & rec=$!; }
# Until the recorder answers, at most 10 s.
answers() { for _ in $(seq 100); do "$bin" status 2>/dev/null | grep -q 'recorder: [^n]' && return 0; sleep .1; done; return 1; }

"$bin" status | grep -q 'recorder: not running$'; check $? "status: not running"
"$bin" pause >"$work/said" 2>&1 && grep -q 'not running' "$work/said"; check $? "pause without a recorder"
"$bin" status | grep -q 'not running; paused until `wayrecall resume`'; check $? "status: the pause waits for the recorder"
! "$bin" shot >"$work/said" 2>&1 && grep -q 'recording is paused' "$work/said"; check $? "no shot while paused"
"$bin" resume >/dev/null; check $? "resume"
! "$bin" pause 0 >/dev/null 2>&1 && ! "$bin" pause 1441 >/dev/null 2>&1; check $? "minutes out of range refused"

: >"$work/log"; start; answers; check $? "the recorder answers"
sleep 1.5; [ "$(shots)" -ge 2 ]; check $? "records"
"$bin" status | grep -q 'recorder: recording$'; check $? "status: recording"
sock=$(ls "$XDG_RUNTIME_DIR"/wayrecall/recorder-*.sock)
[ "$(stat -c %a "$XDG_RUNTIME_DIR/wayrecall")$(stat -c %a "$sock")" = 700600 ]; check $? "private socket"
"$bin" pause 5 >"$work/said"; grep -q 'recording paused until [0-9]' "$work/said"; check $? "pause 5 ($(cat "$work/said"))"
"$bin" status | grep -q 'recorder: paused until [0-9]'; check $? "status: paused until"
n=$(shots); sleep 2; [ "$(shots)" = "$n" ]; check $? "nothing captured while paused"
grep -q 'capture paused until' "$work/log"; check $? "the log says so"
"$bin" resume | grep -q '^recording$'; check $? "resume answers: recording"
n=$(shots); sleep .7; [ "$(shots)" -gt "$n" ]; check $? "records again at once"

"$bin" pause >/dev/null; kill $rec; wait $rec
[ ! -e "$sock" ]; check $? "socket gone when stopped"
start; answers; n=$(shots); sleep 2
"$bin" status | grep -q 'paused until `wayrecall resume`' && [ "$(shots)" = "$n" ]; check $? "the pause outlives a restart"
# A pause that ends by itself, shorter than the command allows.
printf '{"v":1,"until_ms":%s}' $(( $(date +%s%3N) + 1500 )) >"$XDG_RUNTIME_DIR"/wayrecall/recorder-*.pause.json
sleep 3.5; [ "$(shots)" -gt "$n" ]; check $? "a pause ends by itself"
"$bin" status | grep -q 'recorder: recording$' && [ ! -e "$(ls "$XDG_RUNTIME_DIR"/wayrecall/recorder-*.pause.json 2>/dev/null)" ]
check $? "and its file is gone"
kill $rec; wait $rec

unlock export --out "$work/x" >/dev/null 2>&1; check $? "export"
[ "$(grep -l '"manual"' "$work"/x/*.json | wc -l)" -ge 2 ]; check $? "the pauses are noted"

# Forgetting: all recorded so far is within the last minutes.
full() { unlock list --level full --from 2020-01-01 --to 2099-01-01 2>/dev/null | grep -c HEADLESS; }
: >"$work/log"; start; answers; sleep 2
"$bin" forget 10 >"$work/said" 2>&1; check $? "forget while recording ($(cat "$work/said"))"
grep -q 'forgot what was recorded from' "$work/said" && grep -q 'forgot what was recorded' "$work/log"; check $? "it says what"
n=$(shots); sleep 2; [ "$(shots)" -gt "$n" ]; check $? "records on"
kill $rec; wait $rec; after=$(( $(shots) - n ))
[ "$(full)" = "$after" ]; check $? "only what came after is left ($(full) of $after)"
"$bin" verify >"$work/said" 2>&1; check $? "verify: nothing missing"
rm -rf "$work/x"; unlock export --out "$work/x" >"$work/said" 2>&1; check $? "export decodes what is left"
[ "$(ls "$work"/x/*-full.png | wc -l)" = "$after" ]; check $? "every picture after it"
grep -l '"forgotten"' "$work"/x/*.json >/dev/null; check $? "forgetting is noted"
"$bin" forget 0 >/dev/null 2>&1; [ $? = 2 ]; check $? "forget 0 refused"
"$bin" forget 10 >"$work/said" 2>&1 && grep -q 'forgot' "$work/said"; check $? "forget with no recorder"
[ "$(full)" = 0 ] && "$bin" verify >/dev/null 2>&1; check $? "nothing left, nothing missing"
"$bin" status | grep -q 'expired'; check $? "status still reads"
echo "failures: $fails"; kill $(jobs -p) 2>/dev/null; exit $((fails>0))
