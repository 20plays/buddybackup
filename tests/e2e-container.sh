#!/usr/bin/env bash
# A desktop (controller + node) and a "container" that runs an app: the container is set up with
# the one command the controller page makes, then managed from the page. Loopback only.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-ctr.XXXXXX)"
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; for p in $PIDS; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_NO_OPEN=1 BB_FORCE_DESKTOP=1 BB_LOCAL=1 BB_NO_SERVICE=1 BB_SETTLE_SECS=2
wait_for() { for i in $(seq 1 60); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.25; done; return 1; }
D="$T/desk"; C="$T/ctr"
mkdir -p "$T/h1" "$T/h2" "$T/h3"

echo "== a server and a desktop, connected"
S="$T/srv"
HOME="$T/h3" BB_PAIR_ADDR=127.0.0.1:47885 "$BB" --home "$S" server --name srv > "$T/server.out" 2>&1 || { cat "$T/server.out"; fail "server"; }
PAIR="$(grep -o 'bbpair1-[A-Za-z0-9_-]*' "$T/server.out")"
(HOME="$T/h3" BB_BIND=127.0.0.1:47885 "$BB" --home "$S" run > "$T/s.log" 2>&1 & echo $! > "$T/s.pid"); PIDS="$PIDS $(cat "$T/s.pid")"
wait_for "$T/s.log" "listening on" || fail "server did not start"
HOME="$T/h1" "$BB" --home "$D" setup > "$T/setup.out" 2>&1 || { cat "$T/setup.out"; fail "setup"; }
(HOME="$T/h1" "$BB" --home "$D" run > "$T/d.log" 2>&1 & echo $! > "$T/d.pid"); PIDS="$PIDS $(cat "$T/d.pid")"
(HOME="$T/h1" python3 "$(cd "$(dirname "$0")" && pwd)/api.py" "$BB" --home "$D" --port 47881 > "$T/ui.log" 2>&1 & echo $! > "$T/ui.pid"); PIDS="$PIDS $(cat "$T/ui.pid")"
wait_for "$T/ui.log" "http://127" || fail "ui did not start"
TOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/ui.log" | head -1)"; U=http://127.0.0.1:47881
get() { curl -s -H "x-bb-token: $TOK" "$U$1"; }
post() { curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d "$1" $U/api/do; }
post "{\"op\":\"pair\",\"ticket\":\"$PAIR\"}" | grep -q '"text":"srv"' && pass "desktop connected to the server from the page" || fail "pair"
get /api/overview | grep -q '"has_agent":true' && pass "page knows the public key" || fail "has_agent"

echo "== the page makes the container command"
CMDJ="$(post '{"op":"machine-command","machine":"srv"}')"
CMD="$(printf '%s' "$CMDJ" | python3 -c 'import json,sys; print(json.load(sys.stdin)["text"])')"
case "$CMD" in "curl -fsSL "*"install.sh | sh -s -- connect --key age1pq1"*" --node bbenr1-"*) pass "command has the key and a one-time code";; *) echo "$CMDJ"; fail "bad command";; esac
KEY="$(echo "$CMD" | sed -n 's/.*--key \([^ ]*\) .*/\1/p')"; CODE="$(echo "$CMD" | sed -n 's/.*--node \([^ ]*\).*/\1/p')"
post '{"op":"machine-command","machine":"srv","arg":"not-a-key"}' | grep -qi "public key" && pass "a wrong key is refused" || fail "bad key accepted"
# A container's code only lets it back up: it can't be turned into control of the server.
EVIL="$(post '{"op":"machine-command","machine":"srv"}' | python3 -c 'import json,sys; print(json.load(sys.stdin)["text"])' | sed -n 's/.*--node \([^ ]*\).*/\1/p')"
R="$(HOME="$T/h3" "$BB" --home "$T/evil" ctl enroll "$EVIL" --name evil --addr 127.0.0.1:47885 2>&1 || true)"
echo "$R" | grep -qi "only lets a machine back up" && pass "a container's code can't enroll a controller" || { echo "$R"; fail "container code became a controller"; }

