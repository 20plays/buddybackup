#!/usr/bin/env bash
# Sign and publish a release that CI built as a draft. Run on your own machine, where the
# signing key lives (never on GitHub):
#
#   scripts/sign-release.sh v0.3.0
#
# It downloads the draft's binaries, checks their checksums, signs them with your key, uploads
# the signatures and publishes the release. Until it is published, no machine sees it; once it
# is, every machine updates itself (each after its own random wait of up to 12 hours).
set -euo pipefail
TAG="${1:?usage: $0 vX.Y.Z}"
KEY="${BB_SIGNING_KEY:-$HOME/.config/buddybackup-release/release.key}"
REPO="${BB_REPO:-20plays/buddybackup}"
[ -f "$KEY" ] || { echo "no signing key at $KEY (set BB_SIGNING_KEY)" >&2; exit 1; }
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT

gh release view "$TAG" --repo "$REPO" --json isDraft -q .isDraft | grep -qx true \
  || { echo "$TAG is not a draft release (already published, or CI hasn't finished)" >&2; exit 1; }
gh release download "$TAG" --repo "$REPO" -D "$W" -p 'bb-*-linux' -p 'bb-*-linux.sha256'
( cd "$W" && for s in bb-*-linux.sha256; do sha256sum -c "$s"; done )

# Sign with the binary for this computer from the release itself: it carries the trusted key,
# so it refuses a key machines wouldn't accept, and it proves the build runs.
SELF="$W/bb-$(uname -m)-linux"; chmod +x "$SELF"
"$SELF" release sign --key "$KEY" --tag "$TAG" "$W"/bb-*-linux
"$SELF" release verify --tag "$TAG" "$W"/bb-*-linux

gh release upload "$TAG" --repo "$REPO" --clobber "$W"/bb-*-linux.sig
gh release edit "$TAG" --repo "$REPO" --draft=false --latest
echo "Published $TAG. Machines will pick it up within the next 12 hours or so."
