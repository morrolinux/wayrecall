#!/usr/bin/env bash
# Audio and transcription end to end, with virtual devices. Needs the release
# build, and the model in .cargo-home/models for the transcription:
#   dev/run dev/test-audio.sh
set -u
here=$(cd "$(dirname "$0")" && pwd); bin=$here/../target/release/wayrecall; model=$here/../.cargo-home/models
work=$(mktemp -d); export HOME=$work/home XDG_RUNTIME_DIR=$work/rt XDG_DATA_HOME=$work/data
mkdir -p "$HOME"; mkdir -m 700 "$XDG_RUNTIME_DIR"; fails=0
check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; fails=$((fails+1)); fi; }
export DBUS_SESSION_BUS_ADDRESS=unix:path=$work/bus
dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --nofork >/dev/null 2>&1 &
printf 'output * mode 800x600\n' >"$work/sway.conf"
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c "$work/sway.conf" >"$work/sway.log" 2>&1 &
for _ in $(seq 100); do WAYLAND_DISPLAY=$(ls "$XDG_RUNTIME_DIR" | grep -m1 -E '^wayland-[0-9]+$') && break; sleep .1; done
export WAYLAND_DISPLAY
start_pw() { pipewire >"$work/pw.log" 2>&1 & pw=$!; sleep 1; wireplumber >"$work/wp.log" 2>&1 & wp=$!; sleep 3; devices; }
node() { pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$1 media.class=$2 audio.position=[FL FR] object.linger=true monitor.channel-volumes=false }" >/dev/null; }
devices() { node speakers Audio/Sink; sleep 1; node mic Audio/Source/Virtual; sleep 2; }
play() { pw-cat -p --target "${2:-speakers}" "$1" >/dev/null 2>&1; }
# Nobody plays into a source by itself: link by hand.
speak() { pw-cat -p -P '{ node.name=voice node.autoconnect=false }' "$1" >/dev/null 2>&1 & v=$!; for _ in $(seq 20); do sleep .1; pw-link -o | grep -q '^voice:' && break; done
  for port in $(pw-link -o | grep '^voice:'); do for to in $(pw-link -i | grep '^mic:'); do pw-link "$port" "$to"; done; done; wait $v; }
