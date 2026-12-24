#!/usr/bin/env bash
# GitHub from the page: a stand-in GitHub API on loopback lists a public and a private
# repository (the private one only with the right token); bb mirrors both, backs them up
# through the server, keeps the token out of the backup and off the page, refuses a bad
# token without touching the last good backup, and restores clonable repositories.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
export BB_NO_SERVICE=1
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-gh.XXXXXX)"
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; for p in $PIDS; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_NO_OPEN=1 BB_FORCE_DESKTOP=1 BB_LOCAL=1 BB_SETTLE_SECS=2 HOME="$T/home" BB_GITHUB_NO_GH=1
export GIT_CONFIG_NOSYSTEM=1 GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
mkdir -p "$HOME"
TOKEN="github_pat_test_only_$(head -c 6 /dev/urandom | od -An -tx1 | tr -d ' \n')"

echo "== a stand-in GitHub with two repositories"
mkdir -p "$T/gh"
for r in public-app private-notes; do
  git init -q -b main "$T/work-$r"; echo "$r v1" > "$T/work-$r/README"; git -C "$T/work-$r" add . ; git -C "$T/work-$r" commit -qm v1
  git -C "$T/work-$r" tag v1; git -C "$T/work-$r" branch feature
  git clone -q --bare "$T/work-$r" "$T/gh/$r.git"
done
cat > "$T/fake.py" <<PY
import http.server, json, sys
TOKEN, ROOT = sys.argv[1], sys.argv[2]
STATE = ROOT + "/../state"
def flag(n): return __import__("os").path.exists(STATE + "-" + n)
def extra(): return [repo("taken-down", False)] if flag("dmca") else []
def repo(n, private): return {"full_name": "me/" + n, "clone_url": "file://" + ROOT + "/" + n + ".git", "private": private, "default_branch": "main"}
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send(self, code, body):
        b = json.dumps(body).encode(); self.send_response(code); self.send_header("content-type", "application/json"); self.end_headers(); self.wfile.write(b)
    def do_GET(self):
        auth = self.headers.get("Authorization", "")
        if auth and auth != "Bearer " + TOKEN: return self.send(401, {"message": "Bad credentials"})
        p = self.path.split("?")[0]
        if p == "/users/me": return self.send(200, {"login": "me", "type": "User"})
        if p == "/user": return self.send(200, {"login": "me"}) if auth else self.send(401, {})
        if p == "/user/repos": return self.send(200, [repo("public-app", False), repo("private-notes", True)] + extra() if "page=1" in self.path else [])
        if p == "/users/me/repos": return self.send(200, [repo("public-app", False)] if "page=1" in self.path else [])
        if p == "/repos/me/taken-down": return self.send(451, {"message": "Repository access blocked", "block": {"reason": "dmca"}})
        self.send(404, {})
http.server.HTTPServer(("127.0.0.1", 47959), H).serve_forever()
PY
(python3 "$T/fake.py" "$TOKEN" "$T/gh" & echo $! > "$T/fake.pid"); PIDS="$PIDS $(cat "$T/fake.pid")"
export BB_GITHUB_API=http://127.0.0.1:47959
sleep 0.5

echo "== a server and a desktop, connected"
SH="$T/server"; mkdir -p "$T/shome"
HOME="$T/shome" BB_PAIR_ADDR=127.0.0.1:47960 "$BB" --home "$SH" server --name srv > "$T/server.out" 2>&1 || { cat "$T/server.out"; fail "server"; }
CODE="$(grep -o 'bbpair1-[A-Za-z0-9_-]*' "$T/server.out")"
(HOME="$T/shome" BB_BIND=127.0.0.1:47960 "$BB" --home "$SH" run > "$T/s.log" 2>&1 & echo $! > "$T/s.pid"); PIDS="$PIDS $(cat "$T/s.pid")"
for i in $(seq 1 40); do grep -q "listening on" "$T/s.log" 2>/dev/null && break; sleep 0.25; done
H="$T/bb"
"$BB" --home "$H" setup > "$T/setup.out" 2>&1 || { cat "$T/setup.out"; fail "setup"; }
("$BB" --home "$H" run > "$T/run.log" 2>&1 & echo $! > "$T/run.pid"); PIDS="$PIDS $(cat "$T/run.pid")"
(python3 "$(cd "$(dirname "$0")" && pwd)/api.py" "$BB" --home "$H" --port 47961 > "$T/ui.log" 2>&1 & echo $! > "$T/ui.pid"); PIDS="$PIDS $(cat "$T/ui.pid")"
for i in $(seq 1 40); do grep -q "http://127" "$T/ui.log" 2>/dev/null && break; sleep 0.25; done
TOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/ui.log" | head -1)"; U=http://127.0.0.1:47961
get() { curl -s -H "x-bb-token: $TOK" "$U$1"; }
post() { curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d "$1" $U/api/do; }
post "{\"op\":\"pair\",\"ticket\":\"$CODE\"}" | grep -q '"text":"srv"' || fail "pair"
pass "connected"

