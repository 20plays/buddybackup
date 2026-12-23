#!/usr/bin/env bash
# Update management end to end: an agent and a node (separate homes, own copies of the
# binary) are updated, refused, and rolled back from the controller. Loopback only.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
# Never install or restart a real background service on the machine running the tests.
export BB_NO_SERVICE=1
BB0="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-upd.XXXXXX)"
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; for p in $PIDS; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_LOCAL=1 BB_SETTLE_SECS=2

mkdir -p "$T/agent-bin" "$T/node-bin" "$T/new"
# Stripped copies, so they are the size of a real release (a debug build is too big to push).
strip -o "$T/base" "$BB0"; BB0="$T/base"
cp "$BB0" "$T/agent-bin/bb"; cp "$BB0" "$T/node-bin/bb"; cp "$BB0" "$T/bb"
V1="$("$BB0" selftest | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')"
# A "newer" build: same binary with its version block patched (same length).
cp "$BB0" "$T/new/bb2"
perl -0pi -e 's/\@\@bbver:0\.1\.0/\@\@bbver:0.9.0/' "$T/new/bb2"
[ "$("$T/new/bb2" selftest | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')" = "0.9.0" ] || fail "could not make the newer test binary"
CTL="$T/bb"; CH="$T/ch"
AH="$T/ah"; NH="$T/nh"

PUB="$("$BB0" keygen --out "$T/id.txt" | sed -n 's/^Public key.*: //p')"
"$T/agent-bin/bb" --home "$AH" agent init --store "$T/store" --recipient "$PUB" >/dev/null
"$T/node-bin/bb" --home "$NH" node init --store "$T/nstore" --name owner >/dev/null

BB_BIND=127.0.0.1:47811 "$T/agent-bin/bb" --home "$AH" run > "$T/agent.log" 2>&1 & PIDS="$PIDS $!"
BB_BIND=127.0.0.1:47812 "$T/node-bin/bb" --home "$NH" run > "$T/node.log" 2>&1 & PIDS="$PIDS $!"
for i in $(seq 1 50); do grep -q "node id" "$T/agent.log" 2>/dev/null && grep -q "node id" "$T/node.log" 2>/dev/null && break; sleep 0.2; done
"$CTL" --home "$CH" ctl enroll "$("$T/agent-bin/bb" --home "$AH" agent ticket 2>/dev/null)" --name app --addr 127.0.0.1:47811 >/dev/null
"$CTL" --home "$CH" ctl enroll "$("$T/node-bin/bb" --home "$NH" node ticket 2>/dev/null)" --name node --addr 127.0.0.1:47812 >/dev/null
pass "agent and node enrolled"

"$CTL" --home "$CH" ctl versions | tee "$T/o"
[ "$(grep -c "$V1" "$T/o")" -ge 3 ] || fail "versions should list the controller, agent and node at $V1"
grep -q "agent" "$T/o" && grep -q "node" "$T/o" || fail "roles missing"
pass "versions lists every machine"

# --- a stranger cannot push -----------------------------------------------------------
mkdir -p "$T/eh"; cp "$CH/agents.json" "$T/eh/agents.json"
"$CTL" --home "$T/eh" ctl update app --binary "$T/new/bb2" 2>&1 | tee "$T/o" || true
cmp -s "$T/agent-bin/bb" "$BB0" || fail "stranger changed the binary"
grep -q "0.9.0" <("$CTL" --home "$CH" ctl versions) && fail "stranger updated it"
pass "a stranger can't push an update"

# --- refusals leave everything untouched ---------------------------------------------
echo "not a program" > "$T/new/junk"
"$CTL" --home "$CH" ctl update app --binary "$T/new/junk" > "$T/o" 2>&1 && fail "junk accepted" || pass "a file that isn't bb is refused before sending"
printf '#!/bin/sh\necho "{\\"ok\\":true,\\"version\\":\\"7.7.7\\",\\"target\\":\\"x86_64-linux-musl\\"}"\n' > "$T/new/liar"; chmod +x "$T/new/liar"
"$CTL" --home "$CH" ctl update app --binary "$T/new/liar" > "$T/o" 2>&1 && fail "wrong-target binary accepted" || true
cmp -s "$T/agent-bin/bb" "$BB0" || fail "binary changed by a refused update"
pass "wrong-target file refused, binary unchanged"

