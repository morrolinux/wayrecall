#!/usr/bin/env bash
# The MCP server sharing a search, on made-up days: only the periods shared,
# and it stops by itself. Needs the release build and the examples
# (cargo build --release --workspace --examples).
#   dev/run dev/test-mcp.sh
set -u
here=$(cd "$(dirname "$0")" && pwd); bin=$here/../target/release
work=$(mktemp -d); export HOME=$work/home XDG_RUNTIME_DIR=$work/rt TZ=Europe/Rome
mkdir -p "$HOME"; mkdir -m 700 "$XDG_RUNTIME_DIR"; fails=0
body() { sed 1,2d "$1"; }
check() { if [ "$1" = 0 ]; then echo "ok   $2"; else echo "FAIL $2"; fails=$((fails+1)); fi; }
arch=$work/arch; pass=$("$bin/examples/demo" "$arch"); [ -n "$pass" ]; check $? "made-up archive"
w() { "$bin/wayrecall" --archive "$arch" "$@"; }

# The recipes shown yesterday, as the search finds them; the accounts are
# shown at another time of the day.
yesterday=$(date -d yesterday +%F)
found() { printf '%s\n' "$pass" | w search "$1" --from "$yesterday" --to "$yesterday" --limit 1 2>/dev/null | head -1; }
line=$(found farina); echo "$line"
start=$(date -d "$yesterday $(echo "$line" | awk '{print $2}')" +%s%3N)
end=$(( $(date -d "$yesterday $(echo "$line" | awk '{print $4}')" +%s%3N) + 1000 ))
[ -n "$(found entrate)" ]; check $? "other words yesterday"
min=60000
share() { printf '{"spans":[[%s,%s]],"what":"%s"}' "$1" "$2" "$3"; }

printf '%s\n%s\n' "$pass" "$(share $start $end test)" | w mcp serve --share >"$work/no" 2>&1
grep -q 'needs --stop-after' "$work/no"; check $? "a share needs an end"
printf '%s\n{"spans":[],"what":"x"}\n' "$pass" | w mcp serve --share --stop-after 1 >"$work/empty" 2>&1
cat "$work/empty"; grep -q "nothing to share" "$work/empty"; check $? "an empty share is refused"

printf '%s\n%s\n' "$pass" "$(share $start $end 'the recipes')" \
  | w mcp serve --share --stop-after 1 2>"$work/log" & server=$!
