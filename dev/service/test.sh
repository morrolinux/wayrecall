#!/usr/bin/env bash
# The systemd service, in a container running systemd. Run on the host:
#   podman build -t wayrecall-service -f dev/service/Containerfile dev/service
#   dev/service/test.sh
set -u
root=$(cd "$(dirname "$0")/../.." && pwd)
if [ "${1:-}" != inner ]; then
  c=$(podman run -d --rm --systemd=always --security-opt label=disable -v "$root":/src:ro wayrecall-service)
  trap 'podman rm -f "$c" >/dev/null' EXIT
  for _ in $(seq 60); do podman exec "$c" test -S /run/user/1000/bus 2>/dev/null && break; sleep .5; done
  podman exec -u tester -e XDG_RUNTIME_DIR=/run/user/1000 -e HOME=/home/tester -w /home/tester "$c" bash /src/dev/service/test.sh inner
  exit $?
fi
export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
fails=0; check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; fails=$((fails+1)); fi; }
mkdir -p ".local/my bin" .config/systemd/user; cp /src/target/release/wayrecall ".local/my bin/"; bin="$HOME/.local/my bin/wayrecall"
# graphical-session.target cannot be started by hand.
printf '[Unit]\nBindsTo=graphical-session.target\nAfter=graphical-session-pre.target\n' >.config/systemd/user/test-session.target
printf 'output * mode 800x600\n' >sway.conf
systemctl --user daemon-reload
systemd-run --user -q --unit=sway -E WLR_BACKENDS=headless -E WLR_RENDERER=pixman -E WLR_LIBINPUT_NO_DEVICES=1 sway -c "$HOME/sway.conf"
for _ in $(seq 100); do WAYLAND_DISPLAY=$(ls "$XDG_RUNTIME_DIR" | grep -m1 -E '^wayland-[0-9]+$') && break; sleep .1; done
export WAYLAND_DISPLAY; systemctl --user import-environment WAYLAND_DISPLAY
systemctl --user start test-session.target; sleep 1
state() { systemctl --user show wayrecall -p ActiveState,SubState,NRestarts,ExecMainStatus --value | tr '\n' ' '; }
pid() { systemctl --user show wayrecall -p MainPID --value; }
active() { [ "$(systemctl --user is-active wayrecall)" = active ]; }
arch=.local/share/wayrecall

! "$bin" service install >log 2>&1 && grep -q 'wayrecall init' log && [ ! -e .config/systemd/user/wayrecall.service ]; check $? "no archive: not installed"
out=$(python3 -I /src/dev/pty-init.py - "$bin" init); pass=${out%%|*}
"$bin" service install --interval 0.5 >log 2>&1; check $? "install"; cat log
systemd-analyze --user verify .config/systemd/user/wayrecall.service; check $? "the unit is valid"
sleep 3; active; check $? "running ($(state))"
[ "$(systemctl --user is-enabled wayrecall)" = enabled ]; check $? "starts at login"
"$bin" status | grep -q 'being recorded'; check $? "it records"
! "$bin" run >log 2>&1 && grep -q already log; check $? "a second recorder is refused"
p=$(pid); grep -q 'Max core file size  *0 ' /proc/$p/limits && grep -q 'NoNewPrivs:.1' /proc/$p/status && grep -q 'Seccomp:.2' /proc/$p/status; check $? "hardened"
[ "$(cat /sys/fs/cgroup"$(cut -d: -f3 </proc/$p/cgroup)"/memory.swap.max 2>/dev/null)" = 0 ]; check $? "no swap"
kill -KILL "$p"; sleep 13; active && [ "$(pid)" != "$p" ]; check $? "restarted after a crash ($(state))"
"$bin" service stop; sleep 1; [ "$(systemctl --user is-active wayrecall)" = inactive ] && [ -z "$(ls $arch/open)" ]; check $? "stop closes the packs ($(state))"
sleep 12; ! active; check $? "stays stopped"
"$bin" service start; sleep 2; active; check $? "start"
"$bin" service status | grep -q 'active (running)'; check $? "status"
printf '%s\n' "$pass" | "$bin" verify --deep >log 2>&1; check $? "verify after the crash"

# Text is read by the service too, without network.
LC_ALL=C.UTF-8 foot -f 'DejaVu Sans Mono:size=14' sh -c "printf 'Documento riservato 4711\\n'; sleep 20" >/dev/null 2>&1 & f=$!; sleep 8; kill $f; "$bin" service stop
printf '%s\n' "$pass" | "$bin" search riservato 4711 >log 2>&1; grep -q 'riservato' log; check $? "its text is found ($(grep -m1 riservato log | tr -s ' '))"
! journalctl --user -u wayrecall --no-pager | grep -q 'text will not be read'; check $? "no reading errors"

# Audio, within the same limits.
"$bin" service stop; dbus-monitor --session "interface='org.freedesktop.Notifications'" >mon 2>&1 & m=$!; sleep .5
systemd-run --user -q --unit=pw pipewire; sleep 1; systemd-run --user -q --unit=wp wireplumber; sleep 3
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=speakers media.class=Audio/Sink audio.position=[FL FR] object.linger=true }' >/dev/null; sleep 2
"$bin" service install --interval 0.5 --audio system --ocr off >log 2>&1; sleep 4; opusdec --quiet --rate 48000 /src/crates/speech/tests/parigini.ogg clip.wav; pw-cat -p clip.wav >/dev/null 2>&1; sleep 2; "$bin" service stop
printf '%s\n' "$pass" | "$bin" list --level audio 2>/dev/null | grep -q 'system audio'; check $? "audio is recorded by the service"
kill $m; grep -q 'Audio is being recorded' mon; check $? "it is announced"
"$bin" service install --interval 0.5 --audio none >log 2>&1; sleep 3; ! pw-link -l | grep -q wayrecall; check $? "installing again with --audio none turns it off"

# A final error is not retried, and is announced.
"$bin" service stop; mv $arch moved; dbus-monitor --session "interface='org.freedesktop.Notifications'" >mon 2>&1 & m=$!; sleep .5
"$bin" service start; sleep 14
systemctl --user show wayrecall -p ExecMainStatus,NRestarts | tr '\n' ' ' >log; grep -q 'ExecMainStatus=3' log && grep -q 'NRestarts=0' log; check $? "a final error is not retried ($(cat log))"
kill $m; grep -q 'Recording stopped' mon; check $? "it is announced"
mv moved $arch
# The session ends: the service goes with it.
systemctl --user reset-failed wayrecall; "$bin" service start; sleep 2; active; check $? "works again"
systemctl --user stop test-session.target graphical-session.target; sleep 2; ! active && [ -z "$(ls $arch/open)" ]; check $? "ends with the session"
systemctl --user start test-session.target; sleep 3; active; check $? "starts with the session"
# The compositor crashes.
systemctl --user stop sway; sleep 4; ! systemctl --user show wayrecall -p SubState --value | grep -q '^running'; check $? "without a compositor it does not run ($(state))"
"$bin" service remove >log 2>&1; check $? "remove"
[ ! -e .config/systemd/user/wayrecall.service ] && [ ! -e .local/share/applications/io.github.morrolinux.wayrecall.desktop ] && [ -d $arch/packs ]; check $? "nothing left but the archive"
[ $fails = 0 ] || journalctl --user -u wayrecall --no-pager | tail -30
echo "failures: $fails"; exit $((fails>0))