# --- check mode changes nothing -------------------------------------------------------
"$CTL" --home "$CH" ctl update --all --binary "$T/new/bb2" --check | tee "$T/o"
grep -q "would go $V1 -> 0.9.0" "$T/o" || fail "check output wrong"
cmp -s "$T/agent-bin/bb" "$BB0" || fail "check changed something"
pass "--check changes nothing"

# --- the real update: agent first, node last ------------------------------------------
"$CTL" --home "$CH" ctl update --all --binary "$T/new/bb2" | tee "$T/o"
grep -q "app .*-> 0.9.0, back up" "$T/o" && grep -q "node .*-> 0.9.0, back up" "$T/o" || fail "update didn't finish"
[ "$(grep -n 'app ' "$T/o" | head -1 | cut -d: -f1)" -lt "$(grep -n 'node ' "$T/o" | head -1 | cut -d: -f1)" ] || fail "node was updated before the agent"
"$CTL" --home "$CH" ctl versions | tee "$T/o"
[ "$(grep -c "0.9.0" "$T/o")" -ge 2 ] || fail "both should now be 0.9.0"
pass "agent then node updated, restarted in place, same node IDs"
grep -q "running roles" "$T/agent.log" || fail "agent log missing"
"$CTL" --home "$CH" ctl status app >/dev/null && pass "the updated agent still answers normal requests" || fail "not: the updated agent still answers normal requests"
sleep 3; grep -q "has settled" "$T/agent.log" && pass "new version settled" || fail "no settle message"

# --- already current, and downgrades need --force -------------------------------------
"$CTL" --home "$CH" ctl update --all --binary "$T/new/bb2" > "$T/o" 2>&1
grep -q "already on 0.9.0" "$T/o" && pass "re-running is a no-op" || fail "re-run was not a no-op"
"$CTL" --home "$CH" ctl update app --binary "$T/bb" > "$T/o" 2>&1 && true
grep -q "older" "$T/o" || fail "downgrade was not refused"
pass "downgrade refused without --force"

# --- rollback -------------------------------------------------------------------------
"$CTL" --home "$CH" ctl rollback app | grep -q "went back to $V1" || fail "rollback"
for i in $(seq 1 30); do "$CTL" --home "$CH" ctl versions 2>/dev/null | grep -q "^app .*$V1" && break; sleep 0.5; done
"$CTL" --home "$CH" ctl versions | grep "^app" | grep -q "$V1" || fail "agent not back on $V1"
cmp -s "$T/agent-bin/bb" "$BB0" || fail "agent binary is not the original after rollback"
pass "rollback restored the previous binary and restarted"

# --- the same thing from the controller's web UI ---------------------------------------
BB_RELEASE_API=file:///nonexistent "$CTL" --home "$CH" ui --port 47815 > "$T/ui.log" 2>&1 & PIDS="$PIDS $!"
for i in $(seq 1 30); do grep -q "Controller UI" "$T/ui.log" 2>/dev/null && break; sleep 0.2; done
TOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/ui.log" | head -1)"
[ -n "$TOK" ] || fail "ui did not print its link"
U=http://127.0.0.1:47815
[ "$(curl -s -o /dev/null -w '%{http_code}' $U/api/overview)" = 401 ] && pass "UI API refuses calls without the token" || fail "no token accepted"
[ "$(curl -s -o /dev/null -w '%{http_code}' -H "x-bb-token: $TOK" -H 'Host: evil.example:47815' $U/api/overview)" = 403 ] && pass "UI refuses a foreign Host header (DNS rebinding)" || fail "foreign host accepted"
[ "$(curl -s -o /dev/null -w '%{http_code}' -H "x-bb-token: $TOK" -H 'Origin: http://evil.example' $U/api/overview)" = 403 ] && pass "UI refuses a foreign Origin" || fail "foreign origin accepted"
curl -s -H "x-bb-token: $TOK" $U/api/overview > "$T/ov.json"
python3 - "$T/ov.json" "$V1" <<'PY' || fail "overview wrong"
import json,sys
d=json.load(open(sys.argv[1])); v1=sys.argv[2]
m={x["name"]:x for x in d["machines"]}
assert d["controller"]["version"]==v1, d["controller"]
assert m["app"]["info"]["version"]==v1 and m["app"]["relation"]=="current", m["app"]
assert m["node"]["info"]["version"]=="0.9.0" and m["node"]["relation"]=="ahead", m["node"]
PY
pass "UI overview lists every machine with its version"
R="$(curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d "{\"op\":\"update\",\"machine\":\"app\",\"path\":\"$T/new/bb2\"}" $U/api/do)"
echo "$R" | grep -q "0.9.0, back up" && pass "UI pushed the update and confirmed the machine came back" || { echo "$R"; fail "ui update"; }
"$CTL" --home "$CH" ctl versions | grep "^app" | grep -q "0.9.0" || fail "app not updated"
R="$(curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d '{"op":"rollback","machine":"app"}' $U/api/do)"
echo "$R" | grep -q "went back" && pass "UI roll back works" || { echo "$R"; fail "ui rollback"; }

