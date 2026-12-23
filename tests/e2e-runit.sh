#!/usr/bin/env bash
# runit (Void Linux): the background service, with real runit tools (busybox's) in a sandbox laid
# out like Void: /run/runit, /etc/sv, /var/service, no systemd. Skipped where bwrap or busybox's
# runit tools are missing.
set -euo pipefail
# Like grep, but -q reads all of its input: leaving early would break the pipe of the command
# before it, which then fails (seen on slow machines).
grep() { local -; set -o pipefail; case "$1" in -q*) local f="-${1#-q}"; shift; if [ "$f" = - ]; then command grep "$@" | cat > /dev/null; else command grep "$f" "$@" | cat > /dev/null; fi;; *) command grep "$@";; esac; }
cd "$(dirname "$0")/.."
BB="$(realpath "${BB:-target/debug/bb}")"
if [ -z "${IN_BOX:-}" ]; then
  command -v bwrap >/dev/null && busybox --list 2>/dev/null | grep -qx runsvdir || { echo "  skipped: needs bwrap and busybox with runit tools"; echo "ALL PASSED"; exit 0; }
  T="$(mktemp -d -t bb-runit.XXXXXX)"; trap 'rm -rf "$T"' EXIT
  mkdir -p "$T"/{bin,sv,live,run,home,log}; for a in runsvdir runsv sv chpst svlogd; do ln -s "$(command -v busybox)" "$T/bin/$a"; done
  mkdir "$T/run/runit"; cp "$BB" "$T/bin/bb"; cp "$0" "$T/bin/test.sh" 2>/dev/null || cp tests/e2e-runit.sh "$T/bin/test.sh"
  # In its own PID space, so nothing outlives the sandbox and the host's processes aren't seen.
  # Root's service folders don't exist on this machine: a throwaway /etc and /var stand in.
  box() { bwrap --unshare-user --uid $1 --gid $1 --unshare-pid --die-with-parent --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 --symlink usr/bin /sbin \
    --proc /proc --dev /dev --tmpfs /tmp --tmpfs /etc --ro-bind /etc/passwd /etc/passwd --ro-bind /etc/ld.so.cache /etc/ld.so.cache --dir /etc/sv --tmpfs /var --dir /var/service --dir /var/log  \
    --bind "$T/run" /run --bind "$T/home" /home/void --bind "$T/bin" /opt/bin --setenv PATH /opt/bin:/usr/bin --setenv HOME /home/void --setenv IN_BOX 1 --setenv BB /opt/bin/bb --unsetenv DISPLAY --unsetenv WAYLAND_DISPLAY --chdir / \
    bash /opt/bin/test.sh; }
  box 0 && rm -rf "$T"/home/* "$T"/home/.[a-z]* && box 1000 && echo "ALL PASSED"; exit
fi
BB=/opt/bin/bb
pass() { echo "  ok: $*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
export BB_LOCAL=1 BB_NO_OPEN=1
until_ok() { for i in $(seq 1 60); do eval "$1" >/dev/null 2>&1 && return 0; sleep 0.25; done; return 1; }
[ ! -d /run/systemd ] || fail "test setup: systemd visible"
if [ "$(id -u)" != 0 ]; then
  echo "== a desktop user without root"
  bb service install > /tmp/out 2>&1 || { cat /tmp/out; fail "install"; }
  until_ok '[ -s ~/.bb/run.lock ] && kill -0 $(cat ~/.bb/run.lock)' && pass "it runs right away" || fail "not running"
  grep -q "Exec=\"/opt/bin/bb\" --home \"/home/void/.bb\" run" ~/.config/autostart/buddybackup-run.desktop && pass "and at each desktop login" || fail "autostart"
  grep -q "sudo '/opt/bin/bb' --home '/home/void/.bb' service install" /tmp/out && pass "it says the one command that makes it start at boot" || { cat /tmp/out; fail "advice"; }
  P="$(cat ~/.bb/run.lock)"; bb service uninstall >/dev/null; ! kill -0 "$P" 2>/dev/null && [ ! -e ~/.config/autostart/buddybackup-run.desktop ] && pass "removing it stops it" || fail "uninstall"
  echo "== a user with their own runit services"
  mkdir -p ~/service; runsvdir ~/service &
  sleep 0.5; bb service install > /tmp/out 2>&1 || { cat /tmp/out; fail "user runit"; }
  sv status ~/service/buddybackup | grep -q "^run:" && [ ! -e ~/.config/autostart/buddybackup-run.desktop ] && pass "it joins them" || fail "user service"
  exit 0
fi
runsvdir -P /var/service & SVPID=$!

echo "== a server set up on Void, as root"
bb --home /home/void/srv server --name voidbox > /tmp/out 2>&1 || { cat /tmp/out; fail "bb server"; }
grep -q "starts at boot" /tmp/out && grep -q bbpair1- /tmp/out && pass "one command: service installed, code printed" || { cat /tmp/out; fail "server output"; }
[ "$(readlink /var/service/buddybackup)" = /etc/sv/buddybackup ] && sv status /var/service/buddybackup | grep -q "^run:" && pass "runit runs it" || fail "sv status"
P1="$(cat /home/void/srv/run.lock)"; kill -0 "$P1" || fail "not running"
kill -9 "$P1"; until_ok '[ "$(cat /home/void/srv/run.lock)" != "'$P1'" ] && sv status /var/service/buddybackup | grep -q ^run:' && pass "killed, it comes back by itself" || fail "not restarted"
until_ok 'grep -rq "running roles" /var/log/buddybackup' && pass "its messages are logged" || { ls -R /var/log; fail "log"; }
P2="$(cat /home/void/srv/run.lock)"
bb --home /home/void/srv service install > /tmp/out 2>&1 || { cat /tmp/out; fail "install again"; }
until_ok '[ "$(cat /home/void/srv/run.lock)" != "'$P2'" ]' && sv status /var/service/buddybackup | grep -q "^run:" && pass "installing again restarts it with the new program" || fail "reinstall"

echo "== only one at a time"
bb --home /home/void/srv run > /tmp/second 2>&1 & S=$!
until_ok 'grep -q "already running" /tmp/second' && pass "a second one waits instead of fighting over the same folder" || { cat /tmp/second; fail "two at once"; }
kill $S

echo "== removing it"
bb --home /home/void/srv service uninstall >/dev/null && [ ! -e /var/service/buddybackup ] && [ ! -e /etc/sv/buddybackup ] && until_ok '! kill -0 $(cat /home/void/srv/run.lock)' && pass "gone, and stopped" || fail "uninstall"
[ -s /home/void/srv/secret.key ] && [ -s /home/void/srv/identity.txt ] && pass "keys untouched" || fail "keys lost"

echo "== restores stop and start an app with sv"
mkdir -p /etc/sv/vaultwarden /home/void/vw /home/void/st; printf '#!/bin/sh\nexec sleep 1000\n' > /etc/sv/vaultwarden/run; chmod +x /etc/sv/vaultwarden/run; ln -s /etc/sv/vaultwarden /var/service/
until_ok 'sv status /var/service/vaultwarden | grep -q ^run:' || fail "fake app"
export SVDIR=/var/service
cat > /tmp/vw.toml <<'T'
[plugin]
name = "vw"
version = 1
description = "t"
[source]
data_dir = "/home/void/vw"
include = ["config.json"]
[restore]
stop = "systemctl stop vaultwarden"
start = "systemctl start vaultwarden"
health = "true"
T
echo one > /home/void/vw/config.json
PUB="$(bb keygen --out /home/void/id.txt | sed -n 's/^Public key.*: //p')"
bb --home /home/void/a agent init --store /home/void/st --identity /home/void/id.txt >/dev/null
bb --home /home/void/a agent add-item vw --plugin /tmp/vw.toml >/dev/null
BB_BIND=127.0.0.1:47899 bb --home /home/void/a run > /tmp/a.log 2>&1 &
until_ok 'grep -q "listening on" /tmp/a.log' || { cat /tmp/a.log; fail "agent"; }
bb --home /home/void/c ctl enroll "$(bb --home /home/void/a agent ticket 2>/dev/null)" --name a --addr 127.0.0.1:47899 >/dev/null
bb --home /home/void/c ctl backup a vw >/dev/null || fail "backup"
APP="$(sv status /var/service/vaultwarden | grep -o 'pid [0-9]*')"; echo two > /home/void/vw/config.json
bb --home /home/void/c ctl restore a vw > /tmp/out 2>&1 || { cat /tmp/out; fail "restore"; }
[ "$(cat /home/void/vw/config.json)" = one ] || fail "content"
until_ok 'sv status /var/service/vaultwarden | grep -q ^run:' && [ "$(sv status /var/service/vaultwarden | grep -o 'pid [0-9]*')" != "$APP" ] && pass "the app was stopped, restored and started again" || fail "app not restarted"
