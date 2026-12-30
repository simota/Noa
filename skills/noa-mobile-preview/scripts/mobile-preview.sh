#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
usage: mobile-preview.sh find-bin

find-bin  Print the mobile-preview-control executable (env MOBILE_PREVIEW_CONTROL_BIN wins).
USAGE
}

die() { printf 'mobile-preview.sh: %s\n' "$*" >&2; exit 1; }

find_bin() {
  if [ -n "${MOBILE_PREVIEW_CONTROL_BIN:-}" ]; then
    [ -x "$MOBILE_PREVIEW_CONTROL_BIN" ] || die "MOBILE_PREVIEW_CONTROL_BIN is not executable: $MOBILE_PREVIEW_CONTROL_BIN"
    printf '%s\n' "$MOBILE_PREVIEW_CONTROL_BIN"; return
  fi
  local here repo c
  here=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")")" && pwd)
  repo=$(cd "$here/../../.." && pwd)
  for c in \
    "$repo/widgets/web-preview/target/release/mobile-preview-control" \
    "$repo/widgets/web-preview/target/debug/mobile-preview-control" \
    "/Applications/Noa.app/Contents/Helpers/mobile-preview-control" \
    "$HOME/Applications/Noa.app/Contents/Helpers/mobile-preview-control"; do
    [ -x "$c" ] && { printf '%s\n' "$c"; return; }
  done
  if [ -n "${NOA_BIN:-}" ]; then
    c="$(dirname "$NOA_BIN")/../Helpers/mobile-preview-control"
    [ -x "$c" ] && { printf '%s\n' "$c"; return; }
  fi
  command -v mobile-preview-control 2>/dev/null && return
  die "mobile-preview-control not found; build it with: cargo build --manifest-path $repo/widgets/web-preview/Cargo.toml --bin mobile-preview-control"
}

[ $# -eq 1 ] || { usage >&2; exit 2; }
case $1 in
  -h|--help|help) usage ;;
  find-bin) find_bin ;;
  *) usage >&2; exit 2 ;;
esac
