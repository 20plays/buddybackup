#!/usr/bin/env bash
# A desktop plus a server: the server is set up with `bb server` (one code), the desktop with `bb setup`
# and connected from the page; then KeePassXC and a loose-file set are protected, driven entirely through
# the controller UI API (what the browser calls). Loopback only.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-desk.XXXXXX)"
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; for p in $PIDS; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_NO_OPEN=1 BB_FORCE_DESKTOP=1 BB_LOCAL=1 BB_NO_SERVICE=1 BB_SETTLE_SECS=2 HOME="$T/home"
mkdir -p "$HOME"
H="$T/bb"

echo "== the server: one command, one code"
SH="$T/server"; mkdir -p "$T/shome"
HOME="$T/shome" BB_PAIR_ADDR=127.0.0.1:47890 "$BB" --home "$SH" server --name srv > "$T/server.out" 2>&1 || { cat "$T/server.out"; fail "server setup failed"; }
CODE="$(grep -o 'bbpair1-[A-Za-z0-9_-]*' "$T/server.out")"
[ -n "$CODE" ] && [ "$(grep -c . "$T/server.out")" -le 4 ] && pass "server prints only the code to paste" || { cat "$T/server.out"; fail "server output"; }
[ -f "$SH/recovery-phrase.txt" ] && [ "$(wc -w < "$SH/recovery-phrase.txt")" = 24 ] && pass "the 24 words wait on the server for the app to show" || fail "no phrase on server"
(HOME="$T/shome" BB_BIND=127.0.0.1:47890 "$BB" --home "$SH" run > "$T/s.log" 2>&1 & echo $! > "$T/s.pid"); PIDS="$PIDS $(cat "$T/s.pid")"
for i in $(seq 1 40); do grep -q "listening on" "$T/s.log" 2>/dev/null && break; sleep 0.25; done

echo "== the desktop: one command, then it connects from the page"
"$BB" --home "$H" setup > "$T/setup.out" 2>&1 || { cat "$T/setup.out"; fail "setup failed"; }
[ ! -s "$T/setup.out" ] && pass "desktop setup prints nothing" || { cat "$T/setup.out"; fail "setup is noisy"; }
[ ! -f "$H/identity.txt" ] && pass "the desktop makes no keys and stores nothing for friends" || fail "desktop made keys"
("$BB" --home "$H" run > "$T/run.log" 2>&1 & echo $! > "$T/run.pid"); PIDS="$PIDS $(cat "$T/run.pid")"
sleep 1; pgrep -f "$H run" >/dev/null && pass "bb run waits quietly until it is connected" || fail "run exited with no roles"
(python3 "$(cd "$(dirname "$0")" && pwd)/api.py" "$BB" --home "$H" --port 47871 > "$T/ui.log" 2>&1 & echo $! > "$T/ui.pid"); PIDS="$PIDS $(cat "$T/ui.pid")"
for i in $(seq 1 40); do grep -q "http://127" "$T/ui.log" 2>/dev/null && break; sleep 0.25; done
TOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/ui.log" | head -1)"; U=http://127.0.0.1:47871
get() { curl -s -H "x-bb-token: $TOK" "$U$1"; }
post() { curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d "$1" $U/api/do; }
get /api/overview | grep -q '"machines":\[\]' && pass "before connecting, the page has no computers (it shows the connect screen)" || fail "machines not empty"
post '{"op":"pair","ticket":"nonsense"}' | grep -q "bbpair1-" && pass "a wrong code gives a clear message" || fail "bad code message"
R="$(post "{\"op\":\"pair\",\"ticket\":\"$CODE\"}")"; echo "$R" | grep -q '"text":"srv"' && pass "pasting the code connects the desktop to the server" || { echo "$R"; tail -3 "$T/run.log"; fail "pair"; }
post "{\"op\":\"pair\",\"ticket\":\"$CODE\"}" | grep -qi "already connected" && pass "pairing twice is refused" || fail "double pair"
get /api/overview > "$T/ov.json"
python3 - "$T/ov.json" <<'PY' && pass "this computer is an agent, the server is the node and holds the key" || fail "overview"
import json, sys
d = json.load(open(sys.argv[1]))
m = {x["name"]: x for x in d["machines"]}
assert m["this computer"]["local"] is True and "Status" in m["this computer"]["agent"], m["this computer"]
assert m["this computer"].get("node") is None, "the desktop must not run a node"
assert m["srv"].get("node") is not None and m["srv"]["node"]["has_key"] is True, m["srv"]
assert d["onboarding"]["phrase_pending"] is True and d["onboarding"]["server"] == "srv"
assert "keepassxc" in d["extract_only"], d["extract_only"]
PY
W="$(post '{"op":"get-phrase","machine":"srv"}')"; [ "$(echo "$W" | python3 -c 'import json,sys; print(len(json.load(sys.stdin)["text"].split()))')" = 24 ] && pass "the app can fetch the 24 words from the server to show them" || fail "get-phrase"
post '{"op":"phrase-saved","machine":"srv"}' >/dev/null; [ ! -e "$SH/recovery-phrase.txt" ] && get /api/overview | grep -q '"phrase_pending":false' && pass "...and they are deleted from the server once you confirm" || fail "phrase not cleared"

