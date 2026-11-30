#!/usr/bin/env bash
# Replay the parity fixtures in noa and in a real xterm, and diff the results.
#
#   scripts/parity-oracle.sh                                  # every fixture
#   scripts/parity-oracle.sh -v tests/parity/fixtures/rep.txt # some, with diffs
#
# Needs xterm, and an X display: when DISPLAY is unset the run goes through
# xvfb-run (Xvfb). On macOS that means XQuartz's xterm and Xvfb. Arguments are
# passed to the `parity-oracle` binary; see tests/parity/README.md for what it
# compares and how a divergence is declared.
#
# Exit status: 0 = every fixture matches xterm or diverges as declared,
# 1 = an undeclared or stale divergence or a case error, 2 = cannot run.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if ! command -v xterm >/dev/null 2>&1; then
  echo "parity-oracle: xterm is not installed; nothing was compared" >&2
  exit 2
fi

cargo build --quiet -p noa-parity --bin parity-oracle
BIN="$(cargo metadata --format-version 1 --no-deps \
  | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')/debug/parity-oracle"

if [[ -n "${DISPLAY:-}" ]]; then
  exec "$BIN" "$@"
fi
if ! command -v xvfb-run >/dev/null 2>&1; then
  echo "parity-oracle: DISPLAY is unset and xvfb-run is not installed; nothing was compared" >&2
  exit 2
fi
# xvfb-run can replace the program's exit status with its own when it fails
# to clean up its temporary directory, so carry the status in a file.
STATUS="$(mktemp)"
trap 'rm -f "$STATUS"' EXIT
xvfb-run -a sh -c '"$@"; echo $? > "$0"' "$STATUS" "$BIN" "$@" || true
code="$(cat "$STATUS")"
exit "${code:-2}"
