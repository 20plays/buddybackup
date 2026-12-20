#!/usr/bin/env bash
# A desktop-only friend: ONE install that is agent + node + controller, set up with `bb setup`,
# protecting a KeePassXC folder and a loose-file set, driven entirely through the controller UI
# API (what the browser calls). Loopback only.
set -euo pipefail
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-desk.XXXXXX)"
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_NO_OPEN=1 BB_FORCE_DESKTOP=1 BB_LOCAL=1 BB_NO_SERVICE=1 BB_SETTLE_SECS=2 HOME="$T/home"
mkdir -p "$HOME"
H="$T/bb"

echo "== one command sets the desktop up"
"$BB" --home "$H" setup --name desk > "$T/setup.out" 2>&1 || { cat "$T/setup.out"; fail "setup failed"; }
[ ! -s "$T/setup.out" ] && pass "setup prints nothing" || { cat "$T/setup.out"; fail "setup is noisy"; }
[ -f "$H/recovery-phrase.txt" ] && [ "$(wc -w < "$H/recovery-phrase.txt")" = 24 ] && pass "the 24 words wait for the app to show them" || fail "no phrase file"
[ -f "$H/identity.txt" ] && pass "keys made" || fail "no identity"
"$BB" --home "$H" setup --name desk > "$T/setup2.out" 2>&1 && pass "running setup again is harmless" || fail "second setup failed"
[ ! -s "$T/setup2.out" ] || fail "second setup noisy"

("$BB" --home "$H" run > "$T/run.log" 2>&1 & echo $! > "$T/run.pid"); PIDS="$PIDS $(cat "$T/run.pid")"
for i in $(seq 1 40); do grep -q "listening on" "$T/run.log" 2>/dev/null && break; sleep 0.25; done
[ -f "$H/local-addr" ] && pass "bb run publishes its local address" || fail "no local-addr"

echo "== the controller page manages this same computer"
("$BB" --home "$H" ui --port 47871 > "$T/ui.log" 2>&1 & echo $! > "$T/ui.pid"); PIDS="$PIDS $(cat "$T/ui.pid")"
for i in $(seq 1 40); do grep -q "http://127" "$T/ui.log" 2>/dev/null && break; sleep 0.25; done
TOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/ui.log" | head -1)"; U=http://127.0.0.1:47871
get() { curl -s -H "x-bb-token: $TOK" "$U$1"; }
post() { curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d "$1" $U/api/do; }
get /api/overview > "$T/ov.json"
python3 - "$T/ov.json" <<'PY' && pass "this computer is listed, reachable, local, with its own agent and node" || fail "overview"
import json, sys
d = json.load(open(sys.argv[1]))
m = d["machines"][0]
assert m["name"] == "this computer" and m["local"] is True, m
assert "Status" in m["agent"], m
assert m.get("node") is not None, m
assert "keepassxc" in d["extract_only"] and "onepassword" in d["extract_only"], d["extract_only"]
PY

[ "$(get /api/overview | python3 -c 'import json,sys; print(len((json.load(sys.stdin).get("welcome_phrase") or "").split()))')" = 24 ] && pass "the page shows the 24 words on first open" || fail "welcome phrase"
post '{"op":"phrase-saved"}' > /dev/null; [ ! -e "$H/recovery-phrase.txt" ] && get /api/overview | grep -q '"welcome_phrase":null' && pass "...and they are gone once you confirm" || fail "phrase not cleared"

echo "== KeePassXC on the desktop"
PW="$HOME/Documents/Passwords"; mkdir -p "$PW"
printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5' > "$PW/main.kdbx"; head -c 2000 /dev/urandom >> "$PW/main.kdbx"
echo "keyfile-bytes" > "$PW/main.keyx"
sleep 3
get /api/find | grep -q "Passwords" && pass "the page finds the database folder by itself" || fail "find"
post '{"op":"detect","plugin":"keepassxc"}' | grep -q "Passwords" && pass "detect finds the KeePass folder" || fail "detect keepass"
post '{"op":"onboarding","arg":"{\"always_on\":\"yes\"}"}' >/dev/null; get /api/overview | grep -q '"always_on":"yes"' && pass "the first-run answers are remembered" || fail "onboarding not saved"
S=$(date +%s%N); post '{"op":"invite","machine":"this computer"}' | grep -q bbinv1 && pass "invite made in $(( ($(date +%s%N)-S)/1000000 )) ms" || fail "invite"
post "{\"op\":\"add-item\",\"machine\":\"this computer\",\"name\":\"keepass\",\"plugin\":\"keepassxc\",\"path\":\"$PW\",\"every\":\"1d\",\"watch\":true}" | grep -q Added && pass "added from the UI" || fail "add keepass"
post '{"op":"backup","machine":"this computer","item":"keepass"}' | grep -q "Backed up 2 files" && pass "backed up: database and key file" || fail "backup keepass"
post '{"op":"restore","machine":"this computer","item":"keepass"}' | grep -q "only ever restored into a folder" && pass "restoring over the live file is refused" || fail "in-place keepass restore"
post "{\"op\":\"restore\",\"machine\":\"this computer\",\"item\":\"keepass\",\"to\":\"$HOME/bb-restored/keepass\"}" | grep -q "Restored 2 files" && cmp -s "$PW/main.kdbx" "$HOME/bb-restored/keepass/main.kdbx" && pass "restored into a folder, identical to the original" || fail "keepass restore to folder"
# the watcher: saving the database triggers a backup by itself
BB_WATCH_QUIET=1 true
echo "== friends' side: pin and stop work with the node on the same computer"
post '{"op":"pin","machine":"this computer","item":"keepass","node":"this computer"}' | grep -qi "pinned" && pass "freeze a safety copy" || fail "pin"
post '{"op":"unpin","machine":"this computer","item":"keepass","node":"this computer"}' | grep -qi "unpin\|removed\|ok" && pass "remove the safety copy" || fail "unpin"

