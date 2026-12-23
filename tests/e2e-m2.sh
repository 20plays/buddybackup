#!/usr/bin/env bash
# M2 end-to-end: one agent and one controller (separate homes, separate node IDs) talking
# over iroh on loopback. No internet needed (BB_LOCAL=1). Leaves nothing behind.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
# Never install or restart a real background service on the machine running the tests.
export BB_NO_SERVICE=1
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-m2.XXXXXX)"
AGENT_PID=""
trap '[ -n "$AGENT_PID" ] && kill "$AGENT_PID" 2>/dev/null && { i=0; while kill -0 "$AGENT_PID" 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; }; rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_LOCAL=1

D="$T/vw-data"; mkdir -p "$D"
sqlite3 "$D/db.sqlite3" "CREATE TABLE c(id INTEGER PRIMARY KEY, n TEXT); INSERT INTO c(n) VALUES ('bank'),('mail');"
echo key > "$D/rsa_key.pem"; echo '{}' > "$D/config.json"
sed -e 's|^stop = .*|stop = "true"|' -e 's|^start = .*|start = "true"|' -e 's|^health = .*|health = "true"|' \
    "$(dirname "$0")/../plugins/vaultwarden.toml" > "$T/vw.toml"

AH="$T/agent-home"; CH="$T/ctl-home"; EH="$T/evil-home"

# --- set up the agent: encrypts with the public key only, holds no identity -----------
PUB="$("$BB" keygen --out "$T/id.txt" | sed -n 's/^Public key.*: //p')"
"$BB" --home "$AH" agent init --store "$T/store" --recipient "$PUB" >/dev/null
"$BB" --home "$AH" agent add-item vaultwarden --plugin "$T/vw.toml" --data-dir "$D" >/dev/null
pass "agent configured"

"$BB" --home "$AH" run > "$T/agent.log" 2>&1 &
AGENT_PID=$!
for i in $(seq 1 50); do grep -q "listening on" "$T/agent.log" 2>/dev/null && break; sleep 0.2; done
grep -q "node id" "$T/agent.log" || { cat "$T/agent.log"; fail "agent did not start"; }
PORT="127.0.0.1:$(grep -o 'listening on .*:[0-9]*' "$T/agent.log" | grep -o '[0-9]*$' | head -1)"
pass "agent running on $PORT"

# --- a stranger (never enrolled) is refused ------------------------------------------
TICKET="$("$BB" --home "$AH" agent ticket 2>/dev/null)"
"$BB" --home "$EH" ctl enroll "bbenr1-AAAA" --name x 2>/dev/null && fail "garbage ticket accepted" || pass "garbage ticket rejected"
# build a stranger agent entry by hand (copying the real id) and try to ask without enrolling
mkdir -p "$EH"; AID="$(grep -o 'node id: [a-f0-9]*' "$T/agent.log" | cut -d' ' -f3)"
echo "[{\"name\":\"a\",\"id\":\"$AID\",\"addr\":\"$PORT\"}]" > "$EH/agents.json"
"$BB" --home "$EH" ctl status a 2>/dev/null && fail "stranger got status" || pass "unenrolled node ID is refused"

# --- enroll the controller, once -----------------------------------------------------
"$BB" --home "$CH" ctl enroll "$TICKET" --name vault --addr "$PORT" >/dev/null && pass "controller enrolled with ticket" || fail "not: controller enrolled with ticket"
"$BB" --home "$EH" ctl enroll "$TICKET" --name y --addr "$PORT" 2>/dev/null && fail "ticket worked twice" || pass "ticket is one-use"

# --- drive it from the controller ----------------------------------------------------
"$BB" --home "$CH" ctl status vault | tee "$T/o"
grep -q "no backup yet" "$T/o" && grep -q "holds no decryption key" "$T/o" || fail "status output wrong"
pass "status over iroh"

"$BB" --home "$CH" ctl backup vault vaultwarden | tee "$T/o"
grep -q "1 databases, 2 files" "$T/o" || fail "backup output wrong"
"$BB" --home "$CH" ctl status vault | grep -q "verified just now" && pass "backup triggered over iroh; status shows it" || fail "not: backup triggered over iroh; status shows it"
grep -rq "bank" "$T/store" && fail "plaintext in store" || pass "store holds ciphertext only"

# agent has no key: restore must be refused, not crash
"$BB" --home "$CH" ctl restore vault vaultwarden --verify 2>"$T/e" && fail "agent restored without a key" || true
grep -q "no decryption key" "$T/e" && pass "agent without a key refuses restore, by design" || fail "not: agent without a key refuses restore, by design"

# single-box setup: give the agent the identity, restart it, restore over iroh
kill "$AGENT_PID"; wait "$AGENT_PID" 2>/dev/null || true
"$BB" --home "$AH" agent init --store "$T/store" --identity "$T/id.txt" >/dev/null
"$BB" --home "$AH" run > "$T/agent.log" 2>&1 &
AGENT_PID=$!
for i in $(seq 1 50); do grep -q "listening on" "$T/agent.log" 2>/dev/null && break; sleep 0.2; done
PORT="127.0.0.1:$(grep -o 'listening on .*:[0-9]*' "$T/agent.log" | grep -o '[0-9]*$' | head -1)"
sed -i "s|\"addr\": *\"[^\"]*\"|\"addr\": \"$PORT\"|" "$CH/agents.json"
"$BB" --home "$CH" ctl restore vault vaultwarden --verify | tee "$T/o"
grep -q "Verified .vaultwarden.: 3 files, 1 databases" "$T/o" || fail "verify over iroh wrong"
pass "verify-only restore over iroh"
"$BB" --home "$CH" ctl restore vault vaultwarden --to "$T/out" | grep -q Extracted || fail "extract failed"
cmp "$D/rsa_key.pem" "$T/out/rsa_key.pem" && [ "$(sqlite3 "$T/out/db.sqlite3" 'select count(*) from c')" = 2 ] && pass "extract over iroh matches the source" || fail "not: extract over iroh matches the source"
echo "[]" > "$T/none.json"
rm -rf "$D"; "$BB" --home "$CH" ctl restore vault vaultwarden >/dev/null && [ -f "$D/rsa_key.pem" ] && [ "$(sqlite3 "$D/db.sqlite3" 'select count(*) from c')" = 2 ] && pass "in-place restore over iroh brought the deleted app back" || fail "not: in-place restore over iroh brought the deleted app back"

# --- revoke --------------------------------------------------------------------------
"$BB" --home "$AH" agent revoke "$(hostname)" >/dev/null 2>&1 || "$BB" --home "$AH" agent revoke "$("$BB" --home "$AH" agent controllers | awk '{print $1}' | head -1)" >/dev/null
"$BB" --home "$CH" ctl status vault 2>/dev/null && fail "revoked controller still allowed" || pass "revoked controller is refused"
echo "ALL PASSED"
