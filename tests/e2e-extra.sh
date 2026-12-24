#!/usr/bin/env bash
# An extra server: it copies everything from the main one, survives the main losing its disk,
# stands in (same ID) when the main stays away or the owner says it's dead, brings back from a
# friend what it hadn't copied yet, and hands back when the main returns, unless kept for good.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
export BB_NO_SERVICE=1
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-extra.XXXXXX)"
trap 'for h in server friend extra bb; do pkill -CONT -f -- "--home $T/$h " 2>/dev/null || true; pkill -f -- "--home $T/$h " 2>/dev/null || true; done; sleep 1; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; for f in "$T"/*.log; do echo "--- $f"; tail -15 "$f"; done >&2; exit 1; }
export BB_NO_OPEN=1 BB_FORCE_DESKTOP=1 BB_LOCAL=1 BB_SETTLE_SECS=2 BB_RELEASE_API=file:///dev/null HOME="$T/home"
export BB_EXTRA_EVERY=2 BB_TAKEOVER_SECS=20
mkdir -p "$HOME/notes" "$T/shome"
MAIN=127.0.0.1:47980 SIDE=127.0.0.1:47981 XSIDE=127.0.0.1:47982 FRI=127.0.0.1:47983 UI=47984
SH="$T/server" F="$T/friend" X="$T/extra" H="$T/bb"
until_ok() { for _ in $(seq 1 "$1"); do eval "$2" >/dev/null 2>&1 && return 0; sleep 0.5; done; return 1; }
srv() { HOME="$T/shome" "$BB" --home "$SH" "$@"; }
start_main() { HOME="$T/shome" BB_BIND=$MAIN BB_SIDE_BIND=$SIDE BB_SIDE_ADDR=$SIDE "$BB" --home "$SH" run >> "$T/s.log" 2>&1 & S=$!; }
stop_main() { kill $S; while kill -0 $S 2>/dev/null; do sleep 0.2; done; }

echo "== a server, a friend's server and a desktop"
HOME="$T/shome" BB_PAIR_ADDR=$MAIN "$BB" --home "$SH" server --name srv > "$T/server.out" 2>&1 || { cat "$T/server.out"; fail "server"; }
CODE="$(grep -o 'bbpair1-[A-Za-z0-9_-]*' "$T/server.out")"
start_main
HOME="$T/shome" BB_PAIR_ADDR=$FRI "$BB" --home "$F" server --name fri > "$T/friend.out" 2>&1 || fail "friend's server"
HOME="$T/shome" BB_BIND=$FRI "$BB" --home "$F" run > "$T/f.log" 2>&1 &
until_ok 30 "grep -q 'listening on' '$T/s.log' && grep -q 'listening on' '$T/f.log'" || fail "servers start"
"$BB" --home "$H" setup > "$T/setup.out" 2>&1 || fail "setup"
"$BB" --home "$H" run > "$T/run.log" 2>&1 &
python3 "$(cd "$(dirname "$0")" && pwd)/api.py" "$BB" --home "$H" --port $UI > "$T/ui.log" 2>&1 &
until_ok 30 "grep -q 'http://127' '$T/ui.log'" || fail "page"
TOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/ui.log" | head -1)"
post() { curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d "$1" http://127.0.0.1:$UI/api/do; }
op() { post "{\"machine\":\"this computer\",$1}"; }
post "{\"op\":\"pair\",\"ticket\":\"$CODE\"}" | grep -q '"text":"srv"' || fail "pair"
echo "first note" > "$HOME/notes/a.txt"
op "\"op\":\"add-item\",\"name\":\"notes\",\"plugin\":\"files\",\"paths\":[\"$HOME/notes\"],\"every\":\"6h\"" | grep -q Added || fail "add notes"
sleep 3
op '"op":"backup","item":"notes"' | grep -q "Backed up\|Nothing changed" || fail "first backup"
INV="$(srv node invite 2>/dev/null)"
HOME="$T/shome" "$BB" --home "$F" node join "$INV" --name fri --addr $MAIN >/dev/null || fail "friend joins"
srv node member-addr fri $FRI >/dev/null
called() { tr -d '\n ' < "$F/group.json" | command grep -q "\"name\":\"$1\""; }
post '{"op":"rename-machine","machine":"srv","name":"attic"}' | grep -q "for your friends too" || fail "rename"
until_ok 40 "called attic" && pass "a friend sees the server's new name" || fail "the friend still has the old name"
post '{"op":"rename-machine","machine":"attic","name":"srv"}' >/dev/null
until_ok 40 "called srv" && pass "and when it changes back" || fail "name not changed back"

KEY="$(ls "$SH/store/own" | command grep -E '^[0-9a-f]{32}$' | head -20 | while read k; do [ -f "$SH/store/own/$k/current.json" ] && echo "$k"; done)"
ITEM="$(python3 -c 'import json,sys; n=json.load(open(sys.argv[1])); print([k for k,v in n.items() if v=="notes"][0])' "$SH/store/own/names.json")"
sha() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["sha256"])' "$1/own/$ITEM/current.json" 2>/dev/null; }
FSHA() { python3 -c 'import json,glob,sys; print(json.load(open(glob.glob(sys.argv[1]+"/store/replicas/*/'"$ITEM"'/current.json")[0]))["sha256"])' "$F" 2>/dev/null; }

