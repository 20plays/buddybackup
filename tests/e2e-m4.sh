#!/usr/bin/env bash
# M4 end to end: new plugins, loose files with guardrails, container targets, scheduling,
# health, and key-less restore through the node. Loopback only; leaves nothing behind.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
# Never install or restart a real background service on the machine running the tests.
export BB_NO_SERVICE=1
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
T="$(mktemp -d -t bb-m4.XXXXXX)"
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; for p in $PIDS; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_LOCAL=1 BB_SCHED_TICK=1 BB_WATCH_QUIET=2 BB_WATCH_GAP=0
PUB="$("$BB" keygen --out "$T/id.txt" | sed -n 's/^Public key.*: //p')"
ID="$T/id.txt"

echo "== KeePassXC"
KD="$T/kp"; mkdir -p "$KD"
printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5-pretend-database-1' > "$KD/main.kdbx"
printf 'lock' > "$KD/main.kdbx.lock"
"$BB" backup keepassxc --store "$T/s1" --recipient "$PUB" --data-dir "$KD" | tee "$T/o"
grep -q "1 files" "$T/o" || fail "expected only the .kdbx to be packed"
printf 'garbage, not a kdbx' > "$KD/main.kdbx"
"$BB" backup keepassxc --store "$T/s1" --recipient "$PUB" --data-dir "$KD" > "$T/o" 2>&1 && fail "a broken .kdbx replaced the good copy" || grep -q "bad header" "$T/o" || fail "wrong refusal reason"
"$BB" restore keepassxc --store "$T/s1" --identity "$ID" --to "$T/kp-out" > "$T/o"
head -c 8 "$T/kp-out/main.kdbx" | od -An -tx1 | grep -q "03 d9 a2 9a" && grep -q "pretend-database-1" "$T/kp-out/main.kdbx" || fail "restored the wrong copy"
grep -q "live file was not touched" "$T/o" || fail "restore note missing"
pass "kdbx: header checked, broken file refused, last good copy restored, live file untouched"
"$BB" restore keepassxc --store "$T/s1" --identity "$ID" --data-dir "$KD" > "$T/o" 2>&1 && fail "kdbx restored over the live file"
grep -q "never over the live file" "$T/o" && pass "kdbx is only ever restored into a folder, never over the live file" || fail "not: kdbx is only ever restored into a folder, never over the live file"
mkdir -p "$T/empty"
"$BB" backup keepassxc --store "$T/s1" --recipient "$PUB" --data-dir "$T/empty" > "$T/o" 2>&1 && fail "empty folder accepted" || pass "an empty folder never replaces a good backup"

echo "== Forgejo / Gitea: branch tips by default, whole repos on request"
G="git -c user.name=t -c user.email=t@t"
mkdir -p "$T/repos/owner" "$T/fg-data"
$G init -q -b main "$T/work" && ( cd "$T/work" && for i in 1 2 3; do echo "v$i" > f; head -c 400000 /dev/urandom > "blob$i"; git add -A; $G commit -qm "c$i"; done
  git tag v1.0; git checkout -q -b feature; echo feat > g; git add -A; $G commit -qm feat; git checkout -q main )
git clone -q --bare "$T/work" "$T/repos/owner/proj.git"
mkdir -p "$T/repos/owner/empty.git"; git init -q --bare "$T/repos/owner/empty.git"
mk() { sed -e "s|^data_dir = .*|data_dir = \"$T/fg-data\"|" \
    -e "s|^dump = .*|dump = \"printf 'PKFULL-with-repos' > \\\\\"\$BB_STAGE/forgejo-dump.zip\\\\\"\"|" \
    -e "s|^dump_no_repos = .*|dump_no_repos = \"printf 'PKNOREPOS' > \\\\\"\$BB_STAGE/forgejo-dump.zip\\\\\"\"|" \
    -e "s|^repos_dir = .*|repos_dir = \"$T/repos\"|" -e "s|^repos_cap_mb = .*|repos_cap_mb = $2|" -e "s|^repos_mode = .*|repos_mode = \"$1\"|" \
    "$ROOT/plugins/forgejo.toml" | sed 's|hex = "504b0304"|hex = "504b"|' > "$T/forgejo.toml"
  [ "${3:-}" = keep ] || sed -i "/^repos_dir_cmd = '''/,/^'''\$/d" "$T/forgejo.toml"; }
