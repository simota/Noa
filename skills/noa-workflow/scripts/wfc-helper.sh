#!/bin/sh
set -eu

usage() {
  cat <<'EOF'
Usage:
  wfc-helper.sh find-bin
  wfc-helper.sh ensure-serve --repo REPO [--wait-secs N]
  wfc-helper.sh stop-serve --repo REPO
  wfc-helper.sh waiting (--repo REPO | --status-file FILE)
  wfc-helper.sh make-start   --status-file FILE --objective TEXT --out FILE [--request-id ID]
  wfc-helper.sh make-approve --status-file FILE --node NODE_ID --out FILE [--request-id ID]
  wfc-helper.sh make-answer  --status-file FILE --node NODE_ID --answer TEXT --out FILE [--request-id ID]
  wfc-helper.sh make-pause     --status-file FILE --out FILE [--request-id ID]
  wfc-helper.sh make-resume    --status-file FILE --out FILE [--request-id ID]
  wfc-helper.sh make-cancel    --status-file FILE --out FILE [--request-id ID]
  wfc-helper.sh make-repair    --status-file FILE --out FILE [--request-id ID]
  wfc-helper.sh make-retry     --status-file FILE --node NODE_ID --out FILE [--request-id ID]
  wfc-helper.sh make-reconcile --status-file FILE --node NODE_ID --out FILE [--request-id ID]
  wfc-helper.sh submit       --repo REPO --file REQ_JSON

Deterministic helper for Noa workflow-control.
Generates collision-free request IDs, null-safe jq queries, and schema-checked CommandRequest JSON files.
EOF
}

find_bin() {
  if [ -n "${WFC_BIN:-}" ] && [ -x "$WFC_BIN" ]; then
    printf '%s\n' "$WFC_BIN"
    return 0
  fi
  if command -v workflow-control >/dev/null 2>&1; then
    command -v workflow-control
    return 0
  fi
  for cand in \
    /Applications/Noa.app/Contents/Helpers/workflow-control \
    "$HOME/.local/bin/workflow-control" \
    ./widgets/workflow/target/debug/workflow-control \
    ./widgets/workflow/target/release/workflow-control; do
    if [ -x "$cand" ]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  echo "error: workflow-control binary not found" >&2
  return 1
}

gen_request_id() {
  prefix=$1
  sec=$(date +%s)
  rnd=$(od -An -N4 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n')
  [ -n "$rnd" ] || rnd="$$"
  printf 'bot-%s-%s-%s-%s\n' "$prefix" "$sec" "$$" "$rnd"
}

validate_request_id() {
  id=$1
  len=$(printf '%s' "$id" | wc -c | tr -d ' ')
  [ "$len" -ge 1 ] && [ "$len" -le 96 ] || { echo "error: request_id must be 1..96 bytes" >&2; return 1; }
  case $id in
    *[!A-Za-z0-9_-]*) echo "error: request_id contains invalid characters: $id" >&2; return 1 ;;
  esac
}

cmd_ensure_serve() {
  repo=
  wait_secs=10
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;;
      --wait-secs) wait_secs=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -n "$repo" ] || { echo "error: --repo is required" >&2; exit 2; }
  wfc=$(find_bin)
  if "$wfc" status --repo "$repo" >/dev/null 2>&1; then
    "$wfc" status --repo "$repo"
    return 0
  fi
  state_root=$("$wfc" paths --repo "$repo" | jq -r '.state_root // empty')
  [ -n "$state_root" ] || { echo "error: workflow-control paths reported no state_root for $repo" >&2; exit 1; }
  log="$state_root/workflow-control.log"
  (umask 077 && mkdir -p "$state_root")
  nohup "$wfc" serve --repo "$repo" > "$log" 2>&1 </dev/null &
  printf '%s\n%s\n' "$!" "$repo" > "$state_root/workflow-control.pid"
  i=0
  while [ "$i" -lt $((wait_secs * 5)) ]; do
    if out=$("$wfc" status --repo "$repo" 2>/dev/null); then
      printf '%s\n' "$out"
      return 0
    fi
    sleep 0.2
    i=$((i + 1))
  done
  echo "error: workflow-control serve did not become ready within ${wait_secs}s (see $log)" >&2
  exit 1
}

cmd_stop_serve() {
  repo=
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -n "$repo" ] || { echo "error: --repo is required" >&2; exit 2; }
  wfc=$(find_bin)
  state_root=$("$wfc" paths --repo "$repo" | jq -r '.state_root // empty')
  [ -n "$state_root" ] || { echo "error: workflow-control paths reported no state_root for $repo" >&2; exit 1; }
  pid_file="$state_root/workflow-control.pid"
  if [ ! -f "$pid_file" ]; then
    echo "not started by ensure-serve: $repo"
    return 0
  fi
  pid=$(sed -n 1p "$pid_file")
  served=$(sed -n 2p "$pid_file")
  case $pid in
    '' | *[!0-9]*) echo "error: $pid_file does not hold a process id" >&2; exit 1 ;;
  esac
  # The process id can belong to another program by now: stop it only while
  # it still runs the exact serve command ensure-serve launched.
  command=$(ps -p "$pid" -o command= 2>/dev/null || true)
  if [ -n "$served" ] && [ "${command%" serve --repo $served"}" != "$command" ]; then
    kill -TERM "$pid" && echo "stopped: $pid"
  else
    echo "already stopped: $pid"
  fi
  rm -f "$pid_file"
}

