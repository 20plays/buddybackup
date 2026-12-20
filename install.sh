#!/bin/sh
# buddybackup installer (Linux). One command, start to finish:
#
#   curl -fsSL .../install.sh | sh   (a desktop: opens the app)
#       installs `bb`, starts it in the background and opens the app
#
#   curl -fsSL .../install.sh | sh -s -- server   (your always-on server: prints the code for the app)
#
#   curl -fsSL .../install.sh | sh -s -- connect --key age1pq1... --node bbenr1-...
#       installs `bb` and connects a server/container to your controller (the page makes this line)
#
#   curl -fsSL .../install.sh | sh -s -- recover --ticket bbrec1-...
#       rebuilds a lost server from your 24 words (it asks for them) and a friend's recovery ticket
#
# Anything after `--` is passed to `bb`. Set BB_VERSION=v0.1.0 to pin a release.
set -eu

REPO="${BB_REPO:-20plays/buddybackup}"
BASE="${BB_RELEASE_URL:-https://github.com/$REPO/releases}"

die() { echo "install: $*" >&2; exit 1; }
[ "$(uname -s)" = "Linux" ] || die "buddybackup supports Linux only."
case "$(uname -m)" in
  x86_64|amd64) ARCH=x86_64 ;;
  aarch64|arm64) ARCH=aarch64 ;;
  *) die "no build for $(uname -m) (have x86_64 and aarch64)." ;;
esac

if [ "$(id -u)" = 0 ]; then
  # A desktop install as root would run without your desktop session (no app, no menu entry).
  [ "$#" -gt 0 ] || die "run this without sudo on your desktop. (On a server: add \`-s -- server\`.)"
  DEST=/usr/local/bin
else
  DEST="$HOME/.local/bin"
fi
mkdir -p "$DEST"

if [ -n "${BB_VERSION:-}" ]; then URL="$BASE/download/$BB_VERSION"; else URL="$BASE/latest/download"; fi
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
fetch() { if command -v curl >/dev/null 2>&1; then curl -fsSL "$1" -o "$2"; elif command -v wget >/dev/null 2>&1; then wget -qO "$2" "$1"; else die "need curl or wget."; fi; }

echo "Installing Buddybackup..."
fetch "$URL/bb-$ARCH-linux" "$TMP/bb" || die "download failed: $URL/bb-$ARCH-linux"
fetch "$URL/bb-$ARCH-linux.sha256" "$TMP/bb.sha256" || die "couldn't fetch the checksum"
WANT="$(cut -d' ' -f1 "$TMP/bb.sha256")"
if command -v sha256sum >/dev/null 2>&1; then GOT="$(sha256sum "$TMP/bb" | cut -d' ' -f1)"; else GOT="$(shasum -a 256 "$TMP/bb" | cut -d' ' -f1)"; fi
[ "$WANT" = "$GOT" ] || die "checksum mismatch; not installing."
chmod 755 "$TMP/bb"
"$TMP/bb" selftest >/dev/null 2>&1 || die "the downloaded program doesn't run on this machine."
mv "$TMP/bb" "$DEST/bb"
case ":$PATH:" in
  *":$DEST:"*) ;;
  *) if [ "$#" -eq 0 ]; then echo "Note: $DEST isn't on your PATH; to type \`bb\` in a terminal, add it (the app doesn't need this)."; fi ;;
esac
PATH="$DEST:$PATH"; export PATH

if [ "$#" -eq 0 ]; then exec "$DEST/bb" setup; fi
exec "$DEST/bb" "$@"