mk tips 1024
"$BB" backup "$T/forgejo.toml" --store "$T/s2" --recipient "$PUB" > "$T/o"
"$BB" restore "$T/forgejo.toml" --store "$T/s2" --identity "$ID" --to "$T/fg-out" >/dev/null
grep -q PKNOREPOS "$T/fg-out/forgejo-dump.zip" || fail "tips mode should not include whole repos"
R="$T/fg-out/proj.git"; mkdir -p "$R"; tar -xf "$T/fg-out/repos-tips/owner/proj.git.tar" -C "$R"
[ "$(git --git-dir "$R" rev-list --count main)" = 1 ] && pass "default (tips): main restored as one commit, no history" || fail "main history: $(git --git-dir "$R" rev-list --count main)"
[ "$(git --git-dir "$R" rev-list --count feature)" = 1 ] && git --git-dir "$R" rev-parse -q --verify refs/tags/v1.0 >/dev/null && pass "tips: every branch and tag is there" || fail "branches/tags missing"
[ "$(git --git-dir "$R" show main:f)" = v3 ] && pass "tips: the latest content of main is intact" || fail "wrong content"
[ -f "$T/fg-out/repos-tips/owner/empty.git.tar" ] && pass "tips: an empty repo doesn't break the backup" || fail "not: tips: an empty repo doesn't break the backup"
mk tips 1024; sed -i '/^repos_mode/d' "$T/forgejo.toml"
"$BB" backup "$T/forgejo.toml" --store "$T/s3" --recipient "$PUB" >/dev/null && "$BB" restore "$T/forgejo.toml" --store "$T/s3" --identity "$ID" --to "$T/fg-def" >/dev/null && [ -d "$T/fg-def/repos-tips" ] && pass "tips is the default when nothing is set" || fail "not: tips is the default when nothing is set"
mk full 1024
"$BB" backup "$T/forgejo.toml" --store "$T/s4" --recipient "$PUB" >/dev/null
"$BB" restore "$T/forgejo.toml" --store "$T/s4" --identity "$ID" --to "$T/fg-full" >/dev/null
grep -q PKFULL "$T/fg-full/forgejo-dump.zip" && [ ! -d "$T/fg-full/repos-tips" ] && pass "full mode: the whole git server dump, no tips copy" || fail "not: full mode: the whole git server dump, no tips copy"
mk full 0
"$BB" backup "$T/forgejo.toml" --store "$T/s5f" --recipient "$PUB" > "$T/o" 2>&1; grep -q "latest commit of every branch instead" "$T/o" && pass "full mode over the size limit falls back to branch tips, with a warning (never to nothing)" || fail "no fallback warning"
mk sideways 1024
"$BB" backup "$T/forgejo.toml" --store "$T/s5g" --recipient "$PUB" >/dev/null 2>&1 && fail "bad repos_mode accepted" || pass "an unknown repos mode is refused"
mk tips 1024; sed -i 's|PKNOREPOS|NOTAZIP|' "$T/forgejo.toml"
"$BB" backup "$T/forgejo.toml" --store "$T/s2" --recipient "$PUB" >/dev/null 2>&1 && fail "bad dump accepted" || pass "a non-zip dump is refused"
# The shipped dump command finds app.ini and the program itself, and says why when it can't.
FB="$T/fakebin"; mkdir -p "$FB" "$T/fstage"; printf '[server]\nRUN_USER = nobody\n' > "$T/fapp.ini"
printf '#!/bin/sh\n[ -f "$FAKE_FAIL" ] && { echo "Failed to load config: permission denied" >&2; exit 1; }\nprintf PKdump\n' > "$FB/forgejo"; chmod +x "$FB/forgejo"
DUMP="$(python3 -c "import tomllib,sys;print(tomllib.load(open(sys.argv[1],'rb'))['source']['dump'])" "$ROOT/plugins/forgejo.toml")"
BB_APP_INI="$T/fapp.ini" PATH="$FB:$PATH" BB_STAGE="$T/fstage" sh -c "$DUMP" && [ "$(cat "$T/fstage/forgejo-dump.zip")" = PKdump ] && pass "forgejo dump finds its settings file and program" || fail "forgejo dump discovery"
touch "$T/ffail"; E="$(FAKE_FAIL="$T/ffail" BB_APP_INI="$T/fapp.ini" PATH="$FB:$PATH" BB_STAGE="$T/fstage" sh -c "$DUMP" 2>&1)" && fail "failed dump reported success" || { echo "$E" | grep -q "permission denied" && pass "a failing dump shows the program's own error" || fail "no stderr: $E"; }
# The repositories folder comes from app.ini, not the plugin's guess (Docker keeps them in /data/git/repositories).
RCMD="$(python3 -c "import tomllib,sys;print(tomllib.load(open(sys.argv[1],'rb'))['source']['repos_dir_cmd'])" "$ROOT/plugins/forgejo.toml")"
printf 'RUN_USER = git\n[repository]\nROOT = %s\n[repository.local]\nLOCAL_COPY_PATH = /nope\n' "$T/repos" > "$T/rapp.ini"
[ "$(BB_APP_INI="$T/rapp.ini" sh -c "$RCMD")" = "$T/repos" ] && pass "repositories folder read from [repository] ROOT in app.ini" || fail "ROOT not read"
mkdir -p "$T/wp/rel-repos"; printf 'WORK_PATH = %s\n[repository]\nROOT = "rel-repos"\r\n' "$T/wp" > "$T/rapp2.ini"
[ "$(BB_APP_INI="$T/rapp2.ini" sh -c "$RCMD")" = "$T/wp/rel-repos" ] && pass "a relative ROOT is under WORK_PATH (quotes and CRLF ignored)" || fail "relative ROOT: $(BB_APP_INI="$T/rapp2.ini" sh -c "$RCMD" 2>&1)"
mkdir -p "$T/wp/data/gitea-repositories"; printf 'WORK_PATH = %s\n[server]\nDOMAIN = x\n' "$T/wp" > "$T/rapp3.ini"
[ "$(BB_APP_INI="$T/rapp3.ini" sh -c "$RCMD")" = "$T/wp/data/gitea-repositories" ] && pass "without ROOT, the app's default folder under its data path is found" || fail "default ROOT"
printf '[repository]\nROOT = %s/missing\n' "$T" > "$T/rapp4.ini"
E="$(BB_APP_INI="$T/rapp4.ini" sh -c "$RCMD" 2>&1)" && fail "missing ROOT accepted" || { echo "$E" | grep -q "$T/missing" && pass "a ROOT that isn't there is named in the error" || fail "bad error: $E"; }
# ...and a whole backup with the shipped discovery and a wrong repos_dir still gets every repository.
mk tips 1024 keep; sed -i "s|^repos_dir = .*|repos_dir = \"$T/not-here\"|" "$T/forgejo.toml"
BB_APP_INI="$T/rapp.ini" "$BB" backup "$T/forgejo.toml" --store "$T/s-ini" --recipient "$PUB" > "$T/o" 2>&1 || fail "backup with app.ini ROOT: $(cat "$T/o")"
"$BB" restore "$T/forgejo.toml" --store "$T/s-ini" --identity "$ID" --to "$T/fg-ini" >/dev/null && [ -f "$T/fg-ini/repos-tips/owner/proj.git.tar" ] && pass "a backup finds the repositories through app.ini when repos_dir is wrong" || fail "no tips via app.ini"
BB_APP_INI="$T/rapp4.ini" "$BB" backup "$T/forgejo.toml" --store "$T/s-ini" --recipient "$PUB" > "$T/o" 2>&1 && fail "backup with missing repos succeeded" || { grep -q "couldn't find the git repositories" "$T/o" && grep -q "$T/missing" "$T/o" && pass "a backup that can't find the repositories says where it looked" || fail "bad error: $(cat "$T/o")"; }
mk full 1024 keep; BB_APP_INI="$T/rapp4.ini" "$BB" backup "$T/forgejo.toml" --store "$T/s-ini-full" --recipient "$PUB" > "$T/o" 2>&1 && grep -q "without the size cap" "$T/o" && pass "full mode still backs up when the repositories can't be found (warning, no size cap)" || fail "full mode blocked by discovery: $(cat "$T/o")"
for n in forgejo gitea 1password; do :; done
"$BB" plugins > "$T/o"; grep -q gitea "$T/o" && grep -q onepassword "$T/o" && pass "gitea and onepassword are built in" || fail "not: gitea and onepassword are built in"