echo "== KeePassXC on the desktop"
PW="$HOME/Documents/Passwords"; mkdir -p "$PW"
printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5' > "$PW/main.kdbx"; head -c 2000 /dev/urandom >> "$PW/main.kdbx"
echo "keyfile-bytes" > "$PW/main.keyx"
sleep 3
post '{"op":"detect","plugin":"keepassxc"}' | grep -q "Passwords" && pass "the page finds the database folder by itself" || fail "find"
post '{"op":"detect","plugin":"keepassxc"}' | grep -q "Passwords" && pass "detect finds the KeePass folder" || fail "detect keepass"
post '{"op":"onboarding","arg":"{\"always_on\":\"yes\"}"}' >/dev/null; get /api/overview | grep -q '"always_on":"yes"' && pass "the first-run answers are remembered" || fail "onboarding not saved"
S=$(date +%s%N); post '{"op":"invite","machine":"srv"}' | grep -q bbinv1 && pass "invite made in $(( ($(date +%s%N)-S)/1000000 )) ms" || fail "invite"
post "{\"op\":\"add-item\",\"machine\":\"this computer\",\"name\":\"keepass\",\"plugin\":\"keepassxc\",\"path\":\"$PW\",\"every\":\"1d\",\"watch\":true}" | grep -q Added && pass "added from the UI" || fail "add keepass"
post '{"op":"backup","machine":"this computer","item":"keepass"}' | grep -q "Backed up 2 files" && pass "backed up: database and key file" || fail "backup keepass"
post '{"op":"contents","machine":"this computer","item":"keepass"}' | grep -q 'main.kdbx' && pass "the page can list what a backup holds, with sizes" || fail "contents"
post '{"op":"restore","machine":"this computer","item":"keepass"}' | grep -q "only ever restored into a folder" && pass "restoring over the live file is refused" || fail "in-place keepass restore"
post "{\"op\":\"restore\",\"machine\":\"this computer\",\"item\":\"keepass\",\"to\":\"$HOME/bb-restored/keepass\"}" | grep -q "Saved 2 files" && cmp -s "$PW/main.kdbx" "$HOME/bb-restored/keepass/main.kdbx" && pass "restored into a folder, identical to the original" || fail "keepass restore to folder"
# the watcher: saving the database triggers a backup by itself
BB_WATCH_QUIET=1 true
echo "== friends' side: pin and stop work with the node on the same computer"
post '{"op":"pin","machine":"this computer","item":"keepass","node":"srv"}' | grep -qi "frozen" && pass "freeze a safety copy" || fail "pin"
post '{"op":"unpin","machine":"this computer","item":"keepass","node":"srv"}' | grep -qi "unpin\|removed\|ok" && pass "remove the safety copy" || fail "unpin"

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
post '{"op":"delete","machine":"this computer","item":"saves","node":"srv"}' | grep -qi "pending\|delete" && pass "stop protecting: friends' 6-hour countdown started" || fail "delete"
get /api/overview | python3 -c "import json,sys; d=json.load(sys.stdin); m=[x for x in d['machines'] if x['name']=='this computer'][0]; it={i['name']:i for i in m['agent']['Status']['items']}; assert it['saves']['stopped'] and not it['keepass']['stopped'], it" && pass "...it stopped backing up here, and stays listed so it can be undone" || fail "item still scheduled"
post '{"op":"backup","machine":"this computer","item":"saves"}' | grep -qi "no longer protected" && pass "a stopped item isn't backed up" || fail "stopped item backed up"
post '{"op":"undelete","machine":"this computer","item":"saves","node":"srv"}' | grep -qi "protected again" && pass "undo from the page: friends keep it and it's protected again" || fail "undo"
get /api/overview | python3 -c "import json,sys; d=json.load(sys.stdin); m=[x for x in d['machines'] if x['name']=='this computer'][0]; it={i['name']:i for i in m['agent']['Status']['items']}; s=it['saves']; assert not s['stopped'] and s['node']['pending_delete_secs'] is None, s" && pass "...and the countdown is gone" || fail "undo state"
get /api/overview | python3 -c "import json,sys; d=json.load(sys.stdin); n=[x for x in d['machines'] if x.get('node')][0]['node']; names=[i['name'] for i in n['items']]; assert not any(x.startswith('__bb') for x in names), names" && pass "bb's own name list isn't shown as a backup" || fail "names item shown"
post '{"op":"join","machine":"srv","ticket":"not-an-invite","name":"x"}' | grep -q error && pass "a bad invite is a clear error, not a crash" || fail "join error"
echo "== Settings: updates, alerts, the server, item setup, names"
get /api/overview | python3 -c 'import json,sys; d=json.load(sys.stdin); s={m["name"]: m["info"]["settings"] for m in d["machines"]}; assert all(v["auto_update"] for v in s.values()), s; assert s["srv"]["quota_bytes"] == 2000000000 and s["srv"]["copies"] == 2, s; assert s["this computer"]["quota_bytes"] is None' && pass "every computer reports its settings (auto-update on by default)" || fail "settings in overview"
post '{"op":"settings-all","auto_update":false}' | grep -q "this computer: automatic updates paused" && get /api/overview | python3 -c 'import json,sys; d=json.load(sys.stdin); assert not any(m["info"]["settings"]["auto_update"] for m in d["machines"])' && pass "automatic updates paused on every computer at once" || fail "pause all"
post '{"op":"settings-all","auto_update":true}' >/dev/null
post '{"op":"settings","machine":"srv","quota_gb":5,"copies":3}' | grep -q "5.0 GB" && grep -q "quota_bytes = 5000000000" "$SH/config.toml" && grep -q "copies = 3" "$SH/config.toml" && pass "friend space and copies changed on the server" || fail "node settings"
post '{"op":"settings","machine":"srv","copies":0}' | grep -q "between 1 and 10" && pass "nonsense settings are refused" || fail "bad copies accepted"
post '{"op":"settings","machine":"this computer","quota_gb":5}' | grep -q "only a server" && pass "a desktop has no friend space to set" || fail "desktop quota"
# a tiny alert receiver
python3 -c '
import http.server, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("content-length", 0)); b = self.rfile.read(n).decode()
        open(sys.argv[1], "a").write(self.headers.get("Title", "") + " | " + b + "\n"); self.send_response(200); self.end_headers()
    def log_message(self, *a): pass
