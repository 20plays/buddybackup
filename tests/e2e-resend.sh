#!/usr/bin/env bash
# A backup made while the server is off is sent later, not mistaken for "nothing changed".
set -euo pipefail
export BB_NO_SERVICE=1
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-resend.XXXXXX)"
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; for p in $PIDS; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_NO_OPEN=1 BB_FORCE_DESKTOP=1 BB_LOCAL=1 BB_SETTLE_SECS=2 HOME="$T/home"
mkdir -p "$HOME/notes" "$T/shome"

echo "== a server and a desktop, connected"
SH="$T/server"
HOME="$T/shome" BB_PAIR_ADDR=127.0.0.1:47970 "$BB" --home "$SH" server --name srv > "$T/server.out" 2>&1 || { cat "$T/server.out"; fail "server"; }
CODE="$(grep -o 'bbpair1-[A-Za-z0-9_-]*' "$T/server.out")"
(HOME="$T/shome" BB_BIND=127.0.0.1:47970 "$BB" --home "$SH" run > "$T/s.log" 2>&1 & echo $! > "$T/s.pid"); PIDS="$PIDS $(cat "$T/s.pid")"
for i in $(seq 1 40); do grep -q "listening on" "$T/s.log" 2>/dev/null && break; sleep 0.25; done
H="$T/bb"
"$BB" --home "$H" setup > "$T/setup.out" 2>&1 || { cat "$T/setup.out"; fail "setup"; }
("$BB" --home "$H" run > "$T/run.log" 2>&1 & echo $! > "$T/run.pid"); PIDS="$PIDS $(cat "$T/run.pid")"
(python3 "$(cd "$(dirname "$0")" && pwd)/api.py" "$BB" --home "$H" --port 47971 > "$T/ui.log" 2>&1 & echo $! > "$T/ui.pid"); PIDS="$PIDS $(cat "$T/ui.pid")"
for i in $(seq 1 40); do grep -q "http://127" "$T/ui.log" 2>/dev/null && break; sleep 0.25; done
TOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/ui.log" | head -1)"; U=http://127.0.0.1:47971
get() { curl -s -H "x-bb-token: $TOK" "$U$1"; }
post() { curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d "$1" $U/api/do; }
op() { post "{\"machine\":\"this computer\",$1}"; }
post "{\"op\":\"pair\",\"ticket\":\"$CODE\"}" | grep -q '"text":"srv"' || fail "pair"

echo "note" > "$HOME/notes/n1.txt"
op "\"op\":\"add-item\",\"name\":\"notes\",\"plugin\":\"files\",\"paths\":[\"$HOME/notes\"],\"every\":\"6h\"" | grep -q Added || fail "add notes"
sleep 3
op '"op":"backup","item":"notes"' | grep -q "Backed up\|Nothing changed" || fail "first backup"

echo "== a backup that never reached the server is made again"
kill "$(cat "$T/s.pid")"; while kill -0 "$(cat "$T/s.pid")" 2>/dev/null; do sleep 0.2; done
echo "written while the server was off" > "$HOME/notes/late.txt"; sleep 3
op '"op":"backup","item":"notes"' | grep -q "Backed up" && fail "backed up with no server"
(HOME="$T/shome" BB_BIND=127.0.0.1:47970 "$BB" --home "$SH" run > "$T/s.log" 2>&1 & echo $! > "$T/s.pid"); PIDS="$PIDS $(cat "$T/s.pid")"
for i in $(seq 1 40); do grep -q "listening on" "$T/s.log" 2>/dev/null && break; sleep 0.25; done
R="$(op '"op":"backup","item":"notes"')"; echo "$R" | grep -q "Backed up" && pass "sent once the server is back" || { echo "$R"; fail "never sent"; }

echo ALL PASSED
