#!/usr/bin/env bash
# The desktop app itself, pressed and read by a script on a virtual screen (nothing appears on
# the real one): first run with a code, all KeePass databases, a friend joining and both sides
# seeing it, the words, a restore, and getting back in after the computer was wiped.
# SHOTS=<folder> keeps pictures of every step.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
D="$(cd "$(dirname "$0")/.." && pwd)"
BB="${BB:-$D/target/debug/bb}"; APP="${APP:-$D/target/debug/bb-app}"
for x in Xvfb dbus-run-session; do command -v $x >/dev/null || { echo "SKIPPED: needs $x"; exit 0; }; done
[ -x "$APP" ] || { echo "SKIPPED: build it first (cargo build -p bb-app)"; exit 0; }
T="$(mktemp -d -t bb-app.XXXXXX)"; SHOTS="${SHOTS:-$T/shots}"; mkdir -p "$SHOTS"
# A bus of its own that can't start anything: no desktop helpers left behind.
cat > "$T/bus.conf" <<'X'
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen><policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>
X
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; for p in $PIDS; do i=0; while kill -0 $p 2>/dev/null && [ $i -lt 20 ]; do sleep 0.25; i=$((i+1)); done; done; [ -n "${KEEP:-}" ] && echo "kept $T" || rm -rf "$T"' EXIT
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
unset DISPLAY WAYLAND_DISPLAY
export BB_NO_OPEN=1 BB_LOCAL=1 BB_NO_SERVICE=1 BB_SETTLE_SECS=2 BB_SCHED_TICK=1 BB_WATCH_QUIET=1 BB_WATCH_GAP=0 BB_VERIFY_FIRST=3
export BB_RELEASE_API=file:///dev/null # asks nobody outside
wait_for() { for i in $(seq 1 80); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.25; done; return 1; }
server() { # name port
  HOME="$T" BB_PAIR_ADDR=127.0.0.1:$2 "$BB" --home "$T/$1" server --name $1 > "$T/$1.out" 2>&1 || { cat "$T/$1.out"; fail "server $1"; }
  HOME="$T" BB_PAIR_ADDR=127.0.0.1:$2 BB_BIND=127.0.0.1:$2 "$BB" --home "$T/$1" run > "$T/$1.log" 2>&1 & PIDS="$PIDS $!"
  wait_for "$T/$1.log" "listening on" || fail "$1 start"
}
code() { grep -o 'bbpair1-[A-Za-z0-9_-]*' "$T/$1.out" | head -1; }
desk() { mkdir -p "$T/$1-home"; HOME="$T/$1-home" BB_BIND=127.0.0.1:$2 "$BB" --home "$T/$1" run > "$T/$1.log" 2>&1 & eval "RUN_$1=$!"; PIDS="$PIDS $!"; }
# app <desk> <script>: run the app through those steps
app() {
  env HOME="$T/$1-home" XDG_CONFIG_HOME="$T/$1-home/.config" XDG_CACHE_HOME="$T/$1-home/.cache" XDG_DATA_HOME="$T/$1-home/.local/share" \
    GSETTINGS_BACKEND=memory GDK_BACKEND=x11 GSK_RENDERER=cairo LIBGL_ALWAYS_SOFTWARE=1 GTK_A11Y=none GDK_DEBUG=no-portals ${THEME:+ADW_DEBUG_COLOR_SCHEME=$THEME} \
    BB_BIN="$BB" BB_HOME="$T/$1" BB_APP_JOIN_ADDR="${JOIN:-}" BB_APP_PAIR_ADDR="${PAIR:-}" BB_APP_DRIVE="$2" \
    DISPLAY=:$(cat "$T/screen-$1") timeout 90 dbus-run-session --config-file="$T/bus.conf" -- "$APP" > "$T/$1.app" 2>&1 || { cat "$T/$1.app" >&2; return 1; }
  # GTK's own complaints are bugs of ours.
  if grep -E "bb-app:[0-9]+\): .*(CRITICAL|WARNING)" "$T/$1.app" >&2; then return 1; fi
}