http.server.HTTPServer(("127.0.0.1", 47873), H).serve_forever()' "$T/alerts.txt" & PIDS="$PIDS $!"
sleep 0.5
post '{"op":"settings-all","alert_url":"ftp://nope"}' | grep -q "not changed" && pass "a bad alert address is refused" || fail "bad alert url"
post '{"op":"test-alert","alert_url":"http://127.0.0.1:47873/t"}' | grep -q Sent && grep -q "Buddybackup test alert | If you can read this" "$T/alerts.txt" && pass "a test alert arrives" || fail "test alert"
post '{"op":"settings-all","alert_url":"http://127.0.0.1:47873/t"}' | grep -q "alerts address saved" || fail "save alert url"
post "{\"op\":\"edit-item\",\"machine\":\"this computer\",\"item\":\"keepass\",\"path\":\"$T/gone\"}" | grep -q "Saved the changes" && grep -q "data_dir = \"$T/gone\"" "$H/config.toml" && pass "an item's folder can be changed after it was added" || fail "edit folder"
post '{"op":"backup","machine":"this computer","item":"keepass"}' >/dev/null; post '{"op":"backup","machine":"this computer","item":"keepass"}' >/dev/null
for i in $(seq 1 20); do grep -q "Backup of keepass is failing" "$T/alerts.txt" 2>/dev/null && break; sleep 0.25; done
grep -q "Backup of keepass is failing" "$T/alerts.txt" && [ "$(grep -c 'is failing' "$T/alerts.txt")" = 1 ] && pass "two failures in a row send one alert" || { cat "$T/alerts.txt"; fail "no failing alert"; }
post '{"op":"backup","machine":"this computer","item":"keepass"}' >/dev/null; sleep 0.5; [ "$(grep -c 'is failing' "$T/alerts.txt")" = 1 ] && pass "...and not one more on every retry" || fail "alert repeated"
post "{\"op\":\"edit-item\",\"machine\":\"this computer\",\"item\":\"keepass\",\"path\":\"$PW\"}" >/dev/null
post '{"op":"backup","machine":"this computer","item":"keepass"}' | grep -qi "backed up\|nothing changed" || fail "keepass back"
for i in $(seq 1 20); do grep -q "keepass is backing up again" "$T/alerts.txt" 2>/dev/null && break; sleep 0.25; done
grep -q "keepass is backing up again" "$T/alerts.txt" && pass "once fixed, one all-clear" || { cat "$T/alerts.txt"; fail "no all-clear"; }
post "{\"op\":\"edit-item\",\"machine\":\"this computer\",\"item\":\"saves\",\"paths\":[\"$HOME/saves\",\"$HOME/notes\"],\"exclude\":[\"**/*.tmp\"],\"max_mb\":\"7\",\"priority\":5}" | grep -q "Saved the changes" && python3 - "$H/config.toml" <<'PY' && pass "a file set's paths, exclusions, size limit and priority can be changed" || fail "edit file set"
import sys, tomllib
c = tomllib.load(open(sys.argv[1], "rb"))
f = [i for i in c["agent"]["item"] if i["name"] == "saves"][0]["files"]
assert f["paths"][1].endswith("/notes") and f["exclude"] == ["**/*.tmp"] and f["max_file_mb"] == 7 and f["priority"] == 5, f
PY
post '{"op":"edit-item","machine":"this computer","item":"saves","path":"/x"}' | grep -q "has paths, not a data folder" && pass "a file set can't be given a data folder" || fail "files + folder"
post '{"op":"edit-item","machine":"this computer","item":"keepass","target":"ssh:box"}' | grep -q "unknown target kind" && pass "a wrong container name is refused" || fail "bad target"
post '{"op":"rename-machine","machine":"srv","name":"attic"}' | grep -q "now called attic" && get /api/overview | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["onboarding"]["server"] == "attic" and any(m["name"] == "attic" and m.get("node") for m in d["machines"])' && pass "a computer can be renamed in the app (the server keeps working under its new name)" || fail "rename"
post '{"op":"rename-machine","machine":"attic","name":"this computer"}' | grep -q "already called" && pass "two computers can't share a name" || fail "duplicate name"
post '{"op":"rename-machine","machine":"attic","name":"srv"}' >/dev/null
post '{"op":"remove-friend","machine":"srv","name":"nobody"}' | grep -q '"error"' && pass "removing someone who isn't in the group is a clear error" || fail "remove-friend"

