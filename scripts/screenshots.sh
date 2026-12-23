#!/usr/bin/env bash
# Retake the pictures in docs/screenshots: the real app on a virtual screen, with made-up
# computers, friends and repositories (nothing of yours is read, nothing appears on screen).
# Needs Xvfb, dbus-run-session, git, python3 and `cargo build`.
set -euo pipefail
D="$(cd "$(dirname "$0")/.." && pwd)"
BB="$D/target/debug/bb"; APP="$D/target/debug/bb-app"; OUT="$D/docs/screenshots"
T="$(mktemp -d -t bb-shots.XXXXXX)"
PIDS=""
trap 'for p in $PIDS; do kill $p 2>/dev/null || true; done; sleep 1; rm -rf "$T"' EXIT
export BB_NO_SERVICE=1 BB_LOCAL=1 BB_SETTLE_SECS=1 BB_NO_OPEN=1 BB_FORCE_DESKTOP=1 BB_RELEASE_API=file:///dev/null
export BB_GITHUB_NO_GH=1 BB_GITHUB_API=http://127.0.0.1:47989
export GIT_CONFIG_NOSYSTEM=1 GIT_AUTHOR_NAME=demo GIT_AUTHOR_EMAIL=demo@example.com GIT_COMMITTER_NAME=demo GIT_COMMITTER_EMAIL=demo@example.com
unset DISPLAY WAYLAND_DISPLAY
cat > "$T/bus.conf" <<'X'
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen><policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>
X
wait_for() { for _ in $(seq 1 120); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.25; done; echo "gave up waiting for $2" >&2; return 1; }

mkdir -p "$T/gh"
for r in dotfiles website recipe-app; do
  git init -q -b main "$T/w-$r"; echo "$r" > "$T/w-$r/README"; git -C "$T/w-$r" add .; git -C "$T/w-$r" commit -qm first
  git clone -q --bare "$T/w-$r" "$T/gh/$r.git"
done
cat > "$T/github.py" <<'PY'
import http.server, json, sys
ROOT = sys.argv[1]
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        p = self.path.split("?")[0]
        if p == "/users/demo": body = {"login": "demo", "type": "User"}
        elif p == "/users/demo/repos":
            body = [{"full_name": "demo/" + n, "clone_url": "file://" + ROOT + "/" + n + ".git", "default_branch": "main"}
                    for n in ["dotfiles", "recipe-app", "website"]] if "page=1" in self.path else []
        else: return self.send_error(404)
        b = json.dumps(body).encode(); self.send_response(200); self.send_header("content-length", str(len(b))); self.end_headers(); self.wfile.write(b)
http.server.ThreadingHTTPServer(("127.0.0.1", 47989), H).serve_forever()
PY
python3 -I "$T/github.py" "$T/gh" & PIDS="$PIDS $!"

server() { # name port
  HOME="$T" BB_PAIR_ADDR=127.0.0.1:$2 "$BB" --home "$T/$1" server --name $1 > "$T/$1.out" 2>&1
  HOME="$T" BB_PAIR_ADDR=127.0.0.1:$2 BB_BIND=127.0.0.1:$2 "$BB" --home "$T/$1" run > "$T/$1.log" 2>&1 & PIDS="$PIDS $!"
  wait_for "$T/$1.log" "listening on"
}
code() { grep -o 'bbpair1-[A-Za-z0-9_-]*' "$T/$1.out" | head -1; }
desk() { mkdir -p "$T/$1-home"; HOME="$T/$1-home" BB_BIND=127.0.0.1:$2 "$BB" --home "$T/$1" run > "$T/$1.log" 2>&1 & PIDS="$PIDS $!"; }
app() { # desk script
  env HOME="$T/$1-home" XDG_CONFIG_HOME="$T/$1-home/.config" XDG_CACHE_HOME="$T/$1-home/.cache" XDG_DATA_HOME="$T/$1-home/.local/share" \
    GSETTINGS_BACKEND=memory GDK_BACKEND=x11 GSK_RENDERER=cairo LIBGL_ALWAYS_SOFTWARE=1 GTK_A11Y=none GDK_DEBUG=no-portals \
    BB_BIN="$BB" BB_HOME="$T/$1" BB_APP_JOIN_ADDR="${JOIN:-}" BB_APP_SIZE="${BB_APP_SIZE:-980x700}" BB_APP_DRIVE="$2" \
    DISPLAY=:$(cat "$T/screen-$1") timeout 90 dbus-run-session --config-file="$T/bus.conf" -- "$APP" > "$T/$1.app" 2>&1 || { cat "$T/$1.app" >&2; return 1; }
}
for d in pc sam-pc; do Xvfb -displayfd 3 -screen 0 1280x1000x24 -nolisten tcp 3> "$T/screen-$d" 2>/dev/null & PIDS="$PIDS $!"; wait_for "$T/screen-$d" .; done
server home-server 47981; server sam 47982
desk pc 47983; desk sam-pc 47984
H="$T/pc-home"; mkdir -p "$H/Passwords" "$H/saves"
printf '\x03\xd9\xa2\x9a\x67\xfb\x4b\xb5demo' > "$H/Passwords/main.kdbx"
for i in 1 2 3; do echo "level $i" > "$H/saves/slot$i.sav"; done

app sam-pc "
click start-new
type pair-code=$(code sam)
click pair-go
until Nothing is protected yet
quit"
app pc "
until Set up a new server
shot $OUT/welcome.png
click start-new
until Run this on it
type pair-code=$(code home-server)
click pair-go
until Nothing is protected yet
click protect
until Every password database
shot $OUT/protect.png
click kind-keepass
until Protect
click keepass-go
until keepass-passwords
click protect
click kind-files
type paths=$H/saves
click add-go
until only on your own server
click protect
click kind-github
type account=demo
click all-repos
click show-repos
until recipe-app
click demo/dotfiles
click demo/website
wait 1
shot $OUT/github-repos.png
click add-go
until github
wait 5
quit"
app pc "
until only on your own server
click nav-friends
click invite
until Waiting for them
dump $T/invite.txt
until Copies are in place
until 3 of 3 of yours at sam
quit" & A=$!
wait_for "$T/invite.txt" bbinv1-
INV="$(grep -o 'bbinv1-[A-Za-z0-9_-]*' "$T/invite.txt" | head -1)"
JOIN=127.0.0.1:47981 app sam-pc "
click nav-friends
click join
type invite-code=$INV
type my-name=sam
click join-go
until You're in
until Connected to
quit" & B=$!
wait_for "$T/sam-pc.app" "drive: until You're in"
"$BB" --home "$T/home-server" node member-addr sam 127.0.0.1:47982 >/dev/null
wait $B; wait $A
app pc "
until Everything is safe
wait 3
shot $OUT/home.png
quit"
echo "Pictures are in docs/screenshots"