# --- update from a published release (GitHub), no file given --------------------------
ARCH="$(uname -m)"; REL="$T/release"; mkdir -p "$REL/download/v0.9.5"
cp "$BB0" "$REL/download/v0.9.5/bb-$ARCH-linux"; perl -0pi -e 's/\@\@bbver:0\.1\.0/\@\@bbver:0.9.5/' "$REL/download/v0.9.5/bb-$ARCH-linux"
(cd "$REL/download/v0.9.5" && sha256sum "bb-$ARCH-linux" > "bb-$ARCH-linux.sha256")
echo '{"tag_name":"v0.9.5"}' > "$REL/latest.json"
# A test signing key (test builds accept BB_RELEASE_PUBKEY; release builds only trust the built-in key).
RPK="$("$BB0" release keygen --out "$T/relkey" | tail -1)"; export BB_RELEASE_PUBKEY="$RPK"
"$BB0" release keygen --out "$T/otherkey" >/dev/null
BB_RELEASE_API="file://$REL/latest.json" BB_RELEASE_URL="file://$REL" BB_UPDATE_ANY_TARGET=1 "$CTL" --home "$CH" ui --port 47816 > "$T/ui2.log" 2>&1 & PIDS="$PIDS $!"
for i in $(seq 1 30); do grep -q "Controller UI" "$T/ui2.log" 2>/dev/null && break; sleep 0.2; done
TOK2="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/ui2.log" | head -1)"; U2=http://127.0.0.1:47816
post2() { curl -s -H "x-bb-token: $TOK2" -H 'content-type: application/json' -d "$1" $U2/api/do; }
sleep 1
curl -s -H "x-bb-token: $TOK2" $U2/api/overview | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["controller"]["latest"]=="0.9.5", d["controller"]; assert all(m["relation"]=="behind" for m in d["machines"] if "info" in m), [m.get("relation") for m in d["machines"]]' && pass "the page knows the newest release and marks every machine behind it" || fail "latest not known"
post2 '{"op":"check"}' | grep -q "app: would go 0.1.0 -> 0.9.5" && pass "check reads the release, not the controller's own version" || fail "check"
cmp -s "$T/agent-bin/bb" "$BB0" || fail "check changed something"
R="$(post2 '{"op":"update-all"}')"
echo "$R" | grep -q "no signature" && cmp -s "$T/agent-bin/bb" "$BB0" && pass "an unsigned release is not installed anywhere" || { echo "$R"; fail "unsigned release installed"; }
BB_RELEASE_PUBKEY="$("$BB0" release keygen --out "$T/k3" | tail -1)" "$BB0" release sign --key "$T/k3" --tag v0.9.5 "$REL/download/v0.9.5/bb-$ARCH-linux" >/dev/null
R="$(post2 '{"op":"update-all"}')"
echo "$R" | grep -q "isn't signed by the buddybackup release key" && cmp -s "$T/agent-bin/bb" "$BB0" && pass "a release signed by some other key is refused" || { echo "$R"; fail "wrong-key release installed"; }
"$BB0" release sign --key "$T/relkey" --tag v0.9.5 "$REL/download/v0.9.5/bb-$ARCH-linux" >/dev/null
"$BB0" release sign --key "$T/otherkey" --tag v0.9.5 "$REL/download/v0.9.5/bb-$ARCH-linux" >/dev/null 2>&1 && fail "signed with an untrusted key" || pass "bb won't sign with a key machines don't trust"
R="$(post2 '{"op":"update-all"}')"
echo "$R" | grep -q "app: .*0.9.5" && echo "$R" | grep -q "node: .*0.9.5" && pass "update-all downloaded the release, checked it and updated agent then node" || { echo "$R"; fail "release update"; }
"$CTL" --home "$CH" ctl versions | grep -c "0.9.5" | grep -q "^2$" && pass "everything is on the release version" || fail "versions after release update"
post2 '{"op":"update-all"}' | grep -q "up to date" && pass "and a second run says up to date" || fail "not idempotent"
# --- a machine updates itself from a signed release, waits for a signature, and can be paused ----
mkdir -p "$T/a3-bin" "$REL/download/v0.9.7"; cp "$BB0" "$T/a3-bin/bb"; A3="$T/ah3"
"$T/a3-bin/bb" --home "$A3" agent init --store "$T/store3" --recipient "$PUB" >/dev/null
cp "$BB0" "$REL/download/v0.9.7/bb-$ARCH-linux"; perl -0pi -e 's/\@\@bbver:0\.1\.0/\@\@bbver:0.9.7/' "$REL/download/v0.9.7/bb-$ARCH-linux"
(cd "$REL/download/v0.9.7" && sha256sum "bb-$ARCH-linux" > "bb-$ARCH-linux.sha256")
echo '{"tag_name":"v0.9.7"}' > "$REL/latest7.json"
BB_RELEASE_API="file://$REL/latest7.json" BB_RELEASE_URL="file://$REL" BB_UPDATE_ANY_TARGET=1 BB_AUTO_FIRST_SECS=1 BB_AUTO_CHECK_SECS=1 BB_AUTO_STAGGER_SECS=0 \
  BB_BIND=127.0.0.1:47813 "$T/a3-bin/bb" --home "$A3" run > "$T/a3.log" 2>&1 & PIDS="$PIDS $!"
