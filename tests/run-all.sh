#!/usr/bin/env bash
# Every end-to-end test at once (they use separate folders and ports). Prints one line per
# test, and the log of any that failed. `tests/run-all.sh group desktop` runs only those.
set -uo pipefail
cd "$(dirname "$0")"
[ $# -gt 0 ] || set -- local m2 m3 m4 update recover group github resend extra desktop container devices trust runit app
L="$(mktemp -d -t bb-tests.XXXXXX)"; trap 'rm -rf "$L"' EXIT
declare -A P
for t in "$@"; do ./e2e-$t.sh > "$L/$t.log" 2>&1 & P[$t]=$!; done
bad=0
for t in "$@"; do
  if wait "${P[$t]}"; then echo "ok    $t ($(grep -c '^  ok:' "$L/$t.log") checks)"
  else bad=1; echo "FAIL  $t"; tail -n 25 "$L/$t.log" | sed 's/^/      /'; fi
done
exit $bad