echo "== adding an extra server"
XC="$(post '{"op":"extra-code","machine":"srv"}' | command grep -o 'bbext1-[A-Za-z0-9_-]*')"
[ -n "$XC" ] && pass "the app can make the command" || fail "no code"
BB_SIDE_BIND=$XSIDE BB_SIDE_ADDR=$XSIDE HOME="$T/shome" "$BB" --home "$X" extra --code "$XC" --name spare | grep -q "extra server for srv" && pass "joins with a code" || fail "join"
BB_SIDE_BIND=127.0.0.1:47985 HOME="$T/shome" "$BB" --home "$T/thief" extra --code "$XC" --name thief >/dev/null 2>&1 && fail "code reused" || pass "the code works once"
BB_BIND=$MAIN BB_SIDE_BIND=$XSIDE BB_SIDE_ADDR=$XSIDE HOME="$T/shome" "$BB" --home "$X" run > "$T/x.log" 2>&1 &
XS=$!
until_ok 60 '[ -n "$(sha $X/store)" ] && [ "$(sha $X/store)" = "$(sha $SH/store)" ]' && pass "it copies the backups" || fail "no copy"
until_ok 20 "[ -f '$X/controllers.json' ] && [ -f '$X/group.json' ] && cmp -s '$X/identity.txt' '$SH/identity.txt'" && pass "and the records and key it needs to stand in" || fail "records"
op '"op":"backup","item":"notes"' >/dev/null
grep -q '"fri"' "$SH/group.json" && ! grep -q spare "$SH/group.json" && pass "it is not counted as a friend" || fail "in the group"
until_ok 20 "curl -s -H 'x-bb-token: $TOK' http://127.0.0.1:$UI/api/overview | grep -q '\"name\":\"spare\"'" && pass "the app lists it" || fail "not listed"

echo "== one damaged copy on the main"
echo "other" > "$HOME/other.txt"
op "\"op\":\"add-item\",\"name\":\"other\",\"plugin\":\"files\",\"paths\":[\"$HOME/other.txt\"],\"every\":\"6h\"" | grep -q Added || fail "add other"
sleep 3; op '"op":"backup","item":"other"' >/dev/null
OTHER="$(python3 -c 'import json,sys; print([k for k,v in json.load(open(sys.argv[1])).items() if v=="other"][0])' "$SH/store/own/names.json")"
until_ok 40 "[ -f '$X/store/own/$OTHER/current.json' ]" || fail "other not copied"
BLOB="$(find "$SH/store/own/$ITEM" -name 'current*' ! -name '*.json' | head -1)"
kill -STOP $XS
echo "a second note" > "$HOME/notes/b.txt"; sleep 3; op '"op":"backup","item":"notes"' >/dev/null
echo "other, changed" > "$HOME/other.txt"; sleep 3; op '"op":"backup","item":"other"' >/dev/null
BLOB="$(find "$SH/store/own/$ITEM" -name 'current*' ! -name '*.json' | head -1)"
cp "$BLOB" "$T/good-blob"; echo damaged > "$BLOB"
OS="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["sha256"])' "$SH/store/own/$OTHER/current.json")"
kill -CONT $XS
until_ok 60 "grep -q '$OS' '$X/store/own/$OTHER/current.json'" && pass "the others are still copied" || fail "one bad copy stopped everything"
until_ok 40 "curl -s -H 'x-bb-token: $TOK' http://127.0.0.1:$UI/api/overview | grep -q \"couldn't copy everything\"" && pass "and the app says which couldn't be" || fail "silent"
sleep 25
grep -q '"extra"' "$X/config.toml" && pass "a main that answers is never taken over" || fail "took over a live main"
cp "$T/good-blob" "$BLOB"
until_ok 60 '[ "$(sha $X/store)" = "$(sha $SH/store)" ]' || fail "not copied after repair"

