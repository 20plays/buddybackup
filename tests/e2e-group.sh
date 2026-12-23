#!/usr/bin/env bash
# Who may invite (only the creator, people they appoint, everyone), removal by appointed people,
# leaving a group, and the creator folding everyone's changes into the signed list that older
# versions read. Five servers on loopback.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
# Never install or restart a real background service on the machine running the tests.
export BB_NO_SERVICE=1
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-grp.XXXXXX)"
declare -A PID PORT
trap 'for p in "${PID[@]}"; do kill $p 2>/dev/null || true; done; for p in "${PID[@]}"; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_LOCAL=1
b() { local n="$1"; shift; "$BB" --home "$T/$n" "$@"; }
PORT=([o]=47851 [a]=47852 [b]=47853 [c]=47854 [d]=47855)
for n in o a b c d; do
  b "$n" node init --store "$T/${n}store" --name "$n" >/dev/null
  BB_BIND=127.0.0.1:${PORT[$n]} "$BB" --home "$T/$n" run > "$T/$n.log" 2>&1 & PID[$n]=$!
done
for n in o a b c d; do for i in $(seq 1 50); do grep -q "node id" "$T/$n.log" 2>/dev/null && break; sleep 0.2; done; done
members() { b "$1" node members | awk '{print $1}' | sort | tr '\n' ' '; }
# Loopback has no discovery: tell every server where the others in its list are.
link() { for x in o a b c d; do for y in $(members "$x"); do [ "$y" = "$x" ] || b "$x" node member-addr "$y" 127.0.0.1:${PORT[$y]} >/dev/null 2>&1 || true; done; done; }
# wait until server $1 lists exactly $2
until_members() { for i in $(seq 1 60); do [ "$(members "$1")" = "$2" ] && return 0; sleep 0.5; done; echo "$1 has: $(members "$1"), wanted: $2"; return 1; }
join() { # who inviter
  local inv; inv="$(b "$2" node invite 2>"$T/inv.err")" || { cat "$T/inv.err"; return 1; }
  b "$1" node join "$inv" --name "$1" --addr 127.0.0.1:${PORT[$2]} > "$T/join.out" 2>&1 || { cat "$T/join.out"; return 1; }
  link
}

echo "== only the creator invites (the default)"
join a o && join b o || fail "creator invites"
until_members a "a b o " || fail "a sees the group"
b a node invite > "$T/x" 2>&1 && fail "a member made an invite"
grep -q "ask o for an invite" "$T/x" && pass "a member is told whom to ask for an invite" || { cat "$T/x"; fail "message"; }
b a node group --invite everyone > "$T/x" 2>&1 && fail "a member changed who may invite"
pass "only the creator decides who may invite"

echo "== appointed people invite and remove"
b o node group --invite appointed --appoint a > "$T/x" 2>&1 || { cat "$T/x"; fail "set appointed"; }
b b node group | grep -q "who may invite: appointed" || fail "b didn't learn the setting"
b b node group | grep -q "appointed: a" && pass "the setting reached the others" || fail "not: the setting reached the others"
b b node invite > "$T/x" 2>&1 && fail "someone not appointed made an invite"
pass "someone not appointed can't invite"
join c a || fail "a's invite"
until_members o "a b c o " && until_members b "a b c o " || fail "c known to all"
pass "an appointed person's invite counts everywhere"
python3 - "$T/o/group.base.json" <<'PY' && pass "the creator folded the new member into its signed list (what older versions read)" || fail "not folded"
import json,sys; assert "c" in [m["name"] for m in json.load(open(sys.argv[1]))]
PY
b b node remove c > "$T/x" 2>&1 && fail "a plain member removed someone"
b a node remove o > "$T/x" 2>&1 && fail "an appointed person removed the creator"
pass "a plain member can't remove anyone, and nobody removes the creator"
b a node remove c > "$T/x" 2>&1 || { cat "$T/x"; fail "a removes c"; }
until_members o "a b o " && until_members b "a b o " || fail "removal spread"
until_members c "c " && pass "an appointed person removed someone; they were told and now stand alone" || fail "c not reset"

echo "== everyone may invite"
# a is no longer appointed: the removal a made must still hold (the creator co-signed it).
b o node group --invite everyone --appoint b > "$T/x" 2>&1 || { cat "$T/x"; fail "set everyone"; }
for i in $(seq 1 30); do b b node group | grep -q "who may invite: everyone" && break; sleep 0.5; done
join d b || fail "b invites d"
until_members o "a b d o " && until_members a "a b d o " && pass "any member can invite now, and a removal holds after its maker stops being appointed" || fail "d not everywhere"
join c b > "$T/x" 2>&1 && fail "a removed person was brought back by a member"
grep -qi "only the group's creator can bring them back" "$T/x" && pass "only the creator can bring back someone who was removed" || { cat "$T/x"; fail "message"; }
until_members c "c " || fail "c's refused join left it in a group"

echo "== leaving"
b o node leave > "$T/x" 2>&1 && fail "the creator left a group with people in it"
grep -q "you can't leave it while others are in it" "$T/x" && pass "the creator can't leave while others are in it" || fail "not: the creator can't leave while others are in it"
b d node leave > "$T/x" 2>&1 || { cat "$T/x"; fail "d leaves"; }
grep -q "after 6 hours" "$T/x" && pass "leaving says friends delete the copies" || fail "not: leaving says friends delete the copies"
[ "$(members d)" = "d " ] || fail "d isn't on its own"
until_members o "a b o " && until_members a "a b o " && until_members b "a b o " && pass "the others learned d left" || fail "leave spread"
python3 - "$T/o/group.base.json" <<'PY' && pass "and the creator's signed list dropped d" || fail "leave not folded"
import json,sys; assert "d" not in [m["name"] for m in json.load(open(sys.argv[1]))]
PY
b d node join "$(b o node invite 2>/dev/null)" --name d --addr 127.0.0.1:${PORT[o]} >/dev/null && link
until_members a "a b d o " && pass "the creator can invite someone back after they left" || fail "re-invite"
b a node join "$(b c node invite 2>/dev/null)" --name a --addr 127.0.0.1:${PORT[c]} > "$T/x" 2>&1 && fail "joined a second group"
grep -q "leave it first" "$T/x" && pass "joining another group asks you to leave this one first" || fail "not: joining another group asks you to leave this one first"

echo ALL PASSED
