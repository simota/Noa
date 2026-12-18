#!/bin/sh
set -eu

MAX_FILE_BYTES=1048576

usage() {
  cat <<'EOF'
Usage:
  noa-tasks.sh main-repo [--cwd DIR]
  noa-tasks.sh create [--main] [--cwd DIR] --title TITLE [--labels LABELS] [--body TEXT | --body-file FILE|-]
  noa-tasks.sh close  [--main] [--cwd DIR] TASK_ID
  noa-tasks.sh reopen [--main] [--cwd DIR] TASK_ID
  noa-tasks.sh edit   [--main] [--cwd DIR] TASK_ID [--title TITLE] [--labels LABELS] [--body-file FILE|-]
  noa-tasks.sh list   [--main] [--cwd DIR]
  noa-tasks.sh start  [--main] [--cwd DIR] (TASK_ID | '#N') [--agent claude|codex|agy]
                      [--tier light|standard|deep] [--here] [--no-spawn]
  noa-tasks.sh handoff [--main] [--cwd DIR] (TASK_ID | '#N') [--out FILE]
  noa-tasks.sh props  [--main] [--cwd DIR] [TASK_ID | '#N']

Atomic local task helper matching widgets/tasks/src/local.rs.
start, handoff and props need python3 (noa_tasks_run.py beside this script).
Never writes to GitHub or deletes task files.
EOF
}

resolve_repo() {
  use_main=$1
  cwd=$2
  if [ "$use_main" = 1 ]; then
    git -C "$cwd" worktree list --porcelain | awk '/^worktree /{print substr($0, 10); exit}'
  else
    git -C "$cwd" rev-parse --show-toplevel
  fi
}

