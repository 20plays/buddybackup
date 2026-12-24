#!/usr/bin/env bash
# Several devices managing the same server and computers, and getting back in after a desktop is
# reset: with the 24 words, with a code from another device, or with a code from the server.
# The reset desktop must get its own backups back, and must never overwrite them first.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-dev.XXXXXX)"
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; for p in $PIDS; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
unset DISPLAY WAYLAND_DISPLAY
export BB_NO_OPEN=1 BB_LOCAL=1 BB_NO_SERVICE=1 BB_SETTLE_SECS=2 BB_SCHED_TICK=1 BB_WATCH_QUIET=1 BB_WATCH_GAP=0 BB_ROSTER_SECS=2
SRV=127.0.0.1:47841
wait_for() { for i in $(seq 1 60); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.25; done; return 1; }
# A desktop: its own home folder, `bb run`, and the controller (what the app talks to).
desk() { # name port agent-port
  mkdir -p "$T/$1-home"
  HOME="$T/$1-home" BB_BIND=127.0.0.1:$3 "$BB" --home "$T/$1" run > "$T/$1.log" 2>&1 & PIDS="$PIDS $!"; eval "RUN_$1=$!"
  HOME="$T/$1-home" python3 "$(cd "$(dirname "$0")" && pwd)/api.py" "$BB" --home "$T/$1" --port $2 > "$T/$1.ui" 2>&1 & PIDS="$PIDS $!"; eval "UI_$1=$!"
  wait_for "$T/$1.ui" "http://127" || fail "$1 ui"
  eval "TOK_$1=$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/$1.ui" | head -1) PORT_$1=$2"
}
post() { local t="TOK_$1" p="PORT_$1"; curl -s -H "x-bb-token: ${!t}" -H 'content-type: application/json' -d "$2" "http://127.0.0.1:${!p}/api/do"; }
get() { local t="TOK_$1" p="PORT_$1"; curl -s -H "x-bb-token: ${!t}" "http://127.0.0.1:${!p}/api/overview"; }
text() { python3 -c 'import json,sys; d=json.load(sys.stdin); print(d.get("text") if "text" in d else "ERROR "+d["error"])'; }
# until <desk> <python expression over d (overview) and m (machines by name)>
until_ok() { for i in $(seq 1 60); do get "$1" | python3 -c "import json,sys
d=json.load(sys.stdin); m={x['name']:x for x in d['machines']}
def items(n): return {i['name']: {'await_restore': False, **(i['cfg'] or {}), **i} for i in m[n]['agent']['Status']['items']}
sys.exit(0 if ($2) else 1)" 2>/dev/null && return 0; sleep 0.5; done; get "$1" | python3 -c "import json,sys; d=json.load(sys.stdin); print(json.dumps([[m[\"name\"], m.get(\"error\"), [(i[\"name\"], (i[\"cfg\"] or {}).get(\"await_restore\")) for i in ((m.get(\"agent\") or {}).get(\"Status\") or {}).get(\"items\", [])]] for m in d[\"machines\"]]+[d.get(\"fleet\"), d.get(\"fleet_error\")], indent=1)[:5000])"; return 1; }

echo "== a server, a desktop, and a container"
HOME="$T" BB_PAIR_ADDR=$SRV "$BB" --home "$T/srv" server --name srv > "$T/server.out" 2>&1 || { cat "$T/server.out"; fail "server"; }
WORDS="$(cat "$T/srv/recovery-phrase.txt")"
HOME="$T" BB_PAIR_ADDR=$SRV BB_BIND=$SRV "$BB" --home "$T/srv" run > "$T/srv.log" 2>&1 & PIDS="$PIDS $!"
wait_for "$T/srv.log" "listening on" || fail "server start"
desk old 47842 47843
post old "{\"op\":\"pair\",\"ticket\":\"$(grep -o 'bbpair1-[A-Za-z0-9_-]*' "$T/server.out")\"}" | text | grep -qx srv || fail "pair old"
post old '{"op":"phrase-saved","machine":"srv"}' > /dev/null
CODE="$(post old '{"op":"machine-command","machine":"srv"}' | text | sed -n 's/.*--node \([^ ]*\).*/\1/p')"
KEY="$(python3 -c 'import tomllib,sys; print(tomllib.load(open(sys.argv[1],"rb"))["agent"]["recipient"])' "$T/old/config.toml")"
mkdir -p "$T/ctr-home"; HOME="$T/ctr-home" "$BB" --home "$T/ctr" connect --key "$KEY" --node "$CODE" --addr $SRV > "$T/ctr.out" 2>&1 || { cat "$T/ctr.out"; fail "connect"; }
HOME="$T/ctr-home" BB_BIND=127.0.0.1:47844 "$BB" --home "$T/ctr" run > "$T/ctr.log" 2>&1 & PIDS="$PIDS $!"
wait_for "$T/ctr.log" "listening on" || fail "container start"
post old "{\"op\":\"machine-joined\",\"machine\":\"srv\",\"arg\":\"$CODE\",\"addr\":\"127.0.0.1:47844\"}" | grep -q name || fail "container joined"
CTR="$(get old | python3 -c 'import json,sys; print([m["name"] for m in json.load(sys.stdin)["machines"] if m["name"] not in ("srv","this computer")][0])')"
post old "{\"op\":\"rename-machine\",\"machine\":\"$CTR\",\"name\":\"box\"}" | grep -q "now called box" || fail rename
PW="$T/old-home/Passwords"; mkdir -p "$PW"; printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5the-real-one' > "$PW/main.kdbx"
wait_for "$T/old.log" "listening on" || fail "old agent"
post old "{\"op\":\"add-item\",\"machine\":\"this computer\",\"name\":\"keepass\",\"plugin\":\"keepassxc\",\"path\":\"$PW\",\"every\":\"1d\",\"watch\":true}" | grep -q Added || fail "add"
mkdir -p "$T/old-home/saves"; echo level-9 > "$T/old-home/saves/a.sav"
post old "{\"op\":\"add-item\",\"machine\":\"this computer\",\"name\":\"saves\",\"plugin\":\"files\",\"paths\":[\"$T/old-home/saves\"],\"every\":\"1d\"}" | grep -q Added || fail "add files"
until_ok old 'all(items("this computer")[x]["copy"]["size"] for x in ("keepass","saves"))' || fail "first backups"
pass "set up, with two things backed up from the desktop"

echo "== a second device, added from the first"
C2="$(post old '{"op":"add-device","machine":"srv"}' | text)"; case "$C2" in bbpair1-*) pass "the first device makes a code for another one";; *) fail "add-device: $C2";; esac
desk lap 47845 47846
post lap "{\"op\":\"pair\",\"ticket\":\"$C2\"}" | text | grep -qx srv || fail "pair laptop"
until_ok lap '"info" in m["box"] and "Status" in m["box"]["agent"]' && pass "the laptop learned of the container by itself and may manage it" || fail "laptop can't manage the container"
mkdir -p "$T/boxdata"; echo hi > "$T/boxdata/x"
post lap "{\"op\":\"add-item\",\"machine\":\"box\",\"name\":\"boxfiles\",\"plugin\":\"files\",\"paths\":[\"$T/boxdata\"]}" | grep -q Added && post lap '{"op":"backup","machine":"box","item":"boxfiles"}' | grep -q "Backed up\|Nothing changed" && pass "...and protects something on it" || fail "manage from laptop"
until_ok old 'len(d["fleet"]["devices"]) == 2' && pass "both devices are listed" || fail "device list"

echo "== the desktop is wiped and set up again"
kill "$RUN_old" "$UI_old"; sleep 1; rm -rf "$T/old" "$T/old-home"
desk new 47847 47843
post new '{"op":"pair-words","arg":"abandon abandon abandon"}' | grep -q error && pass "wrong words are refused" || fail "wrong words"
R="$(post new "{\"op\":\"pair-words\",\"arg\":\"$WORDS\",\"addr\":\"$SRV\"}" | text)"; [ "$R" = srv ] && pass "the 24 words alone get the new desktop back in (no code, no other device)" || fail "words: $R"
until_ok new '"box" in m and "Status" in m["box"]["agent"]' && pass "it manages the container again too" || fail "new desktop can't see the container"
until_ok new 'any(r["items"] and "keepass" in r["items"] for r in d["fleet"]["replaceable"])' && pass "it is offered the old desktop's place" || fail "not offered"
OLD="$(get new | python3 -c 'import json,sys; print([r["id"] for r in json.load(sys.stdin)["fleet"]["replaceable"] if "keepass" in r["items"]][0])')"
post new "{\"op\":\"not-replacing\",\"arg\":\"$OLD\"}" >/dev/null
until_ok new 'not any("keepass" in r["items"] for r in d["fleet"]["replaceable"]) and d["not_replacing"] == 1' && pass "saying no stops the offer" || fail "still offered"
post new '{"op":"ask-replacing"}' >/dev/null
until_ok new 'any("keepass" in r["items"] for r in d["fleet"]["replaceable"])' && pass "and it can be asked again" || fail "not offered again"
# An app opened before the restore makes an empty new database in the same place.
mkdir -p "$T/old-home/Passwords"; printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5brand-new-empty' > "$T/old-home/Passwords/main.kdbx"
post new "{\"op\":\"replace\",\"machine\":\"srv\",\"arg\":\"$OLD\"}" | text | grep -q "2 things" && pass "it takes over what the old desktop protected" || fail "replace"
until_ok new 'items("this computer")["keepass"]["await_restore"] and items("this computer")["saves"]["await_restore"]' && pass "nothing backs up until the files are back" || fail "no guard"
post new '{"op":"backup","machine":"this computer","item":"keepass"}' | grep -q "Get your files back first" && pass "...not even when asked, so the good copy can't be overwritten" || fail "guard bypassed"
sleep 4
post new "{\"op\":\"restore\",\"machine\":\"this computer\",\"item\":\"keepass\",\"to\":\"$T/got\"}" | text | grep -q "Saved 1 file" && grep -q the-real-one "$T/got/main.kdbx" && pass "the old database comes back, not the empty one" || fail "restore after reset"
post new "{\"op\":\"restore\",\"machine\":\"this computer\",\"item\":\"keepass\",\"to\":\"$PW\"}" | grep -q "already has a main.kdbx" && grep -q brand-new-empty "$PW/main.kdbx" && pass "a file with the same name is never replaced, and it says so" || fail "replaced a file"
rm "$PW/main.kdbx"; echo hello > "$PW/notes.txt"; chmod 755 "$PW"
post new "{\"op\":\"restore\",\"machine\":\"this computer\",\"item\":\"keepass\",\"to\":\"$PW\"}" | grep -q Saved && until_ok new 'not items("this computer")["keepass"]["await_restore"]' && [ "$(cat "$PW/notes.txt")" = hello ] && [ "$(stat -c %a "$PW")" = 755 ] && pass "restored to its own folder beside other files, it's protected again by itself" || fail "still waiting"
post new '{"op":"restore","machine":"this computer","item":"saves"}' | grep -q Restored && grep -q level-9 "$T/old-home/saves/a.sav" && pass "game saves back where they were" || fail "files restore"
post new '{"op":"backup","machine":"this computer","item":"keepass"}' | grep -qi "backed up\|nothing changed" && pass "and backups carry on under the same name" || fail "backup after"
until_ok new 'not any("keepass" in r["items"] for r in d["fleet"]["replaceable"]) and len(d["fleet"]["devices"]) == 2' && pass "the old desktop is gone from the lists" || fail "ghost left"

echo "== taking a device's access away"
ID="$(get new | python3 -c 'import json,sys; print([x["id"] for x in json.load(sys.stdin)["fleet"]["devices"] if not x["me"]][0])')"
ME="$(get new | python3 -c 'import json,sys; print([x["id"] for x in json.load(sys.stdin)["fleet"]["devices"] if x["me"]][0])')"
post new "{\"op\":\"forget\",\"machine\":\"srv\",\"arg\":\"$ME\"}" | grep -q "error" && pass "a device can't lock itself out" || fail "self removal"
post new "{\"op\":\"forget\",\"machine\":\"srv\",\"arg\":\"$ID\"}" | grep -q '"ok":true' || fail "forget"
until_ok lap '"error" in m["srv"]' && until_ok lap '"error" in m["box"]' && pass "the laptop is refused by the server and by the container" || fail "still in"
until_ok new '"Status" in m["box"]["agent"]' && pass "the others keep working" || fail "collateral"

echo ALL PASSED