echo "== a restore does everything: Forgejo comes back without hand steps"
LV="$T/live"; mkdir -p "$LV/data" "$LV/etc"; echo OLD > "$LV/data/old.txt"
python3 - "$T" "$LV" <<'PY'
import sys, zipfile
t, lv = sys.argv[1:3]
z = zipfile.ZipFile(f"{t}/real.zip", "w")
z.writestr("app.ini", f"[server]\nUSER = nobody\n[database]\nDB_TYPE = sqlite3\nPATH = {lv}/forgejo.db\nUSER = wrong\n")
z.writestr("data/avatars/a.png", "PNG")
z.writestr("repos/owner/full.git/HEAD", "ref: refs/heads/main\n")
z.writestr("forgejo-db.sql", "CREATE TABLE issue(id INTEGER, title TEXT); INSERT INTO issue VALUES (1,'first bug'),(2,'second bug');")
z.close()
z2 = zipfile.ZipFile(f"{t}/norepos.zip", "w")
for n in z.namelist():
    if not n.startswith("repos/"): z2.writestr(n, zipfile.ZipFile(f"{t}/real.zip").read(n))
z2.close()
PY
mk3() { # $1 = mode, $2 = zip
  python3 - "$ROOT/plugins/forgejo.toml" "$T" "$LV" "$1" "$2" > "$T/fg3.toml" <<'PY'
import re, sys
src, t, lv, mode, zp = sys.argv[1:6]
s = open(src).read()
s = re.sub(r'^data_dir = .*$', f'data_dir = "{t}/fg3-data"', s, flags=re.M)
s = re.sub(r'^dump = .*$', f'dump = "cp {t}/{zp} \\"$BB_STAGE/forgejo-dump.zip\\""', s, flags=re.M)
s = re.sub(r'^dump_no_repos = .*$', f'dump_no_repos = "cp {t}/norepos.zip \\"$BB_STAGE/forgejo-dump.zip\\""', s, flags=re.M)
s = re.sub(r'^repos_dir = .*$', f'repos_dir = "{t}/repos"', s, flags=re.M)
s = re.sub(r"(?ms)^repos_dir_cmd = '''.*?^'''\n", "", s)
s = re.sub(r'^repos_mode = .*$', f'repos_mode = "{mode}"', s, flags=re.M)
s = s.replace('hex = "504b0304"', 'hex = "504b"')
s = re.sub(r'^(stop|start|health) = .*$', r'\1 = "true"', s, flags=re.M)
s = s.replace("CONF=/etc/forgejo/app.ini", f"CONF={lv}/etc/app.ini").replace("RUN_USER=git", "RUN_USER=nobody-such-user")
s = s.replace("DATA=/var/lib/forgejo/data", f"DATA={lv}/data").replace("REPOS=/var/lib/forgejo/data/forgejo-repositories", f"REPOS={lv}/repos")
print(s)
PY
}
mk3 full real.zip
"$BB" backup "$T/fg3.toml" --store "$T/s6" --recipient "$PUB" >/dev/null
"$BB" restore "$T/fg3.toml" --store "$T/s6" --identity "$ID" > "$T/o" 2>&1 || { cat "$T/o"; fail "in-place Forgejo restore"; }
[ "$(sqlite3 "$LV/forgejo.db" 'select count(*) from issue')" = 2 ] && pass "restore loaded the database (issues are back)" || fail "db not loaded"
[ -f "$LV/data/avatars/a.png" ] && [ ! -f "$LV/data/old.txt" ] && ls -d "$LV"/data.bb-aside-* >/dev/null && [ -f "$LV/data.bb-aside-"*/old.txt ] && pass "data folder replaced; the old one is moved aside, not deleted" || fail "data placement"
[ -f "$LV/repos/owner/full.git/HEAD" ] && pass "full dump: repositories put back" || fail "repos"
[ -f "$LV/etc/app.ini" ] && pass "app.ini installed when none existed" || fail "app.ini"
grep -q "placed in the data folder but not loaded" "$T/o" && fail "manual steps shown although everything was loaded" || pass "no manual steps left to do"
rm -rf "$LV/repos" "$LV/forgejo.db" "$LV/data"; mkdir -p "$LV/data"; printf "# mine\n[database]\nDB_TYPE = sqlite3\nPATH = %s/forgejo.db\n" "$LV" > "$LV/etc/app.ini"
mk3 tips norepos.zip
"$BB" backup "$T/fg3.toml" --store "$T/s7" --recipient "$PUB" >/dev/null
"$BB" restore "$T/fg3.toml" --store "$T/s7" --identity "$ID" > "$T/o" 2>&1 || { cat "$T/o"; fail "tips restore"; }
[ "$(git --git-dir "$LV/repos/owner/proj.git" rev-list --count main)" = 1 ] && [ -f "$LV/etc/app.ini.from-backup" ] && grep -q "^# mine" "$LV/etc/app.ini" && pass "tips restore: branch tips untarred into place; your own app.ini kept, the backed-up one saved beside it" || fail "tips restore"
sed -i 's/sqlite3 "$P"/false "$P"/' "$T/fg3.toml"
"$BB" restore "$T/fg3.toml" --store "$T/s7" --identity "$ID" > "$T/o" 2>&1 && fail "a failed load was reported as success" || { grep -q "loading the dump into the app failed" "$T/o" && pass "if loading fails the restore says so and stops before starting the app" || fail "unclear load failure"; }