# One virtual screen per desk, for the whole test (it picks its own free number).
for d in pc fpc; do Xvfb -displayfd 3 -screen 0 1280x1000x24 -nolisten tcp 3> "$T/screen-$d" 2>/dev/null & PIDS="$PIDS $!"; done
wait_for "$T/screen-pc" . && wait_for "$T/screen-fpc" . || fail "virtual screens"
server srv 47871 & S1=$!; server fri 47872 & S2=$!; wait $S1 && wait $S2 || fail "servers"
# (started in subshells: find the daemons again to stop them later)
for h in srv fri; do PIDS="$PIDS $(pgrep -f -- "--home $T/$h run" || true)"; done
desk pc 47873; desk fpc 47874
H="$T/pc-home"; kdbx() { mkdir -p "$(dirname "$1")"; printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5%s' "$2" > "$1"; }
kdbx "$H/Passwords/main.kdbx" the-real-one; kdbx "$H/Sync/work.kdbx" two
mkdir -p "$H/saves"; echo level-9 > "$H/saves/a.sav"
WORDS="$(cat "$T/srv/recovery-phrase.txt")"

echo "== the first minutes"
app fpc "
click start-new
type pair-code=$(code fri)
click pair-go
until Nothing is protected yet
quit" & FD=$!
app pc "
until Set up a new server
shot $SHOTS/01-welcome.png
click start-new
until Run this on it
shot $SHOTS/02-new-server.png
type pair-code=nonsense
click pair-go
until Paste the whole code
type pair-code=$(code srv)
click pair-go
until Nothing is protected yet
until Write down your 24 words
shot $SHOTS/03-empty-home.png
click phrase
until 12
wait 1
shot $SHOTS/04-words.png
dump $T/words.txt
click words-ok
click words-done
gone Write down your 24 words
click protect
until Every password database
shot $SHOTS/05-protect.png
click kind-keepass
until Protect all 2
shot $SHOTS/06-keepass-all.png
click keepass-go
until keepass-passwords
until keepass-sync
click protect
click kind-files
type paths=$H/saves
wait 1
shot $SHOTS/07-files.png
click add-go
until only on your own server
wait 5
shot $SHOTS/08-own-server-only.png
quit" && pass "connects with the server's code and says plainly what isn't safe yet" || fail "first run"
for w in $WORDS; do grep -qx "$w" "$T/words.txt" || fail "word $w not shown"; done; pass "shows all 24 words"
wait_for "$T/pc.log" . || true

echo "== a friend joins, and both sides see it happen"
wait $FD || fail "friend's desktop"
app pc "
until only on your own server
click nav-friends
until No friends yet
shot $SHOTS/09-no-friends.png
click invite
until Waiting for them
dump $T/invite.txt
shot $SHOTS/10-invite-waiting.png
until fri joined
shot $SHOTS/11-invite-joined.png
until Copies are in place
until 3 of 3 of yours at fri
shot $SHOTS/12-invite-done.png
quit" & A=$!
wait_for "$T/invite.txt" bbinv1- || { wait $A || true; fail "no invite"; }
INV="$(grep -o 'bbinv1-[A-Za-z0-9_-]*' "$T/invite.txt" | head -1)"
JOIN=127.0.0.1:47871 app fpc "
click nav-friends
click join
type invite-code=$INV
type my-name=fri
shot $SHOTS/13-join.png
click join-go
until You're in
until Connected to
shot $SHOTS/14-joined.png
quit" & B=$!
wait_for "$T/fpc.app" "drive: until You're in" || { cat "$T/fpc.app"; fail "join"; }
# On loopback nothing can look addresses up: tell the inviter the friend's, as discovery would.
"$BB" --home "$T/srv" node member-addr fri 127.0.0.1:47872 >/dev/null
wait $B || fail "friend's side"; wait $A || fail "inviter's side"
pass "the inviter sees the friend arrive and copies land; the friend sees the connection"

echo "== every page, wide, dark and narrow"
app pc "
until Everything is safe
wait 3
shot $SHOTS/20-home-safe.png
click check-now
until Checked just now
shot $SHOTS/21-checked.png
quit" || fail "home"
pass "says everything is safe once it is, and checks on request"
PAGES="
until Everything is safe
click item-keepass-passwords
until Would it work?
shot $SHOTS/22-item@.png
click contents
until main.kdbx
shot $SHOTS/23-contents@.png
click nav-friends
until Your group
shot $SHOTS/24-friends@.png
click nav-devices
until Devices in control
until The one you're using
shot $SHOTS/25-devices@.png
click nav-activity
until Today
click activity-friends
wait 1
shot $SHOTS/26-friends@.png
click activity-me
wait 1
click activity-all
until Today
shot $SHOTS/26-activity@.png
click nav-settings
until Getting back in
shot $SHOTS/27-settings@.png
quit"
THEME=prefer-dark app pc "${PAGES//@/-dark}" || fail "pages"
BB_APP_SIZE=400x780 app pc "
until Everything is safe
shot $SHOTS/28-home-narrow.png
click item-keepass-passwords
until Would it work?
shot $SHOTS/29-item-narrow.png
quit" || fail "narrow"
pass "every page opens without a complaint from the toolkit"

app pc "
until Everything is safe
click nav-devices
until The one you're using
click add-extra
until sh -s -- extra --code bbext1-
shot $SHOTS/37-extra.png
quit" && pass "offers the command for an extra server" || fail "extra server"

app pc "
until Everything is safe
click nav-devices
until The one you're using
open computer-srv
until Name
wait 1
click check
wait 2
until version
until Name
shot $SHOTS/36-computer-open.png
click nav-settings
until Space each friend may use
more space
click test-alert
wait 7
dump $T/settings.txt
press Save
until 3.0 GB
quit" || fail "state kept"
grep -qx 3 "$T/settings.txt" && pass "a page being refreshed keeps what is open and what isn't saved yet" || fail "unsaved value lost"

echo "== closing the window doesn't cut work short"
printf '%s\n' '{"id":1,"do":{"op":"restore","machine":"this computer","item":"files","to":"'"$T/closed"'"}}' | HOME="$T/pc-home" "$BB" --home "$T/pc" api > "$T/api.out" || fail "api"
grep -q '"id":1,"result"' "$T/api.out" && [ -n "$(find "$T/closed" -name a.sav)" ] && pass "what was started is finished" || { cat "$T/api.out"; fail "cut short"; }

echo "== a restore from the app"
app pc "
until Everything is safe
click item-keepass-passwords
click restore
until never overwritten
type to=$T/got
shot $SHOTS/30-restore.png
click restore-folder
until Your files are back
quit" && grep -q the-real-one "$T/got/main.kdbx" && pass "gets a database back into a folder" || fail "restore"

echo "== the computer is wiped"
kill $RUN_pc; while kill -0 $RUN_pc 2>/dev/null; do sleep 0.2; done; rm -rf "$T/pc" "$T/pc-home"
desk pc 47873
PAIR=127.0.0.1:47871 app pc "
click start-old
type words=one two three
click words-go
until That's 3 of 24 words
shot $SHOTS/31-get-back-in.png
type words=$WORDS
click words-go
until replacing an earlier one
wait 2
shot $SHOTS/32-take-over.png
click replace:$(hostname)
until Take the place of
shot $SHOTS/33-take-over-ask.png
press Take its place
until This computer took over 3 things
until Get the files back
shot $SHOTS/34-waiting-for-files.png
click item-keepass-passwords
click restore
until Get keepass-passwords back
shot $SHOTS/35-restore-after-reset.png
click restore-folder
until Your files are back
press OK
until Back up now
click nav-home
click item-files
click restore
click restore-place
press Replace it
until Your files are back
press OK
quit" && pass "the 24 words get back in, and this computer takes the old one's place" || fail "back in"
grep -q the-real-one "$T/pc-home/Passwords/main.kdbx" && grep -q level-9 "$T/pc-home/saves/a.sav" && pass "its files are back where they were" || fail "files after reset"
echo "== opening it from the menu"
# A release as published: bb 0.9.9 (this one, relabelled) and the app, signed under its own name.
A=$(uname -m); REL="$T/rel/download/v0.9.9"; mkdir -p "$REL" "$T/bin"
python3 - "$BB" "$T/bin/bb" <<'P'
import sys
b=bytearray(open(sys.argv[1],"rb").read()); i=b.index(b"@@bbver:"+b"0.1.0"); b[i+8:i+13]=b"0.9.9"; open(sys.argv[2],"wb").write(b)
P
chmod +x "$T/bin/bb"
export BB_RELEASE_PUBKEY="$("$BB" release keygen --out "$T/k" | tail -1)" BB_RELEASE_URL="file://$T/rel"
cp "$APP" "$REL/bb-app_$A-linux"; (cd "$REL" && sha256sum bb-app_$A-linux > bb-app_$A-linux.sha256)
printf '#!/bin/sh\necho "$1" > "%s/browser"\n' "$T" > "$T/bin/xdg-open"; chmod +x "$T/bin/xdg-open"
open() { rm -f "$T/opened"; env -u BB_NO_OPEN PATH="$T/bin:$PATH" HOME="$T/fpc-home" GSETTINGS_BACKEND=memory GDK_BACKEND=x11 GSK_RENDERER=cairo GDK_DEBUG=no-portals GTK_A11Y=none \
  BB_APP_DRIVE="
until Nothing is protected yet
dump $T/opened
quit" DISPLAY=:$(cat "$T/screen-fpc") timeout 60 dbus-run-session --config-file="$T/bus.conf" -- sh -c '"$0" --home "$1" open; i=0; while [ ! -s "$2/opened" ] && [ ! -s "$2/browser" ] && [ $i -lt 100 ]; do sleep 0.2; i=$((i+1)); done; sleep 0.5' "$T/bin/bb" "$T/fpc" "$T" > "$T/open.out" 2>&1; }
open; grep -q "browser instead.*no signature" "$T/open.out" && [ ! -e "$T/opened" ] && grep -q "http://127" "$T/browser" && [ ! -e "$T/fpc/app/0.9.9/bb-app" ] && pass "an unsigned app isn't run; the page in the browser opens instead, saying why" || { cat "$T/open.out"; fail "unsigned"; }
PIDS="$PIDS $(pgrep -f -- "--home $T/fpc ui" || true)"
# bb's signature must not pass for the app's, nor the other way round.
cp "$REL/bb-app_$A-linux" "$REL/bb-$A-linux"; "$BB" release sign --key "$T/k" --tag v0.9.9 "$REL/bb-$A-linux" >/dev/null; mv "$REL/bb-$A-linux.sig" "$REL/bb-app_$A-linux.sig"
rm -f "$T/browser"; open; [ ! -e "$T/opened" ] && grep -q "isn't signed" "$T/open.out" && pass "a signature made for bb doesn't count for the app" || { cat "$T/open.out"; fail "wrong name"; }
"$BB" release sign --key "$T/k" --tag v0.9.9 "$REL/bb-app_$A-linux" >/dev/null
rm -f "$T/browser"; open; grep -q "Nothing is protected yet" "$T/opened" && [ ! -e "$T/browser" ] && [ ! -e "$T/fpc/app-note.txt" ] && pass "bb open fetches the signed app for its version and shows it" || { cat "$T/open.out"; fail "open"; }
echo ALL PASSED