opusdec --quiet --rate 48000 "$here/../crates/speech/tests/parigini.ogg" "$work/clip.wav"
arch=$XDG_DATA_HOME/wayrecall
out=$(python3 -I "$here/pty-init.py" - "$bin" init); pass=${out%%|*}
unlock() { printf '%s\n' "$pass" | "$bin" "$@"; }
rec() { "$bin" run --interval 1 --no-ocr "$@" >"$work/log" 2>&1 & p=$!; sleep 4; }
end() { kill -TERM $p; wait $p; rc=$?; }
listed() { unlock list --level audio --from 2020-01-01 --to 2099-01-01 2>/dev/null; }
secs() { for f in "$1"/*"$2"*-audio.ogg; do [ -e "$f" ] && opusinfo "$f" | sed -n 's/.*Playback length: 0m:\([0-9.]*\)s.*/\1/p'; done | awk '{s+=$1} END {print s+0}'; }
inrange() { awk -v x="$1" -v a="$2" -v b="$3" 'BEGIN {exit !(x>=a && x<=b)}'; }

"$bin" shot --audio mic >"$work/log" 2>&1; [ $? != 0 ]; check $? "no audio in a single shot"
"$bin" run --audio mic --dry-run >"$work/log" 2>&1; [ $? != 0 ]; check $? "no audio without an archive"

# Without PipeWire, then with it.
rec --audio system; kill -0 $p; check $? "recording goes on without PipeWire"
grep -q 'audio is not recorded' "$work/log"; check $? "and says so"
grep -q 'speech download' "$work/log"; check $? "says how to install the model"
start_pw; sleep 6; play "$work/clip.wav"; sleep 3; end
[ $rc = 0 ] && listed | grep -q 'system audio'; check $? "audio starts when PipeWire does"

# Not asked for: nothing.
n=$(listed | wc -l); rec; pw-dump | grep -q '"wayrecall"'; [ $? = 1 ]; check $? "no stream without --audio"
play "$work/clip.wav"; end; [ "$(listed | wc -l)" = "$n" ]; check $? "no audio without --audio"

# Both tracks. The speakers are silent at first.
from=$(date +%FT%T); sleep 1
"$bin" speech download --from "$model" >"$work/log2" 2>&1; have=$?
[ $have = 0 ] && "$bin" speech status >/dev/null; check $? "model installed"
rec --audio mic,system; [ "$(pw-dump | grep -c '"node.name": "wayrecall"')" = 2 ]; check $? "two streams"
play "$work/clip.wav" speakers; sleep 2; speak "$work/clip.wav"; sleep 3
[ $have = 0 ] && { for _ in $(seq 20); do sleep 1; "$bin" status | grep -q 'text:.*being recorded' && break; done; }
end; check $rc "stopped cleanly"
unlock export --from "$from" --out "$work/x" >/dev/null 2>&1; check $? "export"
s=$(secs "$work/x" system); inrange "$s" 6 40; check $? "the sound of the speakers ($s s)"
m=$(secs "$work/x" microphone); inrange "$m" 6 40; check $? "the sound of the microphone ($m s)"
! grep -rqa 'OpusHead' "$arch"; check $? "no plain sound in the archive"
grep -qa OpusHead "$work"/x/*system*.ogg; check $? "control: the search finds plain sound"
if [ $have = 0 ]; then
  ! grep -rqai 'egocentrici' "$arch"; check $? "no plain transcript in the archive"
  unlock search egocentrici presuntuosi --from "$from" >"$work/s" 2>/dev/null
  grep -q 'system audio' "$work/s"; check $? "what the PC played is found ($(grep -m1 -i egoc "$work/s" | tr -s ' '))"
  grep -q 'microphone' "$work/s"; check $? "what was said is found"
  unlock search egocentrici --from "$from" --export "$work/h" >/dev/null 2>&1; [ -n "$(ls "$work"/h/*system*.ogg)" ] && [ -n "$(ls "$work"/h/*microphone*.ogg)" ]; check $? "with its sound"
fi
unlock verify --deep >/dev/null 2>&1; check $? "verify"

# Other tracks do not leak, and silence takes no room.
n=$(listed | wc -l); rec --audio mic,system; speak "$work/clip.wav"; sleep 1; end
listed | tail -n +$((n+1)) >"$work/new"; grep -q microphone "$work/new" && ! grep -q 'system audio' "$work/new"; check $? "only the microphone heard something ($(tr -s ' ' <"$work/new" | cut -d' ' -f3- | tr '\n' ';'))"

# Off and on again while running.
rec --audio mic,system; "$bin" audio off >/dev/null; sleep 3
[ "$(pw-link -l | grep -c wayrecall)" = 0 ]; check $? "off: no link to any device"
n=$(listed | wc -l); play "$work/clip.wav"; sleep 1; "$bin" audio on >/dev/null; sleep 3
[ "$(pw-link -l | grep -c wayrecall)" -gt 0 ]; check $? "on: linked again"
end; from=$(date +%FT%T)
unlock list --level audio --from 2020-01-01 --to 2099-01-01 2>/dev/null | tail -n +$((n+1)) | grep -q 'system audio'; [ $? = 1 ]; check $? "nothing played while off is stored"

# Locked, with a mocked logind.
export DBUS_SYSTEM_BUS_ADDRESS=$(dbus-daemon --session --fork --print-address)
python3 -m dbusmock --system --template logind >/dev/null 2>&1 & sleep 2
m() { gdbus call --system -d org.freedesktop.login1 -o "$1" -m "$2" "${@:3}" >/dev/null; }
sess=/org/freedesktop/login1/session/test
m /org/freedesktop/login1 org.freedesktop.DBus.Mock.AddObject "$sess" org.freedesktop.login1.Session "{'LockedHint': <true>}" "@a(ssss) []"
m /org/freedesktop/login1 org.freedesktop.DBus.Mock.AddObject /org/freedesktop/login1/user/self org.freedesktop.login1.User "{'Display': <('test', objectpath '$sess')>}" "@a(ssss) []"
locked() { m "$sess" org.freedesktop.DBus.Properties.Set org.freedesktop.login1.Session LockedHint "<$1>"; }
links() { pw-link -l | grep -c wayrecall; }
rec --audio mic,system --no-transcription; a=$(links); locked false; sleep 3; b=$(links); locked true; sleep 3; c=$(links)
n=$(listed | wc -l); play "$work/clip.wav"; end
[ "$a" = 0 ] && [ "$b" -gt 0 ] && [ "$c" = 0 ] && [ $rc = 0 ]; check $? "only linked while unlocked ($a, $b, $c)"
listed | tail -n +$((n+1)) | grep -q 'system audio'; [ $? = 1 ]; check $? "nothing played while locked is stored"
locked false

# PipeWire is restarted; a crash loses little.
rec --audio system --no-transcription; kill $wp $pw; wait $wp $pw 2>/dev/null; sleep 2; start_pw; sleep 6
n=$(listed | wc -l); play "$work/clip.wav"; sleep 4; kill -KILL $p; wait $p 2>/dev/null
rec; end; [ "$(listed | wc -l)" -gt "$n" ]; check $? "audio resumes after a restart of PipeWire, and survives a crash"
unlock verify --deep >/dev/null 2>&1; check $? "verify after the crash"
[ $fails = 0 ] || tail -20 "$work/log"
echo "failures: $fails"; kill $(jobs -p) 2>/dev/null; exit $((fails>0))