echo "== a restore does everything: Vaultwarden on PostgreSQL"
mkdir -p "$T/pgshim"; for c in psql createdb pg_restore; do printf '#!/bin/sh\necho "%s $*" >> "%s/pg.log"\nif [ "%s" = psql ]; then echo vaultwarden\\|x; fi\n' $c "$T" $c > "$T/pgshim/$c"; chmod +x "$T/pgshim/$c"; done
mkdir -p "$T/pgd2"; echo k > "$T/pgd2/rsa_key.pem"
python3 - "$ROOT/plugins/vaultwarden-postgres.toml" "$T" > "$T/pg2.toml" <<'PY'
import re, sys
s = open(sys.argv[1]).read(); t = sys.argv[2]
s = re.sub(r'^data_dir = .*$', f'data_dir = "{t}/pgd2"', s, flags=re.M)
s = re.sub(r'^dump = .*$', f'dump = "printf PGDMP-fake > \\"$BB_STAGE/vaultwarden.pgdump\\""', s, flags=re.M)
s = re.sub(r'^(stop|start|health) = .*$', r'\1 = "true"', s, flags=re.M)
print(s)
PY
"$BB" backup "$T/pg2.toml" --store "$T/s8" --recipient "$PUB" >/dev/null
PATH="$T/pgshim:$PATH" "$BB" restore "$T/pg2.toml" --store "$T/s8" --identity "$ID" > "$T/o" 2>&1 || { cat "$T/o"; fail "pg restore"; }
grep -q "pg_restore --clean --if-exists --no-owner --dbname vaultwarden $T/pgd2/vaultwarden.pgdump" "$T/pg.log" && pass "restore ran pg_restore on the restored dump by itself" || { cat "$T/pg.log"; fail "pg_restore not run"; }
grep -q "Load the database with" "$T/o" && fail "manual note still shown" || pass "nothing left to do by hand"