echo "== the main server loses its disk"
op '"op":"pin","item":"notes","node":"srv"' | grep -qi "frozen" || fail "pin"
until_ok 60 "[ -f '$X/store/own/$ITEM/pinned.json' ]" || fail "the safety copy wasn't copied"
BEFORE="$(sha $SH/store)"
stop_main; rm -rf "$SH/store/own"; start_main
until_ok 80 '[ "$(sha $SH/store)" = "$BEFORE" ]' && [ "$(sha $X/store)" = "$BEFORE" ] && pass "the extra keeps its copy and gives it back" || fail "refill"
sleep 6
[ -f "$SH/store/own/$ITEM/pinned.json" ] && [ -f "$X/store/own/$ITEM/pinned.json" ] && pass "the safety copy survives on both" || fail "safety copy lost"

echo "== the main dies just after a backup the extra hasn't copied"
sleep 4
kill -STOP $XS
echo "written just before the server died" > "$HOME/notes/late.txt"; sleep 3
R="$(op '"op":"backup","item":"notes"')"; echo "$R" | grep -q "Backed up" || { echo "$R"; fail "late backup"; }
LATE="$(sha $SH/store)"
until_ok 60 '[ "$(FSHA)" = "$LATE" ]' || fail "the friend never got the late copy"
stop_main
kill -CONT $XS
[ "$(sha $X/store)" != "$LATE" ] || fail "the extra had the late copy already; the test proves nothing"
until_ok 300 "grep -q 'running roles: node' '$T/x.log'" && pass "the extra takes over" || fail "no takeover"
[ "$(cat "$X/secret.key")" = "$(cat "$SH/secret.key")" ] && pass "under the same ID" || fail "other ID"
until_ok 60 '[ "$(sha $X/store)" = "$LATE" ]' && pass "and gets the late copy back from the friend" || fail "late copy lost"
echo "written after the takeover" > "$HOME/notes/after.txt"; sleep 3
until_ok 20 "op '\"op\":\"backup\",\"item\":\"notes\"' | grep -q 'Backed up'" && pass "the desktop backs up to it without changing anything" || fail "backup after takeover"
op "\"op\":\"restore\",\"item\":\"notes\",\"node\":\"srv\",\"to\":\"$T/out\"" | grep -qi saved || fail "restore"
[ -f "$T/out$HOME/notes/late.txt" ] && [ -f "$T/out$HOME/notes/after.txt" ] && pass "and everything restores" || fail "files missing"
until_ok 80 '[ "$(FSHA)" = "$(sha $X/store)" ]' && pass "the friend accepts the new server's copies" || fail "friend"

is_node() { tr -d '\n ' < "$1/config.toml" | command grep -Eq 'roles=\["node"(,"agent")?,?\]'; }
is_extra() { tr -d '\n ' < "$1/config.toml" | command grep -q 'roles=\["extra"\]'; }

echo "== the old main comes back"
# Something removed while the stand-in served must stay removed.
R="$(op '"op":"unpin","item":"notes","node":"srv"')"; echo "$R" | grep -qi "unpinned\|removed\|\"ok\":true" || { echo "$R"; fail "unpin on the stand-in"; }
echo "written while it was away" > "$HOME/notes/away.txt"; sleep 3
until_ok 20 "op '\"op\":\"backup\",\"item\":\"notes\"' | grep -q 'Backed up'" || fail "backup to the stand-in"
NOW="$(sha $X/store)"
: > "$T/s.log"; start_main
until_ok 200 "is_extra '$X'" && pass "the stand-in steps back" || fail "stand-in still serving"
is_node "$SH" && pass "the old main is the main again" || fail "main lost its job"
until_ok 20 "tr -d '\n ' < '$SH/config.toml' | grep -Eq 'roles=\\[[^]]*agent'" && pass "and can still protect things of its own" || fail "server lost its agent"
until_ok 60 '[ "$(sha $SH/store)" = "$NOW" ]' && pass "with what happened while it was away" || fail "missed the newer copy"
[ ! -e "$SH/store/own/$ITEM/pinned.json" ] && pass "and what was removed stays removed" || fail "removed safety copy came back"
until_ok 40 "[ ! -e '$X/secret.key' ] && [ ! -e '$X/store/own/$ITEM/pinned.json' ]" && pass "the extra lets go of the shared ID and follows" || fail "extra did not follow"
XS="$(pgrep -f -- "--home $X run" | head -1)"
echo "== time the extra was off says nothing about the main"
kill $XS; while kill -0 $XS 2>/dev/null; do sleep 0.2; done
stop_main; sleep 25
BB_BIND=$MAIN BB_SIDE_BIND=$XSIDE BB_SIDE_ADDR=$XSIDE HOME="$T/shome" "$BB" --home "$X" run >> "$T/x.log" 2>&1 &
XS=$!
sleep 10
is_extra "$X" && pass "it waits before stepping in" || fail "took over the moment it started"
until_ok 300 "is_node '$X'" && pass "and steps in once it has waited itself" || fail "no takeover"
# (Both use one port on this machine, so the stand-in must have it before the main starts.)
sleep 30
start_main; until_ok 200 "is_extra '$X'" || fail "no hand back"
sleep 8