echo "== protect GitHub from the page"
post '{"op":"add-item","machine":"this computer","name":"github","plugin":"github","github_account":"not valid!","every":"6h"}' | grep -qi "isn't a GitHub account name" && pass "a bad account name is refused" || fail "bad account accepted"
R="$(post "{\"op\":\"add-item\",\"machine\":\"this computer\",\"name\":\"github\",\"plugin\":\"github\",\"github_account\":\"me\",\"github_token\":\"$TOKEN\",\"every\":\"6h\"}")"
echo "$R" | grep -q Added && pass "GitHub added" || { echo "$R"; fail "add github"; }
GD="$H/github/github"
[ "$(stat -c %a "$GD/token")" = 600 ] && pass "the token is stored readable only by bb's user" || fail "token file mode"
grep -rq "$TOKEN" "$H/config.toml" && fail "token in the config file"
get /api/overview > "$T/ov.json"
grep -q "$TOKEN" "$T/ov.json" && fail "the page was sent the token"
python3 - "$T/ov.json" <<'PY' && pass "the page sees the account and that a token is saved, never the token" || fail "overview github"
import json, sys
d = json.load(open(sys.argv[1]))
it = [i for m in d["machines"] for i in (m.get("agent", {}).get("Status", {}).get("items") or []) if i["name"] == "github"][0]
assert it["github"] == {"account": "me", "token": True, "repos": None, "blocked": []}, it["github"]
assert it["watchable"] is False
PY
R="$(post '{"op":"backup","machine":"this computer","item":"github"}')"
echo "$R" | grep -q "Backed up\|Nothing changed" && pass "first backup: mirrored and sent to the server" || { echo "$R"; tail -5 "$T/run.log"; fail "backup"; }
for r in public-app private-notes; do
  [ "$(git --git-dir="$GD/mirrors/me/$r.git" rev-parse main)" = "$(git -C "$T/work-$r" rev-parse main)" ] || fail "$r not mirrored"
  git --git-dir="$GD/mirrors/me/$r.git" rev-parse -q --verify refs/heads/feature >/dev/null && git --git-dir="$GD/mirrors/me/$r.git" rev-parse -q --verify refs/tags/v1 >/dev/null || fail "$r missing a branch or tag"
done
pass "both repositories mirrored, private one included, with every branch and tag"

echo "== a new commit on GitHub reaches the backup"
echo v2 > "$T/work-public-app/README"; git -C "$T/work-public-app" commit -qam v2; git -C "$T/work-public-app" push -q "$T/gh/public-app.git" main
post '{"op":"backup","machine":"this computer","item":"github"}' | grep -q "Backed up" || fail "second backup"
[ "$(git --git-dir="$GD/mirrors/me/public-app.git" rev-parse main)" = "$(git -C "$T/work-public-app" rev-parse main)" ] && pass "the mirror picked up the new commit" || fail "not updated"

echo "== a bad token fails the backup and keeps the last good one"
post "{\"op\":\"edit-item\",\"machine\":\"this computer\",\"item\":\"github\",\"github_token\":\"wrong\"}" | grep -q "Saved the changes" || fail "edit token"
R="$(post '{"op":"backup","machine":"this computer","item":"github"}')"
echo "$R" | grep -qi "refused the token" && pass "a bad token gives a clear message" || { echo "$R"; fail "bad token message"; }
post "{\"op\":\"edit-item\",\"machine\":\"this computer\",\"item\":\"github\",\"github_token\":\"$TOKEN\"}" | grep -q "Saved the changes" || fail "edit token back"
post '{"op":"backup","machine":"this computer","item":"github"}' | grep -q "Nothing changed\|Backed up" && pass "a good token works again, and nothing new means nothing sent" || fail "backup after fix"