echo "== Vaultwarden on PostgreSQL (pg_dump stands in)"
mkdir -p "$T/pgbin" "$T/pgdata"; echo k > "$T/pgdata/rsa_key.pem"
printf '#!/bin/sh\nwhile [ $# -gt 0 ]; do if [ "$1" = --file ]; then f="$2"; fi; shift; done\nprintf PGDMP-fake > "$f"\n' > "$T/pgbin/pg_dump"; chmod +x "$T/pgbin/pg_dump"
sed "s|^data_dir = .*|data_dir = \"$T/pgdata\"|" "$ROOT/plugins/vaultwarden-postgres.toml" > "$T/pg.toml"
PATH="$T/pgbin:$PATH" "$BB" backup "$T/pg.toml" --store "$T/s5" --recipient "$PUB" | grep -q "2 files" && pass "postgres variant: pg_dump plus the data folder" || fail "pg backup"
"$BB" restore "$T/pg.toml" --store "$T/s5" --identity "$ID" --to "$T/pg-out" | grep -q "pg_restore" && [ -f "$T/pg-out/vaultwarden.pgdump" ] && pass "restore hands back the dump and says how to load it" || fail "pg restore"

echo "== container targets (fake docker/lxc that act on a folder)"
mkdir -p "$T/fakebin" "$T/box"
cat > "$T/fakebin/docker" <<'SH'
#!/bin/sh
# Fake docker: "containers" share this machine; enough to test the wiring.
case "$1" in
  cp) src="$2"; dst="$3"
      case "$src" in c1:*) src="${src#c1:}"; mkdir -p "$dst"; cp -a "$src" "$dst/" 2>/dev/null || cp -a "$src"/. "$dst" ;; *) shift; mkdir -p "${dst#c1:}"; cp -a "$src" "${dst#c1:}" ;; esac ;;
  exec) shift 2; "$@" ;;
esac
SH
chmod +x "$T/fakebin/docker"
D="$T/box/data"; mkdir -p "$D"; sqlite3 "$D/db.sqlite3" "CREATE TABLE t(x); INSERT INTO t VALUES (1),(2);"; echo k > "$D/rsa_key.pem"; echo '{}' > "$D/config.json"
sed -e 's|^stop = .*|stop = "true"|' -e 's|^start = .*|start = "true"|' -e 's|^health = .*|health = "true"|' "$ROOT/plugins/vaultwarden.toml" > "$T/vw.toml"
PATH="$T/fakebin:$PATH" "$BB" backup "$T/vw.toml" --store "$T/s3" --recipient "$PUB" --data-dir "$D" --target docker:c1 | tee "$T/o"
grep -q "1 databases" "$T/o" || fail "docker target backup"
rm -rf "$D"
PATH="$T/fakebin:$PATH" "$BB" restore "$T/vw.toml" --store "$T/s3" --identity "$ID" --data-dir "$D" --target docker:c1 | tee "$T/o"
[ "$(sqlite3 "$D/db.sqlite3" 'select count(*) from t')" = 2 ] && [ "$(cat "$D/rsa_key.pem")" = k ] || fail "docker target restore"
pass "docker target: data pulled out of the container, restored back through it"

