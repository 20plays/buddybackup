#!/usr/bin/env bash
# End-to-end test of the Vaultwarden plugin against a FAKE data folder in a temp dir.
# Needs: sqlite3, a built `bb` (BB=path/to/bb, default: target/debug/bb). Leaves nothing behind.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
# Never install or restart a real background service on the machine running the tests.
export BB_NO_SERVICE=1
BB="${BB:-$(dirname "$0")/../target/debug/bb}"
T="$(mktemp -d -t bb-e2e.XXXXXX)"; trap 'rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }

D="$T/vw-data"; S="$T/store"; mkdir -p "$D/attachments/abc" "$D/sends" "$D/icon_cache" "$D/tmp"
sqlite3 "$D/db.sqlite3" "PRAGMA journal_mode=WAL; CREATE TABLE ciphers(id INTEGER PRIMARY KEY, name TEXT); INSERT INTO ciphers(name) VALUES ('bank'),('email'),('wifi');"
echo "-----KEY-----" > "$D/rsa_key.pem"; echo '{"domain":"https://vw.example"}' > "$D/config.json"
echo "secret attachment" > "$D/attachments/abc/file1"; echo "send" > "$D/sends/s1"
echo "junk" > "$D/icon_cache/a.png"; echo "junk" > "$D/tmp/x"
# keep a connection open so a -wal file exists, like a running server
( sqlite3 "$D/db.sqlite3" "INSERT INTO ciphers(name) VALUES ('wal-row');" )

# A manifest for the test: same as the built-in but with no-op service hooks.
sed -e 's|^stop = .*|stop = "true"|' -e 's|^start = .*|start = "true"|' -e 's|^health = .*|health = "test -f '"$D"'/db.sqlite3"|' \
    "$(dirname "$0")/../plugins/vaultwarden.toml" > "$T/vw.toml"

"$BB" keygen --out "$T/id.txt" >/dev/null
"$BB" keygen --out "$T/other.txt" >/dev/null
"$BB" keygen --out "$T/id.txt" 2>/dev/null && fail "keygen overwrote an existing identity" || pass "keygen refuses to overwrite"

"$BB" backup "$T/vw.toml" --store "$S" --identity "$T/id.txt" --data-dir "$D" | tee "$T/out"
grep -q "1 databases, 4 files" "$T/out" || fail "expected 1 db + 4 files (rsa_key, config, attachment, send)"
pass "backup made; icon_cache/tmp excluded"
"$BB" status "$T/vw.toml" --store "$S" >/dev/null && pass "status verifies stored copy" || fail "not: status verifies stored copy"

# the store holds only ciphertext
grep -rq "bank" "$S" && fail "plaintext found in store" || pass "no plaintext in store"
grep -rq "secret attachment" "$S" && fail "plaintext found in store" || true

# verify-only
"$BB" restore "$T/vw.toml" --store "$S" --identity "$T/id.txt" --verify >/dev/null && pass "verify-only restore" || fail "not: verify-only restore"
# wrong key
"$BB" restore "$T/vw.toml" --store "$S" --identity "$T/other.txt" --verify 2>/dev/null && fail "wrong identity decrypted" || pass "wrong identity rejected"

# extract elsewhere and compare
"$BB" restore "$T/vw.toml" --store "$S" --identity "$T/id.txt" --to "$T/extracted" >/dev/null
[ "$(sqlite3 "$T/extracted/db.sqlite3" 'select count(*) from ciphers')" = 4 ] || fail "extracted DB rows"
cmp "$D/attachments/abc/file1" "$T/extracted/attachments/abc/file1" || fail "attachment differs"
[ ! -e "$T/extracted/icon_cache" ] || fail "icon_cache should not be backed up"
"$BB" restore "$T/vw.toml" --store "$S" --identity "$T/id.txt" --to "$T/extracted" 2>/dev/null && fail "extracted into non-empty dir" || pass "refuses non-empty target"
pass "extract matches original"

# disaster: damage live data, then in-place restore
sqlite3 "$D/db.sqlite3" "DELETE FROM ciphers; PRAGMA wal_checkpoint(TRUNCATE);"; rm -rf "$D/attachments"; echo bad > "$D/rsa_key.pem"; echo stale > "$D/db.sqlite3-wal"
"$BB" restore "$T/vw.toml" --store "$S" --identity "$T/id.txt" --data-dir "$D" | tee "$T/out2"
[ "$(sqlite3 "$D/db.sqlite3" 'select count(*) from ciphers')" = 4 ] || fail "restored DB rows"
[ "$(cat "$D/rsa_key.pem")" = "-----KEY-----" ] || fail "rsa key not restored"
[ -f "$D/attachments/abc/file1" ] || fail "attachment not restored"
ls -d "$D".bb-aside-* >/dev/null || fail "old data was not moved aside"
grep -q "healthy" "$T/out2" || fail "health check not reported"
pass "in-place restore: data back, old data moved aside, health checked"

# a corrupt source DB must be rejected and must NOT replace the good backup
BEFORE="$(sha256sum "$S"/*/current-*.bb | cut -d' ' -f1)"
head -c 4096 /dev/urandom > "$D/db.sqlite3"
"$BB" backup "$T/vw.toml" --store "$S" --identity "$T/id.txt" --data-dir "$D" 2>/dev/null && fail "backed up a corrupt DB" || pass "corrupt DB rejected"
AFTER="$(sha256sum "$S"/*/current-*.bb | cut -d' ' -f1)"
[ "$BEFORE" = "$AFTER" ] || fail "good backup was replaced by failed one"
ls "$S"/*/incoming.* 2>/dev/null && fail "temp file left behind" || pass "last good copy untouched, no temp files left"

# a corrupted stored blob must be refused
printf 'x' >> "$S"/*/current-*.bb
"$BB" restore "$T/vw.toml" --store "$S" --identity "$T/id.txt" --verify 2>/dev/null && fail "restored from corrupt blob" || pass "corrupt stored copy refused"
echo "ALL PASSED"
