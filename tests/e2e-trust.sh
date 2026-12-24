#!/usr/bin/env bash
# Can the owner believe what the app says? Joining a friend shows up on both sides at once;
# friends prove their copies; damaged copies (theirs or ours) are found and replaced; backups are
# test-restored by themselves; and when the server is off the app says so instead of old good news.
# Also: every KeePass database protected in one go.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-tru.XXXXXX)"
declare -A PID
trap 'for p in "${PID[@]}"; do kill $p 2>/dev/null || true; done; for p in "${PID[@]}"; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
unset DISPLAY WAYLAND_DISPLAY
export BB_NO_OPEN=1 BB_LOCAL=1 BB_NO_SERVICE=1 BB_SETTLE_SECS=2 BB_SCHED_TICK=1 BB_WATCH_QUIET=1 BB_WATCH_GAP=0 BB_VERIFY_FIRST=3 BB_ROSTER_SECS=2
SRV=127.0.0.1:47861; FRI=127.0.0.1:47862
wait_for() { for i in $(seq 1 60); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.25; done; return 1; }
stop() { kill ${PID[$1]}; for i in $(seq 1 40); do kill -0 ${PID[$1]} 2>/dev/null || return 0; sleep 0.25; done; }
srv() { mkdir -p "$T/shome"; HOME="$T/shome" BB_PAIR_ADDR=$SRV BB_BIND=$SRV "$BB" --home "$T/srv" run > "$T/srv.log" 2>&1 & PID[srv]=$!; wait_for "$T/srv.log" "listening on" || fail "server start"; }
post() { curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d "$1" "http://127.0.0.1:47864/api/do"; }
get() { curl -s -H "x-bb-token: $TOK" "http://127.0.0.1:47864/api/overview"; }
text() { python3 -c 'import json,sys; d=json.load(sys.stdin); print(d.get("text") if "text" in d else "ERROR "+d["error"])'; }
show() { python3 -c 'import json,sys; d=json.load(sys.stdin); print(json.dumps({"safety":d["safety"],"activity":(d["fleet"] or {}).get("activity")},indent=1)[:5000])'; }
until_ok() { local end=$((SECONDS+${2:-30})); while [ $SECONDS -lt $end ]; do get | python3 -c "import json,sys
d=json.load(sys.stdin); m={x['name']:x for x in d['machines']}; s=d['safety']; it={i['name']: i for i in s['items']}; log=[e['text'] for e in (d['fleet'] or {}).get('activity',[])]
sys.exit(0 if ($1) else 1)" 2>/dev/null && return 0; sleep 0.5; done; get | show; return 1; }

mkdir -p "$T/shome"; HOME="$T/shome" BB_PAIR_ADDR=$SRV "$BB" --home "$T/srv" server --name srv > "$T/server.out" 2>&1 || { cat "$T/server.out"; fail "server"; }
srv
mkdir -p "$T/pc-home"
HOME="$T/pc-home" BB_BIND=127.0.0.1:47863 "$BB" --home "$T/pc" run > "$T/pc.log" 2>&1 & PID[pc]=$!
HOME="$T/pc-home" python3 "$(cd "$(dirname "$0")" && pwd)/api.py" "$BB" --home "$T/pc" --port 47864 > "$T/pc.ui" 2>&1 & PID[ui]=$!
wait_for "$T/pc.ui" "http://127" || fail "ui"; TOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/pc.ui" | head -1)"
post "{\"op\":\"pair\",\"ticket\":\"$(grep -o 'bbpair1-[A-Za-z0-9_-]*' "$T/server.out")\"}" | text | grep -qx srv || fail "pair"
until_ok 's["title"] == "Nothing is protected yet"' && pass "with nothing protected, it doesn't say everything is fine" || fail "empty verdict"

echo "== every KeePass database at once"
H="$T/pc-home"; kdbx() { mkdir -p "$(dirname "$1")"; printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5%s' "$2" > "$1"; }
kdbx "$H/Passwords/main.kdbx" one; kdbx "$H/Passwords/work/work.kdbx" two; kdbx "$H/Sync/keys/k.kdbx" three; kdbx "$H/top.kdbx" four; kdbx "$H/Sync/.stversions/keys/k~1.kdbx" old
R="$(post '{"op":"protect-keepass"}' | text)"
python3 -c 'import json,sys; d=json.loads(sys.argv[1]); assert len(d["added"])==4 and not d["failed"] and not d["partial"], d' "$R" && pass "all four folders found and protected in one go" || fail "protect all: $R"
until_ok 'len(it) == 4 and all(i["on_server"] for i in it.values())' && pass "each is its own backup" || fail "first backups"
post '{"op":"contents","machine":"this computer","item":"keepass-passwords"}' | text > "$T/c"; grep -q main.kdbx "$T/c" && ! grep -q work.kdbx "$T/c" && pass "a folder inside a folder isn't backed up twice" || { cat "$T/c"; fail "overlap"; }
R="$(post '{"op":"protect-keepass"}' | text)"; python3 -c 'import json,sys; d=json.loads(sys.argv[1]); assert not d["added"] and d["already"]==4, d' "$R" && pass "doing it again adds nothing" || fail "again: $R"

echo "== only on the own server is not called safe"
until_ok 's["level"] == "partial" and "only on your own server" in s["title"]' && pass "it says a copy on your own server only isn't enough" || fail "own server verdict"
until_ok 'all(i["last_test"] is not None for i in it.values())' 40 && pass "every backup was test-restored by itself" || fail "auto verify"

echo "== a friend joins"
"$BB" --home "$T/fri" node init --store "$T/fstore" --name fri >/dev/null
BB_BIND=$FRI "$BB" --home "$T/fri" run > "$T/fri.log" 2>&1 & PID[fri]=$!; wait_for "$T/fri.log" "listening on" || fail "friend start"
mkdir -p "$T/fctl"; "$BB" --home "$T/fctl" ctl enroll "$("$BB" --home "$T/fri" node ticket 2>/dev/null)" --name fri --addr $FRI >/dev/null
INV="$(post '{"op":"invite","machine":"srv"}' | text)"
state() { post "{\"op\":\"invite-state\",\"machine\":\"srv\",\"arg\":\"$INV\"}" | text; }
state | grep -q waiting && pass "an open invite says it's waiting" || fail "waiting: $(state)"
S=$(date +%s%N)
HOME="$T/fctl" python3 "$(cd "$(dirname "$0")" && pwd)/api.py" "$BB" --home "$T/fctl" --port 47865 > "$T/f.ui" 2>&1 & PID[fui]=$!; wait_for "$T/f.ui" "http://127" || fail "friend ui"
FTOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/f.ui" | head -1)"
curl -s -H "x-bb-token: $FTOK" -H 'content-type: application/json' -d "{\"op\":\"join\",\"machine\":\"fri\",\"ticket\":\"$INV\",\"name\":\"fri\",\"addr\":\"$SRV\"}" "http://127.0.0.1:47865/api/do" | grep -q "Joined" || fail "join"
state | grep -q '"joined"' && state | grep -q '"fri"' && pass "the moment they join, the invite says who" || fail "joined: $(state)"
post '{"op":"node-status","machine":"srv"}' | text | python3 -c 'import json,sys; assert [p["name"] for p in json.load(sys.stdin)["peers"]]==["fri"]' && pass "and they're in the list at once" || fail "not listed"
# On loopback nothing can look addresses up: give the server the friend's, as discovery would.
"$BB" --home "$T/srv" node member-addr fri $FRI >/dev/null
until_ok 'all(len(i["friends"]) == 1 for i in it.values())' && pass "their first copies arrive without waiting for the next round ($(( ($(date +%s%N)-S)/1000000000 ))s)" || fail "copies"
until_ok 's["level"] == "ok" and s["title"] == "Everything is safe" and "fri" in s["detail"] and "test restore" in s["detail"]' && pass "now it says everything is safe, and why" || fail "safe verdict"
curl -s -H "x-bb-token: $FTOK" -H 'content-type: application/json' -d '{"op":"node-status","machine":"fri"}' "http://127.0.0.1:47865/api/do" | text | python3 -c 'import json,sys; p=json.load(sys.stdin)["peers"][0]; assert p["reachable"] and p["keeping"]>=4, p' && pass "the friend's side shows the connection and what they keep too" || fail "friend side"

echo "== copies are proved, not assumed"
R="$(post '{"op":"check-now","machine":"srv"}' | text)"
echo "$R" | grep -q "4 copies proven" && echo "$R" | grep -q "^• .*: " && pass "the friend proves all 4 copies on request, each named" || { echo "$R"; fail "prove"; }
F="$(ls "$T"/fstore/replicas/*/*/current-*.bb | head -1)"; GOOD="$(sha256sum < "$F")"; printf X | dd of="$F" bs=1 seek=300 conv=notrunc status=none
[ "$(sha256sum < "$F")" != "$GOOD" ] || fail "test setup: not damaged"
post '{"op":"check-now","machine":"srv"}' >/dev/null
[ "$(cat "$T"/fstore/replicas/*/*/current-*.bb | wc -c)" -gt 0 ] && until_ok 'any("was damaged; sent it again" in l for l in log)' 10 && pass "a damaged copy at the friend is found and sent again" || fail "friend damage"
for f in "$T"/fstore/replicas/*/*/current-*.bb; do n="$(basename "$(dirname "$f")")"; cmp -s "$f" "$T"/srv/node/own/$n/current-*.bb 2>/dev/null || cmp -s "$f" $(find "$T/srv" -path "*own/$n/current-*.bb") || fail "friend copy $n still differs"; done; pass "...and is identical again"
O="$(find "$T/srv" -path '*own/*/current-*.bb' | grep -F "$(basename "$(dirname "$F")")")"; printf Y | dd of="$O" bs=1 seek=300 conv=notrunc status=none
post '{"op":"check-now","machine":"srv"}' >/dev/null
[ "$(sha256sum < "$(find "$T/srv" -path '*own/*/current-*.bb' | grep -F "$(basename "$(dirname "$F")")")")" = "$GOOD" ] && until_ok 'any("replaced it with a friend" in l for l in log)' 10 && pass "a damaged copy on the own server is replaced from the friend's good one" || fail "own damage"

echo "== honest when things are off"
stop srv
until_ok 's["level"] == "warn" and "reach your server" in s["title"] and len(it) == 4' && pass "server off: it says it can't check, and still lists what's protected" || fail "server off"
srv
until_ok 's["level"] == "ok"' && pass "server back: safe again" || fail "server back"
echo ALL PASSED