echo "== app version guard"
D3="$T/vd"; mkdir -p "$D3"; echo x > "$D3/config.json"
sed -e "s|^data_dir = .*|data_dir = \"$D3\"|" -e 's|^sqlite = .*|sqlite = []|' -e 's|^required = .*|required = []|' -e 's|^include = .*|include = ["config.json"]|' \
    -e 's|^stop = .*|stop = "true"|' -e 's|^start = .*|start = "true"|' -e 's|^health = .*|health = "true"|' \
    -e "s|^version_cmd = .*|version_cmd = \"echo App 2.5.0\"|" "$ROOT/plugins/vaultwarden.toml" > "$T/ver.toml"
"$BB" backup "$T/ver.toml" --store "$T/s4" --recipient "$PUB" >/dev/null
sed -i 's|echo App 2.5.0|echo App 1.0.0|' "$T/ver.toml"
"$BB" restore "$T/ver.toml" --store "$T/s4" --identity "$ID" > "$T/o" 2>&1 && fail "restored a newer app's data in place"
grep -q "newer version of the app" "$T/o" && pass "in-place restore of a newer app's data is refused, nothing changed" || fail "wrong refusal"
"$BB" restore "$T/ver.toml" --store "$T/s4" --identity "$ID" --to "$T/ver-out" | grep -q "newer app version" && pass "--to still works, with a warning" || fail "no warning on extract"

echo "== loose files"
AH="$T/ah"; CH="$T/ch"
mkdir -p "$T/docs"; for i in 1 2 3 4 5 6; do echo "note $i" > "$T/docs/n$i.txt"; done
head -c 3000000 /dev/urandom > "$T/docs/video.bin"; mkdir -p "$T/docs/node_modules"; echo x > "$T/docs/node_modules/skip.js"
"$BB" --home "$AH" agent init --store "$T/fstore" --identity "$ID" >/dev/null
"$BB" --home "$AH" agent add-files notes --path "$T/docs" --max-mb 1 >/dev/null
BB_BIND=127.0.0.1:47821 "$BB" --home "$AH" run > "$T/agent.log" 2>&1 & PIDS="$PIDS $!"
for i in $(seq 1 50); do grep -q "node id" "$T/agent.log" 2>/dev/null && break; sleep 0.2; done
"$BB" --home "$CH" ctl enroll "$("$BB" --home "$AH" agent ticket 2>/dev/null)" --name a --addr 127.0.0.1:47821 >/dev/null
"$BB" --home "$CH" ctl files a notes preview | tee "$T/o"
grep -q "6 files" "$T/o" && grep -q "SKIPPED.*video.bin" "$T/o" || fail "preview should show 6 notes and the skipped video"
grep -q node_modules "$T/o" && fail "node_modules was not excluded"
pass "preview shows what goes, the total and what is skipped"
"$BB" --home "$CH" ctl backup a notes | tee "$T/o"
grep -q "video.bin" "$T/o" || fail "oversize file not reported"
pass "oversize file skipped, run succeeded, reported"
"$BB" --home "$CH" ctl backup a notes | tee "$T/o"
grep -q "nothing changed" "$T/o" && ! grep -q "video.bin" "$T/o" || fail "second run should send nothing and not repeat the skip"
"$BB" --home "$CH" ctl status a | grep -q "video.bin" && pass "skipped file stays in needs-attention until decided; not re-reported per run" || fail "attention missing"
"$BB" --home "$CH" ctl files a notes never "$T/docs/video.bin" >/dev/null
"$BB" --home "$CH" ctl status a | grep -q "video.bin" && fail "decision did not clear the note" || pass "decided once (never), remembered, note cleared"
# a held set: most files vanish (a missing mount)
rm "$T/docs/n"[1-5].txt
"$BB" --home "$CH" ctl backup a notes | tee "$T/o"
grep -q "HELD" "$T/o" && grep -q "untouched" "$T/o" || fail "mass delete not held"
"$BB" --home "$CH" ctl status a | grep -q "paused" && pass "mass-delete guard held the set and flagged it" || fail "held not in attention"
"$BB" --home "$CH" ctl restore a notes --to "$T/still-good" >/dev/null
[ "$(ls "$T/still-good/$(echo "$T" | sed 's|^/||')/docs" | grep -c txt)" = 6 ] || fail "friends' copy changed while held"
pass "while held the last good copy (all 6 files) is intact"
"$BB" --home "$CH" ctl files a notes confirm | grep -q "goes ahead" || fail "confirm"
"$BB" --home "$CH" ctl backup a notes | grep -q "Backed up" && pass "owner confirmed: the deletion goes through" || fail "confirmed backup did not run"
mkdir -p "$T/docs"; for i in 1 2 3 4 5; do echo "note $i" > "$T/docs/n$i.txt"; done
sleep 1.1
"$BB" --home "$CH" ctl backup a notes | grep -q "Backed up" && pass "files came back: a normal backup, no hold needed" || fail "growth back should proceed"
# in-place restore moves existing aside
echo "changed later" > "$T/docs/n6.txt"
"$BB" --home "$CH" ctl restore a notes | tee "$T/o"
ls "$T/docs" | grep -q "bb-aside" && pass "in-place restore moved the existing file aside, never overwrote it" || fail "no aside file"

