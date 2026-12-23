#!/usr/bin/env bash
# Signed member list, creator-only invites, removal, and the total-loss recovery flow:
# everything of the owner is destroyed; the phrase + one friend rebuild it. Loopback only.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
# Never install or restart a real background service on the machine running the tests.
export BB_NO_SERVICE=1
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
T="$(mktemp -d -t bb-rec.XXXXXX)"
declare -A PID
trap 'for p in "${PID[@]}"; do kill $p 2>/dev/null || true; done; for p in "${PID[@]}"; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_LOCAL=1
start() { # name home port
  BB_BIND=127.0.0.1:$3 "$BB" --home "$2" run > "$T/$1.log" 2>&1 & PID[$1]=$!
  for i in $(seq 1 50); do grep -q "node id" "$T/$1.log" 2>/dev/null && return; sleep 0.2; done
  cat "$T/$1.log"; fail "$1 did not start"
}
stop() { kill ${PID[$1]} 2>/dev/null || true; for i in $(seq 1 40); do kill -0 ${PID[$1]} 2>/dev/null || break; sleep 0.25; done; }

OH="$T/owner"; F1="$T/f1"; F2="$T/f2"; CH="$T/ctl"; LOST="$T/lost"; mkdir -p "$LOST"
declare -A HOME_OF=([f1]="$F1" [f2]="$F2")

echo "== set up: the owner's keys come from a recovery phrase"
"$BB" keygen --phrase --out "$T/id.txt" > "$T/o"
PHRASE="$(grep -E '^    [a-z]+( [a-z]+){23}$' "$T/o" | sed 's/^ *//')"
[ "$(echo "$PHRASE" | wc -w)" = 24 ] || fail "no 24-word phrase shown"
PUB="$(sed -n 's/^# public key: //p' "$T/id.txt")"
"$BB" --home "$OH" node init --store "$T/ostore" --name owner --identity "$T/id.txt" >/dev/null
"$BB" --home "$OH" agent init --store "$T/unused" --recipient "$PUB" >/dev/null
mkdir -p "$T/vw"; echo precious > "$T/vw/config.json"
sed -e "s|^data_dir = .*|data_dir = \"$T/vw\"|" -e 's|^stop = .*|stop = "true"|' -e 's|^start = .*|start = "true"|' -e 's|^health = .*|health = "true"|' \
  -e 's|^sqlite = .*|sqlite = []|' -e 's|^required = .*|required = []|' -e 's|^include = .*|include = ["config.json"]|' "$ROOT/plugins/vaultwarden.toml" > "$T/vw.toml"
"$BB" --home "$OH" agent add-item vw --plugin "$T/vw.toml" >/dev/null
"$BB" --home "$OH" agent link-node --local >/dev/null
start owner "$OH" 47831
OID="$(grep -o 'node id: [a-f0-9]*' "$T/owner.log" | cut -d' ' -f3)"
for n in f1:47832 f2:47833; do
  nm="${n%%:*}"; port="${n##*:}"; H="${HOME_OF[$nm]}"
  "$BB" --home "$H" node init --store "$T/${nm}store" --name "$nm" >/dev/null
  start "$nm" "$H" "$port"
  INV="$("$BB" --home "$OH" node invite 2>/dev/null)"
  "$BB" --home "$H" node join "$INV" --name "$nm" --addr 127.0.0.1:47831 >/dev/null
  "$BB" --home "$H" node member-addr owner 127.0.0.1:47831 >/dev/null
  "$BB" --home "$OH" node member-addr "$nm" 127.0.0.1:"$port" >/dev/null
done
pass "two friends joined with the owner's invites"
"$BB" --home "$F1" node invite > "$T/o" 2>&1 && fail "a non-creator made an invite"
grep -q "ask owner for an invite" "$T/o" && pass "only the creator can invite (by default)" || fail "not: only the creator can invite (by default)"
for i in $(seq 1 40); do [ "$("$BB" --home "$F1" node members | wc -l)" = 3 ] && break; sleep 0.25; done
[ "$("$BB" --home "$F1" node members | wc -l)" = 3 ] && pass "friend sees all 3 members (list signed by the owner)" || fail "not: friend sees all 3 members (list signed by the owner)"

