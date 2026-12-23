#!/usr/bin/env bash
# M3 end-to-end on loopback: an owner node + 3 friend nodes + an agent + a controller, all
# separate homes/node IDs. Checks replication, quotas, pin, delete/undelete, owner-only
# fetch with fallback past a corrupt friend copy, and restore through the node.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
# Never install or restart a real background service on the machine running the tests.
export BB_NO_SERVICE=1
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-m3.XXXXXX)"; PIDS=()
trap 'for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; for p in "${PIDS[@]:-}"; do i=0; while kill -0 "$p" 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_LOCAL=1
b() { local h="$1"; shift; "$BB" --home "$T/$h" "$@"; }
start() { b "$1" run > "$T/$1.log" 2>&1 & PIDS+=($!); for i in $(seq 1 60); do grep -q "listening on" "$T/$1.log" 2>/dev/null && break; sleep 0.2; done
  eval "ADDR_$1=127.0.0.1:$(grep -o 'listening on .*:[0-9]*' "$T/$1.log" | grep -o '[0-9]*$' | head -1)"; }
addr() { local v="ADDR_$1"; echo "${!v}"; }

# fake app data and a no-op-hook manifest
D="$T/vw"; mkdir -p "$D"
sqlite3 "$D/db.sqlite3" "CREATE TABLE c(id INTEGER PRIMARY KEY, n TEXT); INSERT INTO c(n) VALUES ('bank'),('mail');"
echo key > "$D/rsa_key.pem"; echo '{}' > "$D/config.json"
sed -e 's|^stop = .*|stop = "true"|' -e 's|^start = .*|start = "true"|' -e 's|^health = .*|health = "true"|' \
    "$(dirname "$0")/../plugins/vaultwarden.toml" > "$T/vw.toml"
PUB="$("$BB" keygen --out "$T/id.txt" | sed -n 's/^Public key.*: //p')"

# --- nodes: owner O with 2 wanted copies; friends F1,F2 normal, F3 nearly full ----------
b O node init --store "$T/O-store" --name owner --copies 2 >/dev/null
for f in F1 F2; do b $f node init --store "$T/$f-store" --name $f >/dev/null; done
b F3 node init --store "$T/F3-store" --name F3 --quota-gb 0.000001 >/dev/null
for h in O F1 F2 F3; do start $h; done
pass "4 nodes running"

# --- join: friends join the owner's group -----------------------------------------------
for f in F1 F2 F3; do
  INV="$(b O node invite 2>/dev/null)"
  b $f node join "$INV" --name $f --addr "$(addr O)" >/dev/null && pass "$f joined" || fail "not: $f joined"
  [ "$f" = F1 ] && { b F1 node join "$INV" --name x --addr "$(addr O)" 2>/dev/null && fail "invite reused" || pass "invite is one-use"; }
done
for f in F1 F2 F3; do b O node member-addr $f "$(addr $f)" >/dev/null; done
b O node members | grep -c . | grep -q 4 && pass "owner sees 4 members" || fail "not: owner sees 4 members"
b F2 node members | grep -q owner && pass "friend learned the group from the invite" || fail "not: friend learned the group from the invite"

# --- owner's agent + controller ----------------------------------------------------------
b A agent init --store "$T/A-unused" --identity "$T/id.txt" >/dev/null
b A agent add-item vaultwarden --plugin "$T/vw.toml" --data-dir "$D" >/dev/null
b A agent link-node "$(b O node ticket 2>/dev/null)" --addr "$(addr O)" >/dev/null && pass "agent linked to node with ticket" || fail "not: agent linked to node with ticket"
start A
b C ctl enroll "$(b A agent ticket 2>/dev/null)" --name vault --addr "$(addr A)" >/dev/null
b C ctl enroll "$(b O node ticket 2>/dev/null)" --name node --addr "$(addr O)" >/dev/null && pass "controller enrolled with agent and node" || fail "not: controller enrolled with agent and node"

