#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
usage: web-preview.sh find-bin

find-bin  Print the web-preview-control executable (env WEB_PREVIEW_CONTROL_BIN wins).
USAGE
}

die() { printf 'web-preview.sh: %s\n' "$*" >&2; exit 1; }

find_bin() {
  if [ -n "${WEB_PREVIEW_CONTROL_BIN:-}" ]; then
    [ -x "$WEB_PREVIEW_CONTROL_BIN" ] || die "WEB_PREVIEW_CONTROL_BIN is not executable: $WEB_PREVIEW_CONTROL_BIN"
    printf '%s\n' "$WEB_PREVIEW_CONTROL_BIN"; return
  fi
  local here repo c
  here=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")")" && pwd)
  repo=$(cd "$here/../../.." && pwd)
  for c in \
    "$repo/widgets/web-preview/target/release/web-preview-control" \
    "$repo/widgets/web-preview/target/debug/web-preview-control" \
    "/Applications/Noa.app/Contents/Helpers/web-preview-control" \
    "$HOME/Applications/Noa.app/Contents/Helpers/web-preview-control"; do
    [ -x "$c" ] && { printf '%s\n' "$c"; return; }
  done
  if [ -n "${NOA_BIN:-}" ]; then
    c="$(dirname "$NOA_BIN")/../Helpers/web-preview-control"
    [ -x "$c" ] && { printf '%s\n' "$c"; return; }
  fi
  command -v web-preview-control 2>/dev/null && return
  die "web-preview-control not found; build it with: cargo build --manifest-path $repo/widgets/web-preview/Cargo.toml --bin web-preview-control"
}

[ $# -eq 1 ] || { usage >&2; exit 2; }
case $1 in
  -h|--help|help) usage ;;
  find-bin) find_bin ;;
  *) usage >&2; exit 2 ;;
esac
