#!/usr/bin/env bash
# CPU and memory of recording and transcribing one track: first nobody speaks,
# then somebody never stops, then nobody again. dev/run bash dev/bench/listening.sh; needs the
# release build and the model in .cargo-home/models.
set -u; work=$(mktemp -d); export HOME=$work/home XDG_RUNTIME_DIR=$work/rt XDG_DATA_HOME=$work/data
mkdir -p $HOME; mkdir -m 700 $XDG_RUNTIME_DIR; echo 'output * mode 800x600' >$work/c; b=/src/target/release/wayrecall
export DBUS_SESSION_BUS_ADDRESS=unix:path=$work/bus; dbus-daemon --session --address=$DBUS_SESSION_BUS_ADDRESS --nofork >/dev/null 2>&1 &
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c $work/c >/dev/null 2>&1 &
sleep 2; export WAYLAND_DISPLAY=$(ls $XDG_RUNTIME_DIR | grep -m1 -E '^wayland-[0-9]+$'); pipewire >/dev/null 2>&1 & sleep 1; wireplumber >/dev/null 2>&1 & sleep 3
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=s media.class=Audio/Sink audio.position=[FL FR] object.linger=true }' >/dev/null; sleep 2
python3 -I /src/dev/pty-init.py - $b init >/dev/null; $b speech download --from /src/.cargo-home/models >/dev/null
opusdec --quiet --rate 48000 /src/crates/speech/tests/parigini.ogg $work/clip.wav
cpu() { awk '{print ($14+$15)/100}' /proc/$p/stat; }; mem() { grep -E 'VmHWM|VmRSS' /proc/$p/status | tr -s '\t \n' ' '; }
show() { echo "$1: cpu $(awk "BEGIN {print $(cpu)-$2}") s in 90 s, $(mem)"; }
$b run --interval 5 --no-ocr ${1:---audio system} >/dev/null 2>$work/e & p=$!; sleep 10
a=$(cpu); sleep 90; show silence $a
(while :; do pw-cat -p $work/clip.wav; done) >/dev/null 2>&1 & l=$!
sleep 45; a=$(cpu); sleep 90; show speech $a; kill $l; sleep 400; echo "5 minutes after: $(mem)"; kill $p; wait $p; grep -v 'recording\|backend\|locked' $work/e; kill $(jobs -p) 2>/dev/null