# --- backup replicates to friends ---------------------------------------------------------
b C ctl backup vault vaultwarden | tee "$T/o"
KEY="$(ls "$T/O-store/own" | grep -E '^[0-9a-f]{32}$' | head -1)"
n=0; for f in F1 F2 F3; do ls "$T"/$f-store/replicas/*/"$KEY"/current.json >/dev/null 2>&1 && n=$((n+1)); done
[ "$n" = 2 ] && pass "exactly 2 friends hold the item (F3 quota never exceeded)" || fail "expected 2 friend copies, got $n"
b C ctl status vault | tee "$T/o"; grep -q "friend copies 2/2" "$T/o" && pass "status shows 2/2 friend copies" || fail "not: status shows 2/2 friend copies"
b C ctl node-status node > "$T/o" 2>&1; V="$("$BB" selftest | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')"; [ "$(grep -c "MB used, bb $V" "$T/o")" -ge 2 ] && pass "the node knows which bb version each friend runs" || { cat "$T/o"; fail "friend versions"; }
grep -rq "bank" "$T"/F?-store "$T/O-store" 2>/dev/null && fail "plaintext found" || pass "nodes hold ciphertext only"

grep -q '"text":"Received [^"]* from ' "$T/F1/activity.json" "$T/F2/activity.json" 2>/dev/null && pass "a friend's activity says what arrived and from whom" || fail "incoming backups not listed"

# --- nothing changed, nothing sent ---------------------------------------------------------
BEFORE="$(cat "$T/O-store/own/$KEY/current.json")"
sleep 1; b C ctl backup vault vaultwarden | tee "$T/o"
grep -q "nothing was sent" "$T/o" && [ "$(cat "$T/O-store/own/$KEY/current.json")" = "$BEFORE" ] && pass "an unchanged app sends nothing" || fail "unchanged app uploaded again"
echo "new setting" >> "$D/config.json"
b C ctl backup vault vaultwarden >/dev/null; [ "$(cat "$T/O-store/own/$KEY/current.json")" != "$BEFORE" ] && pass "a changed file is sent" || fail "a change was not sent"
rm -f "$T/O-store/own/$KEY/current.json" "$T/O-store/own/$KEY"/current-*.bb
b C ctl backup vault vaultwarden >/dev/null; [ -f "$T/O-store/own/$KEY/current.json" ] && pass "sent again when the server no longer has it" || fail "not resent to a server that lost it"

# --- pin: survives the next backup --------------------------------------------------------
b C ctl pin node vaultwarden | grep -q pinned && pass "pinned" || fail "not: pinned"
sqlite3 "$D/db.sqlite3" "INSERT INTO c(n) VALUES ('new-after-pin')"
b C ctl backup vault vaultwarden >/dev/null
PINNED=$(ls "$T"/F?-store/replicas/*/"$KEY"/pinned.json 2>/dev/null | wc -l)
[ "$PINNED" = 2 ] && pass "pin held by 2 friends" || fail "pin holders: $PINNED"
for f in F1 F2 F3; do for d in "$T"/$f-store/replicas/*/"$KEY"; do [ -f "$d/pinned.json" ] && ! cmp -s "$d"/pinned-*.bb "$d"/current-*.bb && pass "$f: pinned copy differs from the newer current copy"; done; done
b C ctl status vault | grep -q "pinned on" && pass "status shows the pin" || fail "not: status shows the pin"

# --- delete with undo ----------------------------------------------------------------------
b C ctl delete node vaultwarden | grep -q "pending delete" && pass "delete started its countdown" || fail "not: delete started its countdown"
b C ctl status vault | grep -q "PENDING DELETE" && pass "status shows pending delete with time left" || fail "not: status shows pending delete with time left"
ls "$T"/F?-store/replicas/*/"$KEY"/pending_delete.json 2>/dev/null | wc -l | grep -q 2 && pass "friends hold it pending, still restorable" || fail "not: friends hold it pending, still restorable"
b C ctl restore vault vaultwarden --verify >/dev/null && pass "restore works during the window" || fail "not: restore works during the window"
b C ctl undelete node vaultwarden | grep -q undeleted && pass "undelete" || fail "not: undelete"
ls "$T"/F?-store/replicas/*/"$KEY"/pending_delete.json 2>/dev/null && fail "friends still pending" || pass "undelete reached friends"
b C ctl unpin node vaultwarden >/dev/null; ls "$T"/F?-store/replicas/*/"$KEY"/pinned.json 2>/dev/null && fail "pin remained" || pass "unpin removed it from friends"