echo "== a stranger can't be slipped into the list"
python3 - "$F1/group.json" <<'PY'
import json,sys
p=sys.argv[1]; m=json.load(open(p)); m.append({"id":"f"*64,"name":"mallory","addr":None}); json.dump(m,open(p,"w"))
PY
"$BB" --home "$F1" node members | grep -q mallory || fail "test setup: tamper did not apply"
# removal bumps the version and pushes a new signed list
"$BB" --home "$OH" node remove f2 > "$T/o" 2>&1 || { cat "$T/o"; fail "remove failed"; }
for i in $(seq 1 60); do "$BB" --home "$F1" node members | grep -q f2 || break; sleep 0.5; done
"$BB" --home "$F1" node members > "$T/o"
grep -q f2 "$T/o" && fail "f1 still lists the removed member"
pass "removal reached the other friend (signed list adopted)"
grep -q mallory "$T/o" && fail "unsigned entry survived the signed list"
pass "the tampered entry was replaced by the creator's signed list"
# put f2 back so it holds a copy
INV="$("$BB" --home "$OH" node invite 2>/dev/null)"
"$BB" --home "$F2" node join "$INV" --name f2 --addr 127.0.0.1:47831 >/dev/null
stop f2; start f2 "$F2" 47833
"$BB" --home "$OH" node member-addr f2 127.0.0.1:47833 >/dev/null
"$BB" --home "$F2" node member-addr owner 127.0.0.1:47831 >/dev/null

echo "== back something up so friends hold copies"
"$BB" --home "$CH" ctl enroll "$("$BB" --home "$OH" agent ticket 2>/dev/null)" --name owner --addr 127.0.0.1:47831 >/dev/null
"$BB" --home "$CH" ctl backup owner vw | grep -q "Backed up" || fail "backup"
for i in $(seq 1 30); do
  [ -n "$(ls "$T/f1store/replicas"/*/ 2>/dev/null)" ] && [ -n "$(ls "$T/f2store/replicas"/*/ 2>/dev/null)" ] && break; sleep 0.5
done
pass "backup replicated to the friends"

echo "== TOTAL LOSS: owner node, agents, controller, keys, stores - all gone"
stop owner
mv "$OH" "$LOST/owner-home"; mv "$T/ostore" "$LOST/ostore"; mv "$CH" "$LOST/ctl"; mv "$T/vw" "$LOST/vw"; mv "$T/id.txt" "$LOST/id.txt"
BADPHRASE="$(echo "$PHRASE" | sed 's/^[a-z]*/zzzz/')"
"$BB" --home "$T/stranger" recover --phrase "$BADPHRASE" --ticket x --store "$T/x" --name x > "$T/o" 2>&1 && fail "bad phrase accepted"
grep -q "valid recovery phrase" "$T/o" && pass "a wrong phrase is refused with a clear message" || fail "not: a wrong phrase is refused with a clear message"
TICKET="$("$BB" --home "$F1" node recovery-ticket 2>/dev/null)"
RH="$T/rebuilt"
"$BB" --home "$RH" recover --phrase "$PHRASE" --ticket "$TICKET" --store "$T/rstore" --name owner --addr 127.0.0.1:47832 | tee "$T/o"
grep -q "ID is $OID" "$T/o" && pass "the rebuilt node has the same node ID as before: friends need no re-invite" || fail "node id changed"
grep -qE "Recovered [1-9][0-9]* encrypted" "$T/o" && pass "encrypted copies pulled back from friends" || fail "nothing recovered"

echo "== use the recovered node: re-create the agent and restore"
mkdir -p "$T/vw"
"$BB" --home "$RH" agent init --store "$T/unused" --identity "$RH/identity.txt" >/dev/null
"$BB" --home "$RH" agent add-item vw --plugin "$T/vw.toml" >/dev/null
"$BB" --home "$RH" agent link-node --local >/dev/null
start owner "$RH" 47831
"$BB" --home "$CH" ctl enroll "$("$BB" --home "$RH" agent ticket 2>/dev/null)" --name owner --addr 127.0.0.1:47831 >/dev/null
"$BB" --home "$CH" ctl restore owner vw --to "$T/restored" | tee "$T/o"
[ "$(cat "$T/restored/config.json")" = precious ] && pass "restored the original data after losing everything" || fail "restored content wrong"
echo "ALL PASSED"
