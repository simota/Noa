#!/bin/sh
set -eu

usage() {
  cat <<'EOF'
Usage:
  verify-widget.sh find-bin
  verify-widget.sh check PACKAGE_DIR [--preview-dir DIR] [--no-preview]

Validates a noa.widget/v1 package and all fixtures/*.json offline, checks
package hygiene (dir name == manifest id, README present, no PNGs inside
package), and renders normal (960x720) + narrow (480x640) PNG previews.
EOF
}

resolve_noa() {
  if [ -n "${NOA_BIN:-}" ] && [ -x "$NOA_BIN" ]; then
    printf '%s\n' "$NOA_BIN"
    return 0
  fi
  if command -v Noa >/dev/null 2>&1; then
    command -v Noa
    return 0
  fi
  for cand in \
    /Applications/Noa.app/Contents/MacOS/Noa \
    "$HOME/.local/bin/Noa" \
    ./target/debug/Noa \
    ./target/release/Noa; do
    if [ -x "$cand" ]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  echo "error: Noa executable not found (checked NOA_BIN, PATH, /Applications/Noa.app/Contents/MacOS/Noa)" >&2
  return 1
}

cmd_check() {
  pkg=
  preview_dir=
  do_preview=1
  while [ $# -gt 0 ]; do
    case $1 in
      --preview-dir) [ $# -ge 2 ] || { echo "error: --preview-dir requires a path" >&2; exit 2; }; preview_dir=$2; shift 2 ;;
      --no-preview) do_preview=0; shift ;;
      -h | --help) usage; exit 0 ;;
      -*) echo "unknown option: $1" >&2; exit 2 ;;
      *) [ -z "$pkg" ] || { echo "error: unexpected argument: $1" >&2; exit 2; }; pkg=$1; shift ;;
    esac
  done
  [ -n "$pkg" ] && [ -d "$pkg" ] || { echo "error: package directory not found: $pkg" >&2; exit 2; }
  manifest="$pkg/widget.json"
  [ -f "$manifest" ] || { echo "error: missing $manifest" >&2; exit 1; }

  # Hygiene checks
  dir_name=$(basename "$pkg")
  if command -v jq >/dev/null 2>&1; then
    manifest_id=$(jq -r '.id // ""' "$manifest")
    if [ -n "$manifest_id" ] && [ "$manifest_id" != "$dir_name" ]; then
      echo "error: directory name ($dir_name) != manifest id ($manifest_id)" >&2
      exit 1
    fi
  fi
  if [ ! -f "$pkg/README.md" ]; then
    echo "warning: missing $pkg/README.md" >&2
  fi
  stray_png=$(find "$pkg" -maxdepth 2 -name '*.png' ! -path "$pkg/assets/*" 2>/dev/null || true)
  if [ -n "$stray_png" ]; then
    echo "error: rendered PNG found inside package outside assets/: $stray_png" >&2
    exit 1
  fi

  noa=$(resolve_noa)
  printf 'noa=%s\n' "$noa"

  printf '== validate manifest\n'
  "$noa" +ctl widget validate "$manifest"

  fx_count=0
  for fixture in "$pkg"/fixtures/*.json; do
    [ -f "$fixture" ] || continue
    fx_count=$((fx_count + 1))
    printf '== validate fixture %s\n' "$(basename "$fixture")"
    "$noa" +ctl widget validate "$manifest" --data-file "$fixture"
  done
  if [ "$fx_count" -eq 0 ]; then
    echo "error: no fixtures found under $pkg/fixtures/*.json" >&2
    exit 1
  fi

  if [ "$do_preview" = 1 ]; then
    if [ -z "$preview_dir" ]; then
      preview_dir=$(mktemp -d)
    else
      mkdir -p "$preview_dir"
    fi
    printf 'preview_dir=%s\n' "$preview_dir"
    for fixture in "$pkg"/fixtures/*.json; do
      [ -f "$fixture" ] || continue
      fname=$(basename "$fixture" .json)
      out_png="$preview_dir/$fname.png"
      "$noa" +ctl widget preview "$manifest" --data-file "$fixture" --snapshot "$out_png" --size 960x720
      sz=$(wc -c < "$out_png" | tr -d ' ')
      printf 'preview\t%s\t%s bytes\n' "$out_png" "$sz"
    done
    narrow_src="$pkg/fixtures/long.json"
    [ -f "$narrow_src" ] || narrow_src=$(ls "$pkg"/fixtures/*.json | head -n 1)
    narrow_png="$preview_dir/narrow.png"
    "$noa" +ctl widget preview "$manifest" --data-file "$narrow_src" --snapshot "$narrow_png" --size 480x640
    sz=$(wc -c < "$narrow_png" | tr -d ' ')
    printf 'preview\t%s\t%s bytes\n' "$narrow_png" "$sz"
  fi
}

sub=${1:-}
[ -n "$sub" ] || { usage >&2; exit 2; }
shift
case $sub in
  find-bin) resolve_noa ;;
  check) cmd_check "$@" ;;
  -h | --help) usage ;;
  *) echo "unknown subcommand: $sub" >&2; usage >&2; exit 2 ;;
esac