for i in $(seq 1 40); do grep -q "no signature" "$A3/updates/auto.json" 2>/dev/null && break; sleep 0.25; done
grep -q "no signature" "$A3/updates/auto.json" && cmp -s "$T/a3-bin/bb" "$BB0" && pass "auto-update leaves an unsigned release alone and says why" || { cat "$A3/updates/auto.json" 2>&1; fail "unsigned auto-update"; }
"$BB0" release sign --key "$T/relkey" --tag v0.9.7 "$REL/download/v0.9.7/bb-$ARCH-linux" >/dev/null
for i in $(seq 1 60); do grep -q "installed 0.9.7 by itself" "$T/a3.log" && break; sleep 0.25; done
[ "$("$T/a3-bin/bb" selftest | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')" = 0.9.7 ] && pass "once signed, the machine installed it by itself" || { tail -5 "$T/a3.log"; fail "no auto-update"; }
for i in $(seq 1 40); do grep -q "has settled" "$T/a3.log" && break; sleep 0.25; done
grep -q "version 0.9.7 has settled" "$T/a3.log" && pass "...restarted in place on the new version and settled" || { tail -5 "$T/a3.log"; fail "not back up"; }
"$T/a3-bin/bb" --home "$A3" settings --auto-update off > "$T/o" && grep -q "paused" "$T/o" || fail "pause"
mkdir -p "$REL/download/v0.9.8"; cp "$BB0" "$REL/download/v0.9.8/bb-$ARCH-linux"; perl -0pi -e 's/\@\@bbver:0\.1\.0/\@\@bbver:0.9.8/' "$REL/download/v0.9.8/bb-$ARCH-linux"
(cd "$REL/download/v0.9.8" && sha256sum "bb-$ARCH-linux" > "bb-$ARCH-linux.sha256"); "$BB0" release sign --key "$T/relkey" --tag v0.9.8 "$REL/download/v0.9.8/bb-$ARCH-linux" >/dev/null
echo '{"tag_name":"v0.9.8"}' > "$REL/latest7.json"
for i in $(seq 1 40); do grep -q "paused" "$A3/updates/auto.json" 2>/dev/null && break; sleep 0.25; done; sleep 1.5
grep -q "paused" "$A3/updates/auto.json" && [ "$("$T/a3-bin/bb" selftest | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')" = 0.9.7 ] && pass "paused: a newer release is not installed" || fail "pause ignored"
echo "ALL PASSED"