cmd_waiting() {
  repo=
  status_file=
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;;
      --status-file) status_file=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  if [ -n "$status_file" ]; then
    [ -f "$status_file" ] || { echo "error: status file not found: $status_file" >&2; exit 1; }
    view=$(cat "$status_file")
  elif [ -n "$repo" ]; then
    wfc=$(find_bin)
    view=$("$wfc" status --repo "$repo")
  else
    echo "error: pass --repo or --status-file" >&2
    exit 2
  fi
  printf '%s' "$view" | jq '
    (.view.run // empty) as $r
    | ($r.nodes // {})
    | to_entries[]
    | select(.value.state == "waiting")
    | .key as $k
    | {
        node_id: $k,
        kind: (first(($r.definition.nodes // [])[] | select(.id == $k) | .kind) // null),
        message: .value.message,
        attempt: .value.attempt,
        request_id: .value.request_id,
        input_sequence: (.value.input_sequence // null),
        approval_digest: (.value.approval_digest // null)
      }
  '
}

write_atomic() {
  out=$1
  content=$2
  mkdir -p "$(dirname "$out")"
  tmp="${out}.$$.tmp"
  trap 'rm -f "$tmp"' EXIT INT TERM
  printf '%s\n' "$content" > "$tmp"
  mv "$tmp" "$out"
  trap - EXIT INT TERM
}

cmd_make_start() {
  status_file= objective= out= rid=
  while [ $# -gt 0 ]; do
    case $1 in
      --status-file) status_file=$2; shift 2 ;;
      --objective) objective=$2; shift 2 ;;
      --out) out=$2; shift 2 ;;
      --request-id) rid=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -f "$status_file" ] || { echo "error: --status-file not found" >&2; exit 2; }
  [ -n "$(printf '%s' "$objective" | tr -d ' \t\r\n')" ] || { echo "error: --objective must be non-empty" >&2; exit 2; }
  [ -n "$out" ] || { echo "error: --out is required" >&2; exit 2; }
  [ -n "$rid" ] || rid=$(gen_request_id start)
  validate_request_id "$rid"

  json=$(jq --arg id "$rid" --arg objective "$objective" '
    if (.view.version | type) != "number" or .view.version <= 0 then
      error("invalid view.version")
    else
      {
        schema_version: 1,
        request_id: $id,
        expected_version: .view.version,
        expected_run_id: (.view.run.id // null),
        expected_planning_id: (.view.planning.id // null),
        intent: {kind: "start", objective: $objective, origin_task: null}
      }
    end
  ' "$status_file")
  write_atomic "$out" "$json"
  printf '%s\t%s\n' "$rid" "$out"
}

cmd_make_approve() {
  status_file= node= out= rid=
  while [ $# -gt 0 ]; do
    case $1 in
      --status-file) status_file=$2; shift 2 ;;
      --node) node=$2; shift 2 ;;
      --out) out=$2; shift 2 ;;
      --request-id) rid=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -f "$status_file" ] || { echo "error: --status-file not found" >&2; exit 2; }
  [ -n "$node" ] && [ -n "$out" ] || { echo "error: --node and --out are required" >&2; exit 2; }
  [ -n "$rid" ] || rid=$(gen_request_id approve)
  validate_request_id "$rid"

  json=$(jq --arg id "$rid" --arg node "$node" '
    if .view.run == null then error("no active run in status")
    elif (.view.run.nodes[$node] // null) == null then error("node not found: " + $node)
    elif (.view.run.nodes[$node].approval_digest // "") == "" then error("node has no approval_digest: " + $node)
    else
      {
        schema_version: 1,
        request_id: $id,
        expected_version: .view.version,
        expected_run_id: .view.run.id,
        expected_planning_id: (.view.planning.id // null),
        intent: {
          kind: "approve",
          node_id: $node,
          digest: .view.run.nodes[$node].approval_digest
        }
      }
    end
  ' "$status_file")
  write_atomic "$out" "$json"
  printf '%s\t%s\n' "$rid" "$out"
}

cmd_make_answer() {
  status_file= node= answer= out= rid=
  while [ $# -gt 0 ]; do
    case $1 in
      --status-file) status_file=$2; shift 2 ;;
      --node) node=$2; shift 2 ;;
      --answer) answer=$2; shift 2 ;;
      --out) out=$2; shift 2 ;;
      --request-id) rid=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -f "$status_file" ] || { echo "error: --status-file not found" >&2; exit 2; }
  [ -n "$node" ] && [ -n "$out" ] || { echo "error: --node and --out are required" >&2; exit 2; }
  ans_bytes=$(printf '%s' "$answer" | wc -c | tr -d ' ')
  if [ "$ans_bytes" -gt 16384 ]; then
    echo "error: --answer exceeds 16 KiB ($ans_bytes bytes)" >&2
    exit 1
  fi
  if printf '%s' "$answer" | LC_ALL=C grep -q '[[:cntrl:]]' && printf '%s' "$answer" | tr -d '\n\t' | LC_ALL=C grep -q '[[:cntrl:]]'; then
    echo "error: --answer contains disallowed control characters (only newline and tab allowed)" >&2
    exit 1
  fi
  [ -n "$rid" ] || rid=$(gen_request_id answer)
  validate_request_id "$rid"

  json=$(jq --arg id "$rid" --arg node "$node" --arg answer "$answer" '
    if .view.run == null then error("no active run in status")
    elif (.view.run.nodes[$node] // null) == null then error("node not found: " + $node)
    elif (.view.run.nodes[$node].input_sequence // null) == null then error("node has no input_sequence: " + $node)
    else
      .view.run.nodes[$node] as $n | {
        schema_version: 1,
        request_id: $id,
        expected_version: .view.version,
        expected_run_id: .view.run.id,
        expected_planning_id: (.view.planning.id // null),
        intent: {
          kind: "answer",
          run_id: .view.run.id,
          node_id: $node,
          attempt: $n.attempt,
          request_id: $n.request_id,
          input_sequence: $n.input_sequence,
          answer: $answer
        }
      }
    end
  ' "$status_file")
  write_atomic "$out" "$json"
  printf '%s\t%s\n' "$rid" "$out"
}

# Run-level intents (pause, resume, cancel, repair) carry no fields; retry and
# reconcile name one stage. All need a current run in the status snapshot.
cmd_make_run_intent() {
  kind=$1
  shift
  status_file=''
  node=''
  out=''
  rid=''
  while [ $# -gt 0 ]; do
    case $1 in
      --status-file) status_file=$2; shift 2 ;;
      --node) node=$2; shift 2 ;;
      --out) out=$2; shift 2 ;;
      --request-id) rid=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -f "$status_file" ] || { echo "error: --status-file not found" >&2; exit 2; }
  [ -n "$out" ] || { echo "error: --out is required" >&2; exit 2; }
  case $kind in
    retry | reconcile) [ -n "$node" ] || { echo "error: --node is required for $kind" >&2; exit 2; } ;;
    *) [ -z "$node" ] || { echo "error: --node is not accepted for $kind" >&2; exit 2; } ;;
  esac
  [ -n "$rid" ] || rid=$(gen_request_id "$kind")
  validate_request_id "$rid"

  json=$(jq --arg id "$rid" --arg kind "$kind" --arg node "$node" '
    if .view.run == null then error("no active run in status")
    elif $node != "" and (.view.run.nodes[$node] // null) == null then error("node not found: " + $node)
    else
      {
        schema_version: 1,
        request_id: $id,
        expected_version: .view.version,
        expected_run_id: .view.run.id,
        expected_planning_id: (.view.planning.id // null),
        intent: (if $node == "" then {kind: $kind} else {kind: $kind, node_id: $node} end)
      }
    end
  ' "$status_file")
  write_atomic "$out" "$json"
  printf '%s\t%s\n' "$rid" "$out"
}

cmd_submit() {
  repo= file=
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;;
      --file) file=$2; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -n "$repo" ] && [ -f "$file" ] || { echo "error: --repo and existing --file are required" >&2; exit 2; }
  wfc=$(find_bin)
  rid=$(jq -r '.request_id // ""' "$file")
  rc=0
  "$wfc" submit --repo "$repo" --file "$file" || rc=$?
  if [ "$rc" -eq 3 ]; then
    printf 'outcome_unknown: do NOT resubmit with a new ID. Recover with:\n  %s receipt --repo %s --request-id %s\n' "$wfc" "$repo" "$rid" >&2
  fi
  exit "$rc"
}

sub=${1:-}
[ -n "$sub" ] || { usage >&2; exit 2; }
shift
case $sub in
  find-bin) find_bin ;;
  ensure-serve) cmd_ensure_serve "$@" ;;
  stop-serve) cmd_stop_serve "$@" ;;
  waiting) cmd_waiting "$@" ;;
  make-start) cmd_make_start "$@" ;;
  make-approve) cmd_make_approve "$@" ;;
  make-answer) cmd_make_answer "$@" ;;
  make-pause) cmd_make_run_intent pause "$@" ;;
  make-resume) cmd_make_run_intent resume "$@" ;;
  make-cancel) cmd_make_run_intent cancel "$@" ;;
  make-repair) cmd_make_run_intent repair "$@" ;;
  make-retry) cmd_make_run_intent retry "$@" ;;
  make-reconcile) cmd_make_run_intent reconcile "$@" ;;
  submit) cmd_submit "$@" ;;
  -h | --help) usage ;;
  *) echo "unknown subcommand: $sub" >&2; usage >&2; exit 2 ;;
esac