# --- fetch survives losing the local copy and a corrupt friend ----------------------------
rm -f "$T/O-store/own/$KEY"/current-*.bb "$T/O-store/own/$KEY/current.json"
FIRST="$(ls "$T"/F?-store/replicas/*/"$KEY"/current-*.bb | head -1)"; printf 'corrupt' >> "$FIRST"
b C ctl fetch node vaultwarden --out "$T/got.bb" | grep -q checked && pass "fetched from the remaining good friend; corrupt copy skipped" || fail "not: fetched from the remaining good friend; corrupt copy skipped"
b C ctl restore vault vaultwarden --to "$T/out" | grep -q Extracted && [ "$(sqlite3 "$T/out/db.sqlite3" 'select count(*) from c')" = 3 ] && pass "restore through node + friends returned the latest data" || fail "not: restore through node + friends returned the latest data"

# --- strangers ------------------------------------------------------------------------------
mkdir -p "$T/S"; echo "[{\"name\":\"n\",\"id\":\"$(b O agent controllers >/dev/null 2>&1; grep -o 'node id: [a-f0-9]*' "$T/O.log" | cut -d' ' -f3)\",\"addr\":\"$(addr O)\"}]" > "$T/S/agents.json"
b S ctl node-status n 2>/dev/null && fail "stranger read node status" || pass "unenrolled machine refused by the node"
# --- a linked agent is not your controller --------------------------------------------------
NID="$(grep -o 'node id: [a-f0-9]*' "$T/O.log" | cut -d' ' -f3 | head -1)"
mkdir -p "$T/A"; echo "[{\"name\":\"n\",\"id\":\"$NID\",\"addr\":\"$(addr O)\"}]" > "$T/A/agents.json"
# Act with the agent's own identity (what a taken-over machine has), not its separate app identity.
cp "$T/A/secret.key" "$T/A/controller.key"
b A ctl update n --binary "$BB" --force 2>/dev/null && fail "a linked agent pushed an update to the node" || pass "a linked agent can't update the node"
grep -q "refused an update request" "$T/O.log" && pass "node logged the refused update" || fail "not: node logged the refused update"
b A ctl invite n > "$T/o" 2>&1 && fail "a linked agent made an invite"
grep -q "only your controller can do that" "$T/o" && pass "a linked agent can't invite or administer the node" || { cat "$T/o"; fail "refused for another reason"; }
b A2 agent init --store "$T/A2-unused" --identity "$T/id.txt" >/dev/null
b A2 agent link-node "$(b O node ticket 2>/dev/null)" --addr "$(addr O)" >/dev/null
mkdir -p "$T/A2"; cp "$T/A/agents.json" "$T/A2/agents.json"; cp "$T/A2/secret.key" "$T/A2/controller.key"
b A2 ctl fetch n vaultwarden --out "$T/steal.bb" > "$T/o" 2>&1 && fail "a second agent read the first agent's item"
grep -q "another computer already backs up" "$T/o" && pass "an agent can't read another agent's items" || { cat "$T/o"; fail "refused for another reason"; }
[ -f "$T/steal.bb" ] && fail "stolen blob written"
b A ctl fetch n vaultwarden --out "$T/own.bb" >/dev/null 2>&1 && pass "an agent can still use its own items" || fail "not: an agent can still use its own items"
ls "$T"/O-store/scratch/plain.* 2>/dev/null && fail "plaintext scratch left on the node" || pass "no decrypted scratch left on the node"
# --- a second agent can't overwrite the first one's backup ------------------------------------
sqlite3 "$T/A2-db.sqlite3" "CREATE TABLE c(n TEXT); INSERT INTO c VALUES ('attacker')"; mkdir -p "$T/A2-vw"; mv "$T/A2-db.sqlite3" "$T/A2-vw/db.sqlite3"
b A2 agent add-item vaultwarden --plugin "$T/vw.toml" --data-dir "$T/A2-vw" >/dev/null
start A2
b C ctl enroll "$(b A2 agent ticket 2>/dev/null)" --name thief --addr "$(addr A2)" >/dev/null
R="$(b C ctl backup thief vaultwarden 2>&1 || true)"; echo "$R" | grep -qi "another computer already backs up" && pass "a second agent can't overwrite the first agent's item" || { echo "$R"; fail "agent overwrite not refused"; }
b C ctl restore vault vaultwarden --to "$T/out2" >/dev/null && [ "$(sqlite3 "$T/out2/db.sqlite3" 'select count(*) from c')" = 3 ] && pass "...and the first agent's data is untouched" || fail "first agent's data changed"
echo "ALL PASSED"