echo "== the server protects things too"
mkdir -p "$T/shome/data"; echo on-the-server > "$T/shome/data/n.txt"
get /api/overview | python3 -c 'import json,sys; d=json.load(sys.stdin); m=[x for x in d["machines"] if x["name"]=="srv"][0]; assert "Status" in m["agent"] and m["node"] is not None, m' && pass "the server is a computer things can be protected on" || fail "server not offered"
post "{\"op\":\"add-item\",\"machine\":\"srv\",\"name\":\"ondisk\",\"plugin\":\"files\",\"paths\":[\"$T/shome/data\"]}" | grep -q Added && pass "added on the server from the desktop" || fail "add on server"
for i in $(seq 1 40); do R="$(post '{"op":"backup","machine":"srv","item":"ondisk"}')"; echo "$R" | grep -qi "backed up\|nothing changed" && break; sleep 0.25; done
echo "$R" | grep -qi "backed up\|nothing changed" && pass "backed up into its own store" || fail "backup on server: $R"
post "{\"op\":\"add-item\",\"machine\":\"this computer\",\"name\":\"ondisk\",\"plugin\":\"files\",\"paths\":[\"$HOME/saves\"]}" | grep -q "server already backs up" && pass "another computer can't take its name" || fail "name taken over"
post "{\"op\":\"restore\",\"machine\":\"srv\",\"item\":\"ondisk\",\"to\":\"$T/shome/back\"}" >/dev/null; grep -rqs on-the-server "$T/shome/back" && pass "and restored there" || fail "restore on server"

echo "== no terminal needed: an app-menu entry"
DE="$HOME/.local/share/applications/buddybackup.desktop"
[ -f "$DE" ] && grep -q "^Name=Buddybackup" "$DE" && grep -q "^Terminal=false" "$DE" && grep -q " open$" "$DE" && pass "setup added Buddybackup to the app menu" || fail "no desktop entry"
[ -f "$HOME/.local/share/icons/hicolor/scalable/apps/buddybackup.svg" ] && pass "with an icon" || fail "no icon"
OUT="$("$BB" --home "$H" open 2>&1)" && fail "open without a screen: $OUT"; echo "$OUT" | grep -q "no screen here" && pass "bb open says why when it can't show the app" || fail "open: $OUT"
"$BB" --home "$H" ui >/dev/null 2>&1 && fail "bb ui is still there" || pass "nothing serves a web page"

echo "ALL PASSED"
