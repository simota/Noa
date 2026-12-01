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
# pinned `@wterm/ghostty` npm package (the released Ghostty v1.3.1 VT core
# compiled to wasm) into target/parity-ghostty, checks it against the pinned
# sha512, and runs it through tests/parity/ghostty/driver.mjs. Nothing of it
# is committed.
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

# The Ghostty reference build: @wterm/ghostty 0.6.1 is built from the
# ghostty-org/ghostty v1.3.1 release tag (its README: "The patches are pinned
# to ghostty v1.3.1"; they replace allocators for wasm32 and do not change
# VT behavior). Bump all three together; the integrity is npm's
# `dist.integrity` (`npm view @wterm/ghostty@<v> dist.integrity`).
GHOSTTY_PACKAGE="@wterm/ghostty"
GHOSTTY_PACKAGE_VERSION="0.6.1"
GHOSTTY_RELEASE="v1.3.1"
GHOSTTY_INTEGRITY="sha512-cVettxrATTlL4yf/1d9dSoWYI1pLnCw8NjVW9jpDLEzCMFkOiOxNHvHTNr2jYVR8PkgibS0SPjRkh533cNvkKQ=="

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
  CACHE="$TARGET/parity-ghostty/wterm-ghostty-$GHOSTTY_PACKAGE_VERSION"
  WASM="$CACHE/package/wasm/ghostty-vt.wasm"
  if [[ ! -f "$WASM" ]]; then
    rm -rf "$CACHE"
    mkdir -p "$CACHE"
    spec="$GHOSTTY_PACKAGE@$GHOSTTY_PACKAGE_VERSION"
    if ! (cd "$CACHE" && npm pack --silent "$spec" >/dev/null); then
      echo "parity-oracle: cannot fetch $spec from npm; nothing was compared" >&2
      exit 2
    fi
    TGZ="$CACHE/wterm-ghostty-$GHOSTTY_PACKAGE_VERSION.tgz"
    actual="sha512-$(openssl dgst -sha512 -binary "$TGZ" | base64 | tr -d '\n')"
    if [[ "$actual" != "$GHOSTTY_INTEGRITY" ]]; then
      echo "parity-oracle: $spec tarball integrity mismatch ($actual); nothing was compared" >&2
      rm -rf "$CACHE"
      exit 2
    fi
    tar -xzf "$TGZ" -C "$CACHE" package/wasm/ghostty-vt.wasm
  fi
  exec "$TARGET/debug/parity-oracle" \
    --ghostty-wasm "$WASM" \
    --ghostty-label "Ghostty $GHOSTTY_RELEASE VT core ($GHOSTTY_PACKAGE $GHOSTTY_PACKAGE_VERSION, wasm)" \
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
