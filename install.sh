#!/bin/sh
# buddybackup installer (Linux). One command, start to finish:
#
#   curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh
#       installs `bb` and sets this computer up (keys, storage for friends, background service)
#
#   curl -fsSL .../install.sh | sh -s -- connect --key age1pq1... --node bbenr1-...
#       installs `bb` and connects a server/container to your controller (the page makes this line)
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

if [ "$(id -u)" = 0 ]; then DEST=/usr/local/bin; else DEST="$HOME/.local/bin"; fi
mkdir -p "$DEST"

if [ -n "${BB_VERSION:-}" ]; then URL="$BASE/download/$BB_VERSION"; else URL="$BASE/latest/download"; fi
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
fetch() { if command -v curl >/dev/null 2>&1; then curl -fsSL "$1" -o "$2"; elif command -v wget >/dev/null 2>&1; then wget -qO "$2" "$1"; else die "need curl or wget."; fi; }

echo "Downloading bb ($ARCH)..."
fetch "$URL/bb-$ARCH-linux" "$TMP/bb" || die "download failed: $URL/bb-$ARCH-linux"
fetch "$URL/bb-$ARCH-linux.sha256" "$TMP/bb.sha256" || die "couldn't fetch the checksum"
WANT="$(cut -d' ' -f1 "$TMP/bb.sha256")"
if command -v sha256sum >/dev/null 2>&1; then GOT="$(sha256sum "$TMP/bb" | cut -d' ' -f1)"; else GOT="$(shasum -a 256 "$TMP/bb" | cut -d' ' -f1)"; fi
[ "$WANT" = "$GOT" ] || die "checksum mismatch; not installing."
chmod 755 "$TMP/bb"
"$TMP/bb" selftest >/dev/null 2>&1 || die "the downloaded program doesn't run on this machine."
mv "$TMP/bb" "$DEST/bb"
echo "Installed $DEST/bb"
case ":$PATH:" in *":$DEST:"*) ;; *) echo "Note: $DEST is not on your PATH; add it, or use the full path."; PATH="$DEST:$PATH"; export PATH ;; esac

if [ "$#" -eq 0 ]; then exec "$DEST/bb" setup; fi
exec "$DEST/bb" "$@"