echo "== restore: clonable repositories, no token"
# git often keeps every branch name in one file, leaving `refs` empty.
M="$(dirname "$(find "$H" -path '*mirrors/me/private-notes.git/HEAD')")"
git --git-dir="$M" pack-refs --all; echo extra > "$(dirname "$(dirname "$(dirname "$M")")")/mirrors/me/marker"
post '{"op":"backup","machine":"this computer","item":"github"}' | grep -q "Backed up" || fail "backup of packed repository"
[ -z "$(find "$M/refs" -type f)" ] || fail "test setup: refs not packed"
R="$(post "{\"op\":\"restore\",\"machine\":\"this computer\",\"item\":\"github\",\"node\":\"srv\",\"to\":\"$T/out\"}")"
echo "$R" | grep -qi "saved .* files into" || { echo "$R"; fail "restore"; }
git clone -q "$T/out/mirrors/me/private-notes.git" "$T/clone" && grep -q "private-notes v1" "$T/clone/README" && pass "a restored repository clones with its files" || fail "clone restored"
[ "$(cat "$T/out/mirrors/me/private-notes/README")" = "private-notes v1" ] && git -C "$T/out/mirrors/me/private-notes" remote get-url origin | grep -q "github.com/me/private-notes.git" && pass "and there is an ordinary folder of its files" || fail "no folder of files"
[ "$(git --git-dir="$T/out/mirrors/me/public-app.git" rev-parse main)" = "$(git -C "$T/work-public-app" rev-parse main)" ] && pass "and has the newest commit" || fail "restored is old"
grep -rq "$TOKEN" "$T/out" && fail "the token is in the backup"
[ ! -e "$T/out/token" ] && pass "the token is not in the backup" || fail "token file restored"

echo "== a repository taken down on GitHub is left out, the rest are still backed up"
touch "$T/state-dmca"
R="$(post '{"op":"backup","machine":"this computer","item":"github"}')"
echo "$R" | grep -q "Backed up\|Nothing changed" && echo "$R" | grep -q "left out me/taken-down" && pass "carried on with the others and said which was left out" || { echo "$R"; fail "dmca"; }
[ ! -e "$GD/mirrors/me/taken-down.git" ] && pass "no empty mirror is left behind" || fail "empty mirror"
post '{"op":"backup","machine":"this computer","item":"github"}' | grep -q "left out" && fail "told twice" || pass "it is only said once"
get /api/overview | grep -q 'me/taken-down' && pass "the item still lists it as left out" || fail "blocked not shown"
rm "$T/state-dmca"

echo "== choosing which repositories to back up"
M="$GD/mirrors/me/public-app.git"
R="$(post '{"op":"github-repos","machine":"this computer","item":"github"}')"
echo "$R" | grep -q 'public-app' && echo "$R" | grep -q 'private-notes' && ! echo "$R" | grep -q "$TOKEN" && pass "the page can list them, without seeing the token" || { echo "$R"; fail "list"; }
post '{"op":"edit-item","machine":"this computer","item":"github","github_repos":["me/public-app"]}' | grep -q "Saved the changes" || fail "choose"
post '{"op":"backup","machine":"this computer","item":"github"}' | grep -q "Backed up" || fail "backup chosen"
[ -d "$M" ] && [ ! -e "$GD/mirrors/me/private-notes.git" ] && [ ! -e "$GD/unpicked/me/private-notes.git" ] && pass "only the chosen one is backed up; the other's mirror is removed" || fail "choice"
post "{\"op\":\"restore\",\"machine\":\"this computer\",\"item\":\"github\",\"node\":\"srv\",\"to\":\"$T/out-pick\"}" | grep -qi "saved" || fail "restore chosen"
[ -d "$T/out-pick/mirrors/me/public-app.git" ] && [ ! -e "$T/out-pick/mirrors/me/private-notes.git" ] && pass "and the restored copy has just that one" || fail "restored choice"
post '{"op":"edit-item","machine":"this computer","item":"github","github_repos":[]}' | grep -q "Saved the changes" || fail "choose all"
post '{"op":"backup","machine":"this computer","item":"github"}' | grep -q "Backed up" || fail "backup all"
[ -d "$GD/mirrors/me/private-notes.git" ] && pass "choosing everything brings it back" || fail "all again"

echo "== without a token, only public repositories"
post '{"op":"add-item","machine":"this computer","name":"gh-public","plugin":"github","github_account":"me","every":"6h"}' | grep -q Added || fail "add public"
R="$(post '{"op":"backup","machine":"this computer","item":"gh-public"}')"; echo "$R" | grep -q "Backed up\|Nothing changed" || { echo "$R"; fail "public backup"; }
[ -d "$H/github/gh-public/mirrors/me/public-app.git" ] && [ ! -e "$H/github/gh-public/mirrors/me/private-notes.git" ] && pass "without a token only public repositories are kept" || fail "public only"
echo ALL PASSED
