#!/usr/bin/env bash
# Replay the parity fixtures in noa and in a real xterm, and diff the results.
#
#   scripts/parity-oracle.sh                                  # every fixture vs xterm
#   scripts/parity-oracle.sh --reference ghostty              # every fixture vs Ghostty
#   scripts/parity-oracle.sh -v tests/parity/fixtures/rep.txt # some, with diffs
#
# xterm: needs xterm, and an X display: when DISPLAY is unset the run goes
# through xvfb-run (Xvfb). On macOS that means XQuartz's xterm and Xvfb.
#
# Ghostty (`--reference ghostty`): needs node and npm. The script fetches the
# pinned `ghostty-web` npm package (Ghostty's VT core compiled to wasm) into
# target/parity-ghostty, checks it against the pinned sha512, and runs it
# through tests/parity/ghostty/driver.mjs. Nothing of it is committed.
#
# Other arguments are passed to the `parity-oracle` binary; see
# tests/parity/README.md for what it compares and how a divergence is
# declared.
#
# Exit status: 0 = every fixture matches the reference or diverges as
# declared, 1 = an undeclared or stale divergence or a case error,
# 2 = cannot run.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

# The Ghostty reference build. Bump both together; the integrity is npm's
# `dist.integrity` for that version (`npm view ghostty-web@<v> dist.integrity`).
GHOSTTY_WEB_VERSION="0.4.0"
GHOSTTY_WEB_INTEGRITY="sha512-0puDBik2qapbD/QQBW9o5ZHfXnZBqZWx/ctBiVtKZ6ZLds4NYb+wZuw1cRLXZk9zYovIQ908z3rvFhexAvc5Hg=="

reference=xterm
prev=""
for arg in "$@"; do
  if [[ "$prev" == "--reference" ]]; then reference="$arg"; fi
  prev="$arg"
done

target_dir() {
  cargo metadata --format-version 1 --no-deps \
    | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])'
}

if [[ "$reference" == "ghostty" ]]; then
  for tool in node npm; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      echo "parity-oracle: $tool is not installed; nothing was compared" >&2
      exit 2
    fi
  done
  cargo build --quiet -p noa-parity --bin parity-oracle
  TARGET="$(target_dir)"
  CACHE="$TARGET/parity-ghostty/ghostty-web-$GHOSTTY_WEB_VERSION"
  WASM="$CACHE/package/ghostty-vt.wasm"
  if [[ ! -f "$WASM" ]]; then
    rm -rf "$CACHE"
    mkdir -p "$CACHE"
    if ! (cd "$CACHE" && npm pack --silent "ghostty-web@$GHOSTTY_WEB_VERSION" >/dev/null); then
      echo "parity-oracle: cannot fetch ghostty-web@$GHOSTTY_WEB_VERSION from npm; nothing was compared" >&2
      exit 2
    fi
    TGZ="$CACHE/ghostty-web-$GHOSTTY_WEB_VERSION.tgz"
    actual="sha512-$(openssl dgst -sha512 -binary "$TGZ" | base64 | tr -d '\n')"
    if [[ "$actual" != "$GHOSTTY_WEB_INTEGRITY" ]]; then
      echo "parity-oracle: ghostty-web tarball integrity mismatch ($actual); nothing was compared" >&2
      rm -rf "$CACHE"
      exit 2
    fi
    tar -xzf "$TGZ" -C "$CACHE" package/ghostty-vt.wasm
  fi
  exec "$TARGET/debug/parity-oracle" \
    --ghostty-wasm "$WASM" \
    --ghostty-label "ghostty-web $GHOSTTY_WEB_VERSION (Ghostty VT core, wasm)" \
    "$@"
fi

if ! command -v xterm >/dev/null 2>&1; then
  echo "parity-oracle: xterm is not installed; nothing was compared" >&2
  exit 2
fi

cargo build --quiet -p noa-parity --bin parity-oracle
BIN="$(target_dir)/debug/parity-oracle"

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