valid_task_id() {
  case $1 in
    t-*/* | t-*..*) return 1 ;;
    t-?*) return 0 ;;
    *) return 1 ;;
  esac
}

cmd_main_repo() {
  cwd=.
  while [ $# -gt 0 ]; do
    case $1 in
      --cwd) [ $# -ge 2 ] || { echo "--cwd requires a path" >&2; exit 2; }; cwd=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  repo=$(resolve_repo 1 "$cwd")
  [ -n "$repo" ] || { echo "not inside a git repository" >&2; exit 1; }
  printf '%s\n' "$repo"
}

cmd_create() {
  use_main=0
  cwd=.
  title=
  labels=
  body=
  body_file=
  has_body=0
  while [ $# -gt 0 ]; do
    case $1 in
      --main) use_main=1; shift ;;
      --cwd) [ $# -ge 2 ] || { echo "--cwd requires a path" >&2; exit 2; }; cwd=$2; shift 2 ;;
      --title) [ $# -ge 2 ] || { echo "--title requires a value" >&2; exit 2; }; title=$2; shift 2 ;;
      --labels) [ $# -ge 2 ] || { echo "--labels requires a value" >&2; exit 2; }; labels=$2; shift 2 ;;
      --body) [ $# -ge 2 ] || { echo "--body requires a value" >&2; exit 2; }; body=$2; has_body=1; shift 2 ;;
      --body-file) [ $# -ge 2 ] || { echo "--body-file requires a path" >&2; exit 2; }; body_file=$2; has_body=2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done

  trimmed=$(printf '%s' "$title" | tr -d ' \t\r\n')
  [ -n "$trimmed" ] || { echo "error: --title must be non-empty" >&2; exit 2; }
  nl='
'
  cr=$(printf '\r')
  case $title in
    *"$nl"* | *"$cr"*) echo "error: --title must be a single line" >&2; exit 2 ;;
  esac
  case $labels in
    *"$nl"* | *"$cr"*) echo "error: --labels must be a single line" >&2; exit 2 ;;
  esac

  repo=$(resolve_repo "$use_main" "$cwd")
  [ -n "$repo" ] || { echo "error: not inside a git repository" >&2; exit 1; }
  dir="$repo/.noa/tasks"
  mkdir -p "$dir"
  [ -f "$repo/.noa/.gitignore" ] || printf '*\n' > "$repo/.noa/.gitignore"

  sec=$(date +%s)
  base="t-${sec}000"
  tmp="$dir/.${base}.$$.tmp"
  trap 'rm -f "$tmp"' EXIT INT TERM
  {
    printf '%s\n' '---'
    printf 'title: %s\n' "$title"
    printf 'state: open\n'
    if [ -n "$labels" ]; then
      printf 'labels: %s\n' "$labels"
    fi
    printf '%s\n' '---'
    if [ "$has_body" = 1 ] && [ -n "$body" ]; then
      printf '%s\n' "$body"
    elif [ "$has_body" = 2 ]; then
      if [ "$body_file" = "-" ]; then
        cat
      else
        [ -f "$body_file" ] || { echo "error: body file not found: $body_file" >&2; exit 1; }
        cat "$body_file"
      fi
    fi
  } > "$tmp"

  size=$(wc -c < "$tmp" | tr -d ' ')
  if [ "$size" -gt $((MAX_FILE_BYTES - 14)) ]; then
    echo "error: task file exceeds 1 MiB limit ($size bytes)" >&2
    exit 1
  fi

  id=$base
  n=1
  until ln "$tmp" "$dir/$id.md" 2>/dev/null; do
    if [ ! -e "$dir/$id.md" ] && [ ! -L "$dir/$id.md" ]; then
      echo "error: cannot create $dir/$id.md" >&2
      exit 1
    fi
    n=$((n + 1))
    id="${base}-${n}"
  done
  rm -f "$tmp"
  trap - EXIT INT TERM
  printf '%s\t%s\n' "$id" "$dir/$id.md"
}

cmd_close() { cmd_set_state closed "$@"; }
cmd_reopen() { cmd_set_state open "$@"; }

# cmd_set_state STATE ARGS: sets state: STATE in TASK_ID's header only
# (inserted when absent), keeping every other byte; published via temp + mv.
cmd_set_state() {
  want=$1
  shift
  use_main=0
  cwd=.
  task_id=
  while [ $# -gt 0 ]; do
    case $1 in
      --main) use_main=1; shift ;;
      --cwd) [ $# -ge 2 ] || { echo "--cwd requires a path" >&2; exit 2; }; cwd=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      -*) echo "unknown option: $1" >&2; exit 2 ;;
      *) [ -z "$task_id" ] || { echo "error: unexpected argument: $1" >&2; exit 2; }; task_id=$1; shift ;;
    esac
  done
  task_id=${task_id%.md}
  valid_task_id "$task_id" || { echo "error: invalid local task id: $task_id" >&2; exit 2; }

  repo=$(resolve_repo "$use_main" "$cwd")
  [ -n "$repo" ] || { echo "error: not inside a git repository" >&2; exit 1; }
  dir="$repo/.noa/tasks"
  target="$dir/$task_id.md"
  [ -f "$target" ] && [ ! -L "$target" ] || { echo "error: task file not found: $target" >&2; exit 1; }

  orig_size=$(wc -c < "$target" | tr -d ' ')
  if [ "$orig_size" -gt "$MAX_FILE_BYTES" ]; then
    echo "error: task file exceeds 1 MiB ($orig_size bytes)" >&2
    exit 1
  fi

  tmp="$dir/.close-${task_id}.$$.tmp"
  hdr_meta="$dir/.close-${task_id}.$$.bytes"
  trap 'rm -f "$tmp" "$hdr_meta"' EXIT INT TERM
  rewrite_header "$target" "$tmp" "$hdr_meta" "$want" 0 '' 0 '' || exit 1
  append_body "$target" "$tmp" "$hdr_meta" "$orig_size" ''

  new_size=$(wc -c < "$tmp" | tr -d ' ')
  if [ "$new_size" -gt "$MAX_FILE_BYTES" ]; then
    echo "error: task file would exceed 1 MiB ($new_size bytes)" >&2
    exit 1
  fi

  mv "$tmp" "$target"
  trap - EXIT INT TERM
  if [ "$want" = closed ]; then
    printf 'closed\t%s\t%s\n' "$task_id" "$target"
  else
    printf 'reopened\t%s\t%s\n' "$task_id" "$target"
  fi
}

# rewrite_header SRC TMP META STATE SET_TITLE TITLE SET_LABELS LABELS
# Writes SRC's header to TMP with state set to STATE (empty: unchanged),
# title/labels replaced when SET_* is 1 (an empty LABELS drops the line), and
# every other line kept byte for byte; writes the header's byte count to META.
rewrite_header() {
  NOA_TASKS_NEW_TITLE=$6 NOA_TASKS_NEW_LABELS=$8 LC_ALL=C awk -v meta="$3" -v want="$4" \
    -v set_title="$5" -v set_labels="$7" '
    function strip_cr(s) { sub(/\r$/, "", s); return s }
    function trim(s) { gsub(/^[ \t]+|[ \t]+$/, "", s); return s }
    BEGIN { new_title = ENVIRON["NOA_TASKS_NEW_TITLE"]; new_labels = ENVIRON["NOA_TASKS_NEW_LABELS"]; in_hdr = 0; closed_hdr = 0; state_written = 0; has_title = 0; title_written = 0; labels_written = 0; eol = "\n"; hdr_bytes = 0 }
    NR == 1 {
      hdr_bytes += length($0) + 1
      if ($0 ~ /\r$/) eol = "\r\n"
      if (strip_cr($0) != "---") {
        print "error: line 1 is not ---" > "/dev/stderr"
        exit 10
      }
      in_hdr = 1
      print $0
      next
    }
    in_hdr {
      hdr_bytes += length($0) + 1
      line = strip_cr($0)
      if (line == "---") {
        if (!has_title) {
          print "error: missing title in header" > "/dev/stderr"
          exit 11
        }
        if (want != "" && !state_written) {
          printf "state: %s%s", want, eol
          state_written = 1
        }
        if (set_labels == 1 && !labels_written && new_labels != "") {
          printf "labels: %s%s", new_labels, eol
        }
        in_hdr = 0
        closed_hdr = 1
        print $0
        printf "%d\n", hdr_bytes > meta
        close(meta)
        exit 0
      }
      if (trim(line) == "") {
        print $0
        next
      }
      c = index(line, ":")
      if (c == 0) {
        printf "error: header line %d is not key: value\n", NR > "/dev/stderr"
        exit 12
      }
      k = trim(substr(line, 1, c - 1))
      v = trim(substr(line, c + 1))
      if (k == "title" && v != "") {
        has_title = 1
        if (set_title == 1) {
          if (!title_written) printf "title: %s%s", new_title, eol
          title_written = 1
          next
        }
        print $0
        next
      }
      if (k == "labels" && set_labels == 1) {
        if (!labels_written && new_labels != "") printf "labels: %s%s", new_labels, eol
        labels_written = 1
        next
      }
      if (k == "state") {
        if (v != "open" && v != "closed") {
          printf "error: invalid state %s\n", v > "/dev/stderr"
          exit 13
        }
        if (want == "") {
          print $0
          next
        }
        if (!state_written) {
          printf "state: %s%s", want, eol
          state_written = 1
        }
        next
      }
      print $0
      next
    }
    END {
      if (NR == 0) { print "error: empty file" > "/dev/stderr"; exit 10 }
      if (!closed_hdr) { print "error: missing closing ---" > "/dev/stderr"; exit 14 }
    }
  ' "$1" > "$2"
}

# append_body SRC TMP META ORIG_SIZE BODY_FILE: appends SRC's original body
# bytes (or BODY_FILE, - for stdin) after the header already in TMP.
append_body() {
  orig_hdr_bytes=$(cat "$3")
  rm -f "$3"
  if [ -n "$5" ]; then
    if [ "$5" = - ]; then
      cat >> "$2"
    else
      cat "$5" >> "$2"
    fi
  elif [ "$orig_hdr_bytes" -lt "$4" ]; then
    tail -c +"$((orig_hdr_bytes + 1))" "$1" >> "$2"
  fi
}

cmd_edit() {
  use_main=0
  cwd=.
  task_id=
  set_title=0
  title=
  set_labels=0
  labels=
  body_file=
  while [ $# -gt 0 ]; do
    case $1 in
      --main) use_main=1; shift ;;
      --cwd) [ $# -ge 2 ] || { echo "--cwd requires a path" >&2; exit 2; }; cwd=$2; shift 2 ;;
      --title) [ $# -ge 2 ] || { echo "--title requires a value" >&2; exit 2; }; title=$2; set_title=1; shift 2 ;;
      --labels) [ $# -ge 2 ] || { echo "--labels requires a value" >&2; exit 2; }; labels=$2; set_labels=1; shift 2 ;;
      --body-file) [ $# -ge 2 ] || { echo "--body-file requires a path" >&2; exit 2; }; body_file=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      -*) echo "unknown option: $1" >&2; exit 2 ;;
      *) [ -z "$task_id" ] || { echo "error: unexpected argument: $1" >&2; exit 2; }; task_id=$1; shift ;;
    esac
  done
  task_id=${task_id%.md}
  valid_task_id "$task_id" || { echo "error: invalid local task id: $task_id" >&2; exit 2; }
  [ "$set_title" = 1 ] || [ "$set_labels" = 1 ] || [ -n "$body_file" ] ||
    { echo "error: give --title, --labels or --body-file" >&2; exit 2; }
  nl='
'
  cr=$(printf '\r')
  if [ "$set_title" = 1 ]; then
    [ -n "$(printf '%s' "$title" | tr -d ' \t')" ] || { echo "error: --title must be non-empty" >&2; exit 2; }
    case $title in *"$nl"* | *"$cr"*) echo "error: --title must be a single line" >&2; exit 2 ;; esac
  fi
  case $labels in *"$nl"* | *"$cr"*) echo "error: --labels must be a single line" >&2; exit 2 ;; esac
  if [ -n "$body_file" ] && [ "$body_file" != - ] && [ ! -f "$body_file" ]; then
    echo "error: body file not found: $body_file" >&2
    exit 1
  fi

  repo=$(resolve_repo "$use_main" "$cwd")
  [ -n "$repo" ] || { echo "error: not inside a git repository" >&2; exit 1; }
  dir="$repo/.noa/tasks"
  target="$dir/$task_id.md"
  [ -f "$target" ] && [ ! -L "$target" ] || { echo "error: task file not found: $target" >&2; exit 1; }
  orig_size=$(wc -c < "$target" | tr -d ' ')
  if [ "$orig_size" -gt "$MAX_FILE_BYTES" ]; then
    echo "error: task file exceeds 1 MiB ($orig_size bytes)" >&2
    exit 1
  fi

  tmp="$dir/.edit-${task_id}.$$.tmp"
  hdr_meta="$dir/.edit-${task_id}.$$.bytes"
  trap 'rm -f "$tmp" "$hdr_meta"' EXIT INT TERM
  rewrite_header "$target" "$tmp" "$hdr_meta" '' "$set_title" "$title" "$set_labels" "$labels" || exit 1
  append_body "$target" "$tmp" "$hdr_meta" "$orig_size" "$body_file"

  new_size=$(wc -c < "$tmp" | tr -d ' ')
  if [ "$new_size" -gt "$MAX_FILE_BYTES" ]; then
    echo "error: edited task file would exceed 1 MiB ($new_size bytes)" >&2
    exit 1
  fi
  mv "$tmp" "$target"
  trap - EXIT INT TERM
  printf 'edited\t%s\t%s\n' "$task_id" "$target"
}

run_py() {
  here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
  command -v python3 >/dev/null 2>&1 || { echo "error: python3 is required for $1" >&2; exit 1; }
  exec python3 -I -B "$here/noa_tasks_run.py" "$@"
}

cmd_list() {
  use_main=0
  cwd=.
  while [ $# -gt 0 ]; do
    case $1 in
      --main) use_main=1; shift ;;
      --cwd) [ $# -ge 2 ] || { echo "--cwd requires a path" >&2; exit 2; }; cwd=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  repo=$(resolve_repo "$use_main" "$cwd")
  [ -n "$repo" ] || { echo "error: not inside a git repository" >&2; exit 1; }
  dir="$repo/.noa/tasks"
  [ -d "$dir" ] || exit 0

  for f in "$dir"/t-*.md; do
    [ -e "$f" ] || [ -L "$f" ] || continue
    id=$(basename "$f" .md)
    if [ -L "$f" ] || [ ! -f "$f" ]; then
      printf '%s\terror\t-\tnot a regular file\n' "$id"
      continue
    fi
    sz=$(wc -c < "$f" | tr -d ' ')
    if [ "$sz" -gt "$MAX_FILE_BYTES" ]; then
      printf '%s\terror\t-\texceeds 1 MiB (%s bytes)\n' "$id" "$sz"
      continue
    fi
    awk -v id="$id" '
      function strip_cr(s) { sub(/\r$/, "", s); return s }
      function trim(s) { gsub(/^[ \t]+|[ \t]+$/, "", s); return s }
      BEGIN { in_hdr = 0; closed = 0; title = ""; state = "open"; labels = ""; err = "" }
      NR == 1 {
        if (strip_cr($0) != "---") { err = "line 1 is not ---"; exit }
        in_hdr = 1
        next
      }
      in_hdr {
        line = strip_cr($0)
        if (line == "---") { closed = 1; exit }
        if (trim(line) == "") next
        c = index(line, ":")
        if (c == 0) { err = "header line " NR " is not key: value"; exit }
        k = trim(substr(line, 1, c - 1))
        v = trim(substr(line, c + 1))
        if (k == "title") title = v
        else if (k == "state") {
          if (v != "open" && v != "closed") { err = "invalid state: " v; exit }
          state = v
        } else if (k == "labels") labels = v
      }
      END {
        if (err != "") {
          printf "%s\terror\t-\t%s\n", id, err
        } else if (!closed) {
          printf "%s\terror\t-\tmissing closing ---\n", id
        } else if (title == "") {
          printf "%s\terror\t-\tmissing title\n", id
        } else {
          printf "%s\t%s\t%s\t%s\n", id, state, (labels != "" ? labels : "-"), title
        }
      }
    ' "$f"
  done
}

sub=${1:-}
[ -n "$sub" ] || { usage >&2; exit 2; }
shift
case $sub in
  main-repo) cmd_main_repo "$@" ;;
  create) cmd_create "$@" ;;
  close) cmd_close "$@" ;;
  reopen) cmd_reopen "$@" ;;
  edit) cmd_edit "$@" ;;
  list) cmd_list "$@" ;;
  start | handoff | props) run_py "$sub" "$@" ;;
  -h | --help) usage ;;
  *) echo "unknown subcommand: $sub" >&2; usage >&2; exit 2 ;;
esac