echo "== the owner knows the main is dead"
# An automatic takeover is an hour away from here on: only asking can do it.
XS="$(pgrep -f -- "--home $X run" | head -1)"; kill $XS; while kill -0 $XS 2>/dev/null; do sleep 0.2; done
BB_TAKEOVER_SECS=3600 BB_BIND=$MAIN BB_SIDE_BIND=$XSIDE BB_SIDE_ADDR=$XSIDE HOME="$T/shome" "$BB" --home "$X" run >> "$T/x.log" 2>&1 &
sleep 5
XID="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["peers"][0]["id"])' "$SH/extra.json")"
stop_main
until_ok 80 "curl -s -H 'x-bb-token: $TOK' http://127.0.0.1:$UI/api/overview | grep -q '\"standby\":\[{'" && pass "the app offers to take over now" || fail "no offer"
R="$(post "{\"op\":\"extra-take-over\",\"arg\":\"$XID\"}")"
echo "$R" | grep -q "is taking over" && until_ok 180 "is_node '$X'" && pass "and the extra does, without the wait" || { echo "$R"; fail "take over now"; }
grep -q '"for_good": false' "$X/extra.json" || fail "should be a stand-in"

echo "== the owner keeps the stand-in for good"
sleep 30
HOME="$T/shome" "$BB" --home "$X" extra --keep | grep -q "main server now" || fail "keep"
: > "$T/s.log"; start_main
until_ok 200 "is_extra '$SH'" && pass "then the old main becomes the extra" || fail "did not step down"
[ ! -e "$SH/secret.key" ] && is_node "$X" && pass "and lets go of the shared ID" || fail "both serving"
until_ok 60 '[ "$(sha $SH/store)" = "$(sha $X/store)" ]' && pass "and follows the new main" || fail "not following"
echo "== a main rebuilt from the words doesn't know the old extra"
XPID() { pgrep -f -- "--home $X run" | head -1; }
start_x() { BB_BIND=$MAIN BB_SIDE_BIND=$XSIDE BB_SIDE_ADDR=$XSIDE HOME="$T/shome" "$BB" --home "$X" run >> "$T/x.log" 2>&1 & }
stop_x() { local p; p="$(XPID)"; kill "$p"; while kill -0 "$p" 2>/dev/null; do sleep 0.2; done; }
cp "$X/extra.json" "$T/extra.keep"; cp "$X/side.key" "$T/side.keep"
stop_x; rm "$X/extra.json" "$X/side.key"; start_x
until_ok 300 "grep -q '\"orphaned\": true' '$SH/extra.json'" && pass "the old extra sees there is a main it can't copy from" || fail "not noticed"
stop_x; sleep 90
is_extra "$SH" && pass "and doesn't take over by itself even when that one goes away" || fail "two mains"
cp "$T/extra.keep" "$X/extra.json"; cp "$T/side.keep" "$X/side.key"; start_x
until_ok 200 "grep -q '\"orphaned\": false' '$SH/extra.json'" || fail "not cleared"
echo "== a removed extra stays out of the way"
XID="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["peers"][0]["id"])' "$X/extra.json")"
HOME="$T/shome" "$BB" --home "$X" node extra-remove "$XID" >/dev/null || fail "remove"
until_ok 60 "grep -q '\"dropped\": true' '$SH/extra.json'" && pass "it is told it was removed" || fail "not told"
pkill -f -- "--home $X run"; sleep 25
grep -q '"extra"' "$SH/config.toml" && pass "and never takes over" || fail "a removed extra took over"
echo ALL PASSED