for _ in $(seq 100); do w mcp status 2>/dev/null | grep -q answering && break; sleep .3; done
w mcp status >"$work/status"; cat "$work/status"
grep -q 'sharing the recipes' "$work/status" && grep -q '^until ' "$work/status"; check $? "status says what and until when"
share_file=$(ls "$XDG_RUNTIME_DIR"/wayrecall/*.share.json)
[ "$(stat -c %a "$share_file")" = 600 ]; check $? "share file only for the user"

call() { # tool, arguments
  printf '%s\n%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}' \
    "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"$1\",\"arguments\":$2}}" \
    | timeout 20 "$bin/wayrecall" --archive "$arch" mcp | jq -r 'select(.id==2) | .result | (if .isError then "ERROR " else "" end) + .content[0].text'
}
call time_exposed '{}' >"$work/t"; cat "$work/t"
grep -q 'what a search of the user found' "$work/t" && grep -q 'Answered until' "$work/t"; check $? "time_exposed tells the share"
call search '{"query":"farina"}' >"$work/s1"; cat "$work/s1" | head -12
body "$work/s1" | grep -qE "^[1-9][0-9]* moments"; check $? "words in the period are found"
call search '{"query":"entrate"}' >"$work/s2"; head -1 "$work/s2"
body "$work/s2" | grep -q "^0 moments"; check $? "words after it are not"
call search '{"query":"fattura"}' >"$work/s3"; head -1 "$work/s3"
body "$work/s3" | grep -q "^0 moments"; check $? "nor those of another day"
two_days=$(date -d "2 days ago" +%F)
call search "{\"query\":\"fattura\",\"from\":\"$two_days\",\"to\":\"$two_days\"}" >"$work/s4"; head -1 "$work/s4"
grep -q '^ERROR outside the time shown' "$work/s4"; check $? "a day outside is refused"
call screen_text '{}' >"$work/st"; head -8 "$work/st"
grep -q 'farina' "$work/st" && ! grep -q 'entrate' "$work/st"; check $? "screen text from within the period"
later=$(date -d "@$(( (end + 120 * min) / 1000 ))" '+%F %T')
call screen_text "{\"at\":\"$later\"}" >"$work/st2"; head -2 "$work/st2"
grep -q 'farina' "$work/st2" && ! grep -q 'entrate' "$work/st2"; check $? "a moment after it gives the period's end"

call what_was_said '{}' >"$work/w0"; grep -q "^ERROR The user did not share what was said" "$work/w0"; check $? "the screens only by default: nothing said"

echo "waiting for the end of the share…"
for _ in $(seq 90); do kill -0 $server 2>/dev/null || break; sleep 1; done
! kill -0 $server 2>/dev/null; check $? "stopped by itself within its minute"
grep -q 'its time is over' "$work/log"; check $? "and says why"
[ ! -e "$share_file" ] && ! ls "$XDG_RUNTIME_DIR"/wayrecall/*.sock >/dev/null 2>&1; check $? "nothing left behind"
call time_exposed '{}' >"$work/t2"; grep -q 'not running' "$work/t2"; check $? "clients told it is off"

# Stopped by hand, as the app does.
printf '%s\n%s\n' "$pass" "$(share $start $end again)" \
  | w mcp serve --share --stop-after 30 2>>"$work/log" & server=$!
for _ in $(seq 100); do w mcp status 2>/dev/null | grep -q answering && break; sleep .3; done
w mcp stop >/dev/null; sleep 1
! kill -0 $server 2>/dev/null && ! ls "$XDG_RUNTIME_DIR"/wayrecall/*.share.json >/dev/null 2>&1; check $? "stopped by hand, share file gone"

# The microphone only, all of yesterday.
day0=$(date -d "$yesterday" +%s%3N); day1=$(date -d "$yesterday +1 day" +%s%3N)
printf '%s\n{"spans":[[%s,%s]],"what":"heard","sources":{"screens":false,"microphone":true,"system_audio":false}}\n' "$pass" "$day0" "$day1" \
  | w mcp serve --share --stop-after 30 2>>"$work/log" & server=$!
for _ in $(seq 100); do w mcp status 2>/dev/null | grep -q answering && break; sleep .3; done
w mcp status | grep -q '^sources: microphone$'; check $? "status names the sources"
call what_was_said "{\"from\":\"$yesterday\",\"to\":\"$yesterday\"}" >"$work/w1"; body "$work/w1" | head -4
grep -q ' microphone: ' "$work/w1" && ! grep -q 'system audio: ' "$work/w1"; check $? "what the microphone heard, not the system"
call search '{"query":"farina"}' >"$work/s5"; body "$work/s5" | grep -q "^0 moments"; check $? "no screen text found"
call search '{"query":"parigini"}' >"$work/s6"; body "$work/s6" | grep -qE "^[1-9][0-9]* moments" && ! grep -q 'system audio' "$work/s6"; check $? "words said into the microphone found"
call screen_text '{}' >"$work/st3"; grep -q "^ERROR The user did not share the text of the screens" "$work/st3"; check $? "screen text refused"
call time_exposed '{}' | grep -q 'Sources shared: microphone\.'; check $? "time_exposed names the sources"
w mcp stop >/dev/null
printf '%s\n{"spans":[[%s,%s]],"what":"x","sources":{"screens":false,"microphone":false,"system_audio":false}}\n' "$pass" "$day0" "$day1" \
  | w mcp serve --share --stop-after 1 >"$work/none" 2>&1
grep -q 'no source to share' "$work/none"; check $? "a share of no source is refused"

echo "$fails failures"; rm -rf "$work"; exit $((fails > 0))