echo "== inside the container: run that command"
ADDR="127.0.0.1:47885"
# the one-line installer, served from a local folder instead of GitHub
case "$(uname -m)" in aarch64|arm64) A=aarch64;; *) A=x86_64;; esac
REL="$T/rel/latest/download"; mkdir -p "$REL"; cp "$BB" "$REL/bb-$A-linux"; (cd "$REL" && sha256sum "bb-$A-linux" > "bb-$A-linux.sha256")
HOME="$T/h2" BB_RELEASE_URL="file://$T/rel" sh "$(dirname "$0")/../install.sh" --home "$C" connect --key "$KEY" --node "$CODE" --addr "$ADDR" > "$T/conn.out" 2>&1 || { cat "$T/conn.out"; fail "install + connect"; }
[ -x "$T/h2/.local/bin/bb" ] && pass "installer put bb in place and checked its checksum" || fail "bb not installed"
echo "garbage" > "$REL/bb-$A-linux"; HOME="$T/h3" BB_RELEASE_URL="file://$T/rel" sh "$(dirname "$0")/../install.sh" > "$T/bad.out" 2>&1 && fail "installer accepted a bad download" || grep -q "checksum mismatch" "$T/bad.out" && pass "a corrupted download is refused" || fail "not: a corrupted download is refused"
TICKET="$(grep -o 'bbenr1-[A-Za-z0-9_-]*' "$T/conn.out" | tail -1)"
[ -n "$TICKET" ] && pass "it printed a code to paste back" || fail "no ticket printed"
[ "$(grep -c . "$T/conn.out")" -le 4 ] && pass "the installer output is short" || { cat "$T/conn.out"; fail "noisy installer"; }
grep -q "adds this computer by itself" "$T/conn.out" && pass "it says the page picks it up by itself" || { cat "$T/conn.out"; fail "no hand-back note"; }
HOME="$T/h2" "$T/h2/.local/bin/bb" --home "$C" connect --key "$KEY" > "$T/conn2.out" 2>&1 && pass "running it again is harmless" || { cat "$T/conn2.out"; fail "second connect"; }
mkdir -p "$T/vw"; sqlite3 "$T/vw/db.sqlite3" "CREATE TABLE c(n); INSERT INTO c VALUES (1);"; echo k > "$T/vw/rsa_key.pem"
(HOME="$T/h2" BB_DETECT_DIRS="$T/vw" "$BB" --home "$C" run > "$T/c.log" 2>&1 & echo $! > "$T/c.pid"); PIDS="$PIDS $(cat "$T/c.pid")"
wait_for "$T/c.log" "listening on" || fail "container agent did not start"
CADDR="$(cat "$C/local-addr")"

echo "== back on the page"
# The page polls the server with the command's code: the container left its own ticket there.
post '{"op":"machine-joined","machine":"srv","arg":"bbenr1-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}' | grep -q '"text":"{}"' && pass "an unknown code is just 'not yet'" || fail "unknown code"
J="$(post "{\"op\":\"machine-joined\",\"machine\":\"srv\",\"arg\":\"$CODE\",\"addr\":\"$CADDR\"}")"
NAME="$(printf '%s' "$J" | python3 -c 'import json,sys; print(json.loads(json.load(sys.stdin)["text"]).get("name",""))')"
[ -n "$NAME" ] && pass "the page added the container by itself, as '$NAME'" || { echo "$J"; fail "machine-joined"; }
post "{\"op\":\"machine-joined\",\"machine\":\"srv\",\"arg\":\"$CODE\",\"addr\":\"$CADDR\"}" | grep -qi "already used" && pass "the handed-back ticket works once" || fail "hand-back reused"
post "{\"op\":\"enroll\",\"ticket\":\"$TICKET\",\"name\":\"vault2\",\"addr\":\"$CADDR\"}" | grep -qi "already used" && pass "the printed code was the same one-time ticket" || fail "printed ticket still works"
post "{\"op\":\"rename-machine\",\"machine\":\"$NAME\",\"name\":\"vault\"}" >/dev/null
D1="$(post '{"op":"detect","plugin":"vaultwarden"}')"
echo "$D1" | python3 -c '
import json,sys
r={m["machine"]:m for m in json.loads(json.load(sys.stdin)["text"])}
assert not r["this computer"].get("found") and not r["srv"].get("found"), r
f=r["vault"]["found"]; assert len(f)==1 and f[0]["dir"].endswith("/vw"), r' && pass "the page finds Vaultwarden on the container, not on the desktop, or on the server, which is searched too" || fail "detect: $D1"
post "{\"op\":\"add-item\",\"machine\":\"vault\",\"name\":\"vaultwarden\",\"plugin\":\"vaultwarden\",\"path\":\"$T/vw\",\"every\":\"1d\",\"watch\":true}" | grep -q Added && pass "app protected from the page" || fail "add item"
R="$(post '{"op":"backup","machine":"vault","item":"vaultwarden"}')"; echo "$R" | grep -q "Backed up\|Nothing changed" && pass "backed up through the desktop storage" || { echo "$R"; tail -5 "$T/c.log"; fail "backup"; }
rm -rf "$T/vw"
R="$(post '{"op":"restore","machine":"vault","item":"vaultwarden","node":"srv","to":"'"$T"'/out"}')"; echo "$R" | grep -qi "saved .* files into" && [ -f "$T/out/db.sqlite3" ] && pass "restored in the container, no key there" || { echo "$R"; fail "restore"; }
echo ALL PASSED
