#!/usr/bin/env bash
# CPU and memory of `run` with and without text reading, on a terminal that
# scrolls. dev/run bash dev/bench/reading.sh; needs the release build.
set -u; work=$(mktemp -d); export HOME=$work/home XDG_RUNTIME_DIR=$work/rt XDG_DATA_HOME=$work/data LC_ALL=C.UTF-8
mkdir -p $HOME; mkdir -m 700 $XDG_RUNTIME_DIR; echo 'output * mode 1920x1080' >$work/c
WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 sway -c $work/c >/dev/null 2>&1 &
sleep 2; export WAYLAND_DISPLAY=$(ls $XDG_RUNTIME_DIR | grep -m1 -E '^wayland-[0-9]+$'); b=/src/target/release/wayrecall
python3 -I /src/dev/pty-init.py - $b init >/dev/null
go(){ $b run --interval 5 --count 13 $2 >/dev/null 2>$work/e & p=$!; sleep 58; echo "$1 $2: cpu $(awk '{print ($14+$15)/100" s"}' /proc/$p/stat) in 58 s, $(grep VmHWM /proc/$p/status | tr -s '\t ')"; wait $p; cat $work/e | grep -v "recording\|backend\|locked\|LockedHint\|zbus"; }
# a busy terminal: 3 new lines a second, whole screen full of text
foot -f 'DejaVu Sans Mono:size=10' python3 -c '
import time,random
w="errore servizio fattura connessione archivio cifrato riunione documento revisione progetto server backup".split()
for i in range(100): print(i,*[random.choice(w) for _ in range(16)])
while True:
    for _ in range(3): print(time.time(),*[random.choice(w) for _ in range(16)],flush=True)
    time.sleep(1)' >/dev/null 2>&1 & sleep 2
go scrolling ""; go scrolling --no-ocr