echo "== scheduling, catch-up, watch, health"
"$BB" --home "$CH" ctl health a | tee "$T/o"
grep -q "notes" "$T/o" || fail "health empty"
D2="$T/kp2"; mkdir -p "$D2"; printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5-v1' > "$D2/w.kdbx"
"$BB" --home "$AH" agent add-item kp --plugin keepassxc --data-dir "$D2" --watch >/dev/null
"$BB" --home "$AH" agent add-item sched --plugin keepassxc --data-dir "$D2" --every 30s >/dev/null
sed -i 's/every_secs = 30/every_secs = 2/' "$AH/config.toml"
kill $(echo $PIDS | awk '{print $NF}'); sleep 1
BB_BIND=127.0.0.1:47821 "$BB" --home "$AH" run > "$T/agent.log" 2>&1 & PIDS="$PIDS $!"
for i in $(seq 1 60); do "$BB" --home "$CH" ctl health a 2>/dev/null | grep -q "^kp .*OK" && "$BB" --home "$CH" ctl health a 2>/dev/null | grep -q "^sched .*OK" && break; sleep 0.5; done
"$BB" --home "$CH" ctl health a | tee "$T/o"
grep -q "^sched .*OK" "$T/o" && pass "scheduled item ran by itself (never asked)" || fail "schedule did not run"
grep -q "^kp .*OK" "$T/o" && pass "watched item backed up once its file was quiet" || fail "watch did not run"
SHA1="$("$BB" status keepassxc --store "$T/fstore" 2>/dev/null | head -0; ls "$T/fstore"/*/ 2>/dev/null | wc -l)"
printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5-v2-changed' > "$D2/w.kdbx"
sleep 6
"$BB" --home "$CH" ctl restore a kp --to "$T/kp-watch" >/dev/null
grep -q "v2-changed" "$T/kp-watch/w.kdbx" && pass "a change to the watched file was backed up automatically" || fail "watched change not backed up"
"$BB" --home "$CH" ctl restore a kp --verify >/dev/null; "$BB" --home "$CH" ctl health a | grep "^kp" | grep -q "restore last verified" && pass "health records the last verified restore" || fail "verify not recorded"
# a failing item shows as failing, not as success
rm "$D2/w.kdbx"; sleep 4
"$BB" --home "$CH" ctl health a | grep "^sched" | grep -q "FAILING" && pass "a failing schedule is reported as failing (last good copy kept)" || fail "failure not reported"
"$BB" --home "$CH" ctl status a | grep -q "backup is failing" && pass "and it is listed under needs attention" || fail "not in attention"

echo "== key-less agent restores through its node"
NH="$T/nh"; CH2="$T/ch2"; mkdir -p "$T/vw"; echo secret-data > "$T/vw/config.json"
sed -e "s|^data_dir = .*|data_dir = \"$T/vw\"|" -e 's|^stop = .*|stop = "true"|' -e 's|^start = .*|start = "true"|' -e 's|^health = .*|health = "true"|' \
  -e 's|^sqlite = .*|sqlite = []|' -e 's|^required = .*|required = []|' -e 's|^include = .*|include = ["config.json"]|' "$ROOT/plugins/vaultwarden.toml" > "$T/vw2.toml"
"$BB" --home "$NH" node init --store "$T/nstore" --name me >/dev/null
"$BB" --home "$NH" agent init --store "$T/unused" --recipient "$PUB" >/dev/null
"$BB" --home "$NH" agent add-item vw --plugin "$T/vw2.toml" >/dev/null
"$BB" --home "$NH" agent link-node --local >/dev/null
BB_BIND=127.0.0.1:47822 "$BB" --home "$NH" run > "$T/node.log" 2>&1 & PIDS="$PIDS $!"
for i in $(seq 1 50); do grep -q "node id" "$T/node.log" 2>/dev/null && break; sleep 0.2; done
"$BB" --home "$CH2" ctl enroll "$("$BB" --home "$NH" agent ticket 2>/dev/null)" --name box --addr 127.0.0.1:47822 >/dev/null
"$BB" --home "$CH2" ctl backup box vw >/dev/null
"$BB" --home "$CH2" ctl restore box vw --verify > "$T/o" 2>&1 && fail "restored without any key anywhere" || grep -q "doesn't hold the group key" "$T/o" && pass "without the key on the node, restore says so plainly" || fail "not: without the key on the node, restore says so plainly"
"$BB" --home "$NH" node key "$ID" >/dev/null
kill $(echo $PIDS | awk '{print $NF}'); sleep 1
BB_BIND=127.0.0.1:47822 "$BB" --home "$NH" run > "$T/node.log" 2>&1 & PIDS="$PIDS $!"
for i in $(seq 1 50); do grep -q "node id" "$T/node.log" 2>/dev/null && break; sleep 0.2; done
"$BB" --home "$CH2" ctl restore box vw --to "$T/plain-out" | tee "$T/o"
[ "$(cat "$T/plain-out/config.json")" = secret-data ] && pass "agent with no key restored via the node (node decrypted, agent unpacked)" || fail "restore content"
ls "$T/nstore/scratch" 2>/dev/null | grep -q plain && fail "decrypted scratch copy left on the node" || pass "no decrypted copy left behind on the node"
"$BB" --home "$CH2" ctl status box | grep -q "holds no decryption key" && fail "status says no key although the node can decrypt" || pass "status knows the node can decrypt"