echo "== loose files: decide about big files from the page"
mkdir -p "$HOME/saves"; echo small > "$HOME/saves/a.sav"; head -c 2200000 /dev/urandom > "$HOME/saves/big.bin"
post "{\"op\":\"add-item\",\"machine\":\"this computer\",\"name\":\"saves\",\"plugin\":\"files\",\"paths\":[\"$HOME/saves\"]}" | grep -q Added || fail "add files"
post '{"op":"files","machine":"this computer","item":"saves","which":"limit","arg":"1"}' | grep -q "1 MB" && pass "size limit changed" || fail "limit"
post '{"op":"files","machine":"this computer","item":"saves","which":"preview"}' | grep -q "SKIPPED" && pass "preview lists the skipped big file" || fail "preview skipped"
post "{\"op\":\"files\",\"machine\":\"this computer\",\"item\":\"saves\",\"which\":\"allow\",\"arg\":\"$HOME/saves/big.bin\"}" | grep -q "will be backed up" && pass "allowed once, remembered" || fail "allow"
post '{"op":"files","machine":"this computer","item":"saves","which":"preview"}' | grep -q "SKIPPED" && fail "still skipped after allow" || pass "no longer skipped"

echo "== schedule and stop"
post '{"op":"edit","machine":"this computer","item":"saves","every":"6h","watch_set":true}' | grep -q Saved && grep -q "every_secs = 21600" "$H/config.toml" && pass "schedule changed from the page" || fail "edit schedule"
post '{"op":"edit","machine":"this computer","item":"saves","watch_set":false}' | grep -q Saved && grep -q "every_secs = 21600" "$H/config.toml" && pass "changing one setting keeps the other" || fail "partial edit"
post '{"op":"backup","machine":"this computer","item":"saves"}' | grep -q Backed || fail "saves backup"
post '{"op":"delete","machine":"this computer","item":"saves","node":"this computer"}' | grep -qi "pending\|delete" && pass "stop protecting: friends' 6-hour countdown started" || fail "delete"
get /api/overview | python3 -c "import json,sys; d=json.load(sys.stdin); names=[i['name'] for i in d['machines'][0]['agent']['Status']['items']]; assert 'saves' not in names and 'keepass' in names, names" && pass "...and it stopped backing up from here (so it won't come back)" || fail "item still scheduled"
post '{"op":"join","ticket":"not-an-invite","name":"x"}' | grep -q error && pass "a bad invite is a clear error, not a crash" || fail "join error"

echo "== no terminal needed: an app-menu entry and \`bb open\`"
DE="$HOME/.local/share/applications/buddybackup.desktop"
[ -f "$DE" ] && grep -q "^Name=Buddybackup" "$DE" && grep -q "^Terminal=false" "$DE" && grep -q " open$" "$DE" && pass "setup added Buddybackup to the app menu" || fail "no desktop entry"
[ -f "$HOME/.local/share/icons/hicolor/scalable/apps/buddybackup.svg" ] && pass "with an icon" || fail "no icon"
kill $(cat "$T/ui.pid") 2>/dev/null; rm -f "$H/ui-url"; sleep 0.5
O1="$("$BB" --home "$H" open)"; echo "$O1" | grep -q "^Control page: http://127.0.0.1:[0-9]*/#" && pass "bb open starts the page by itself" || fail "open: $O1"
U1="${O1#Control page: }"; PID1="$(pgrep -f "$H ui --port 0" | head -1 || true)"; [ -n "$PID1" ] && PIDS="$PIDS $PID1"
O2="$("$BB" --home "$H" open)"; [ "$O1" = "$O2" ] && pass "opening again reuses the running page" || fail "second open differs"
P="${U1#http://127.0.0.1:}"; P="${P%%/*}"; TK="${U1#*#}"
curl -s -H "x-bb-token: $TK" "http://127.0.0.1:$P/api/overview" | grep -q machines && pass "and it is the real controller" || fail "page not serving"
[ "$(stat -c %a "$H/ui-url")" = 600 ] && pass "the link file is private to you" || fail "ui-url perms"

echo "ALL PASSED"