echo "== restore the pinned copy, and undelete-by-restore"
"$BB" --home "$CH2" ctl pin box vw >/dev/null
echo "v2-data" > "$T/vw/config.json"
"$BB" --home "$CH2" ctl backup box vw >/dev/null
"$BB" --home "$CH2" ctl pin box vw > "$T/o" 2>&1 && fail "second pin replaced the first without asking"
grep -q "already has a safety copy" "$T/o" && pass "pinning again asks first (--replace)" || fail "not: pinning again asks first (--replace)"
"$BB" --home "$CH2" ctl restore box vw --pinned --to "$T/pin-out" >/dev/null
"$BB" --home "$CH2" ctl restore box vw --to "$T/cur-out" >/dev/null
[ "$(cat "$T/pin-out/config.json")" = secret-data ] && [ "$(cat "$T/cur-out/config.json")" = v2-data ] && pass "--pinned restores the frozen copy; the default restores the newest" || fail "pinned/current mixed up"
"$BB" --home "$CH2" ctl delete box vw >/dev/null
"$BB" --home "$CH2" ctl restore box vw --deleted --to "$T/del-out" >/dev/null
[ "$(cat "$T/del-out/config.json")" = v2-data ] && pass "--deleted restored an item inside its 6-hour window" || fail "deleted restore"
"$BB" --home "$CH2" ctl status box | grep -q "PENDING DELETE" && fail "delete still pending after --deleted" || pass "...and cancelled the pending delete"

echo "== the controller UI does the same things"
python3 "$(cd "$(dirname "$0")" && pwd)/api.py" "$BB" --home "$CH2" --port 47860 > "$T/ui.log" 2>&1 & PIDS="$PIDS $!"
for i in $(seq 1 30); do grep -q "Controller UI" "$T/ui.log" 2>/dev/null && break; sleep 0.2; done
TOK="$(sed -n 's|.*/#\([a-f0-9]*\)$|\1|p' "$T/ui.log" | head -1)"; U=http://127.0.0.1:47860
post() { curl -s -H "x-bb-token: $TOK" -H 'content-type: application/json' -d "$1" $U/api/do; }
mkdir -p "$T/uidocs"; echo hi > "$T/uidocs/a.txt"
post "{\"op\":\"add-item\",\"machine\":\"box\",\"name\":\"uinotes\",\"plugin\":\"files\",\"paths\":[\"$T/uidocs\"]}" | grep -q "Added" && pass "UI added a file set (no restart needed)" || fail "ui add-item"
post '{"op":"add-item","machine":"box","name":"uinotes","plugin":"files","paths":["/x"]}' | grep -q "already an item" && pass "duplicate name refused" || fail "dup"
post '{"op":"add-item","machine":"box","name":"bad","plugin":"nosuchapp"}' | grep -q error && pass "unknown plugin refused up front" || fail "typo plugin"
post '{"op":"backup","machine":"box","item":"uinotes"}' | grep -q "Backed up\|Nothing changed" && pass "UI backup" || fail "ui backup"
post "{\"op\":\"restore\",\"machine\":\"box\",\"item\":\"uinotes\",\"to\":\"$T/ui-restore\"}" | grep -q "Saved 1 files" && [ -f "$T/ui-restore/$(echo "$T" | sed 's|^/||')/uidocs/a.txt" ] && pass "UI restore into a folder" || fail "ui restore"
post '{"op":"invite","machine":"box"}' | grep -q "bbinv1-" && pass "UI makes a friend invite on the node" || fail "ui invite"
post '{"op":"recovery-ticket","machine":"box"}' | grep -q "bbrec1-" && pass "UI makes a recovery ticket" || fail "ui recovery ticket"
echo "ALL PASSED"
