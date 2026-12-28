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
  wfc-helper.sh answer  --repo REPO --node NODE_ID --key KEY --answer TEXT
  wfc-helper.sh approve --repo REPO --node NODE_ID [--run-id ID]
  wfc-helper.sh cancel  --repo REPO --run-id ID
  wfc-helper.sh check-start --repo REPO --run-id ID [--timeout-secs N]
  wfc-helper.sh follow  --repo REPO --run-id ID [--timeout-secs N] [--handled-waits KEY,...]
  wfc-helper.sh make-definition --status-file FILE --out FILE [--no-pr] [--no-plan]
      [--implement PROVIDER:EFFORT] [--review PROVIDER:EFFORT] [--verify PROVIDER:EFFORT]

Deterministic helper for Noa workflow-control.
answer, approve and cancel read a fresh status, then build and submit the request.
KEY is the `key` of the wait you read: answer sends nothing when that question is
no longer the open one, and approve and cancel nothing when ID is not the current run.

check-start waits (default 60 s) until the agent of each open stage works, and
prints "started", or "pane_stopped" as soon as one waits or shows a folder trust
prompt, or when one has not begun in time. Run it after each start; exit 1 when it
stopped, or when the run failed, was canceled or was replaced.

follow is `workflow-control wait` (default 540 s) that rides out short uncertain
states, adds each waiting stage's pane, and has three more reasons: "pane_stopped"
(a stage counts as running, but its agent never started or sits at a prompt that
Workflow does not know of, such as a folder trust prompt; with its screen),
"stuck" (a stage handed in its result over 10 minutes ago and has not ended) and
"answer_ignored" (a handled wait is still open after 5 minutes). It tells an
unchanged one again after 10 minutes at the earliest; until then "timeout" names it
under `unresolved`.

make-definition writes the graph of FILE's view with the instructions of stages/
in its Implement, Review and Verify stages, for `workflow-control start --definition`.
It raises their time limits to at least 120, 60 and 90 minutes, and those of the
approval and the run to 8 hours.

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

cmd_send_one() {
  kind=$1
  shift
  repo='' node='' answer='' answered=false key='' run=''
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;;
      --node) node=$2; shift 2 ;;
      --run-id) run=$2; shift 2 ;;
      --key) key=$2; shift 2 ;;
      --answer) answer=$2; answered=true; shift 2 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -n "$repo" ] || { echo "error: --repo is required" >&2; exit 2; }
  case $kind in
    answer) [ -n "$node" ] && [ -n "$key" ] && [ "$answered" = true ] ||
      { echo "error: --node, --key (of the wait you read) and --answer are required" >&2; exit 2; } ;;
    approve) [ -n "$node" ] || { echo "error: --node is required" >&2; exit 2; } ;;
    cancel) [ -n "$run" ] || { echo "error: --run-id is required" >&2; exit 2; } ;;
  esac
  work=$(mktemp -d "${TMPDIR:-/tmp}/wfc.XXXXXX") || exit 1
  work=$(cd "$work" && pwd -P)
  trap 'rm -r "$work"' EXIT
  wfc=$(find_bin)
  "$wfc" status --repo "$repo" > "$work/status.json" || { cat "$work/status.json"; exit 1; }
  current=$(jq -r '.view.run.id // ""' "$work/status.json")
  if [ -n "$run" ] && [ "$run" != "$current" ]; then
    echo "error: the controller's current run is ${current:-none}, not $run; nothing was sent" >&2
    exit 1
  fi
  case $kind in
    approve) (cmd_make_approve --status-file "$work/status.json" --node "$node" --out "$work/request.json") >/dev/null ;;
    cancel) (cmd_make_run_intent cancel --status-file "$work/status.json" --out "$work/request.json") >/dev/null ;;
    answer)
      "$wfc" wait --repo "$repo" --run-id "$current" --timeout-secs 1 > "$work/wait.json" || { cat "$work/wait.json"; exit 1; }
      jq -e --arg node "$node" --arg key "$key" --slurpfile status "$work/status.json" '
        any(.waiting[]?; .node_id == $node and .key == $key
          and .input_sequence == $status[0].view.run.nodes[$node].input_sequence)' "$work/wait.json" >/dev/null || {
        echo "error: $node no longer waits with key $key; read its new prompt. Nothing was sent" >&2
        exit 1
      }
      (cmd_make_answer --status-file "$work/status.json" --node "$node" --answer "$answer" --out "$work/request.json") >/dev/null
      ;;
  esac
  rc=0
  (cmd_submit --repo "$repo" --file "$work/request.json") || rc=$?
  if [ "$rc" -eq 3 ]; then
    trap - EXIT
    rm -f "$work/status.json" "$work/wait.json"
    echo "request: $work/request.json" >&2
  fi
  exit "$rc"
}

stuck_stages() {
  printf '%s' "$1" | jq -r '.view.run | (.definition.nodes | map({(.id): .kind}) | add) as $kind
    | .nodes[] | select(.state == "running") | [.node_id, .attempt, $kind[.node_id], .external_ref // ""] | @tsv' |
    while IFS="$(printf '\t')" read -r node attempt kind pane; do
      place="$node-$attempt"
      [ "$kind" != implement ] || place=implementation
      report="$run_dir/$place/.noa/workflow/$node-$attempt/result.json"
      if [ -f "$report" ] && [ -n "$(find "$report" -mmin +10)" ]; then
        jq -nc --arg n "$node" --arg p "${pane#pane:}" --arg r "$report" '{node_id: $n, pane: $p, report: $r}'
      fi
    done
}

noa_bin() {
  for cand in "${NOA_BIN:-}" "$(command -v Noa || true)" /Applications/Noa.app/Contents/MacOS/Noa; do
    if [ -n "$cand" ] && [ -x "$cand" ]; then printf '%s\n' "$cand"; return 0; fi
  done
  return 1
}

asks_for_trust() {
  grep -qiE 'trust (this folder|the contents|the files)|trust this project|project you (created or )?(one you )?trust'
}

cmd_check_start() {
  repo='' run='' secs=60
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;;
      --run-id) run=$2; shift 2 ;;
      --timeout-secs) secs=$2; shift 2 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -n "$repo" ] && [ -n "$run" ] || { echo "error: --repo and --run-id are required" >&2; exit 2; }
  wfc=$(find_bin)
  noa=$(noa_bin) || { echo "error: no Noa executable to read the panes with; set NOA_BIN" >&2; exit 2; }
  end=$(($(date +%s) + secs))
  while :; do
    view=$("$wfc" status --repo "$repo") || { printf '%s\n' "$view"; exit 1; }
    late=false
    [ "$(date +%s)" -lt "$end" ] || late=true
    agents=$("$noa" +ctl ls 2>/dev/null | jq -sc .) || agents='[]'
    begun=$(printf '%s' "$view" | jq -r --arg run "$run" --argjson panes "$agents" '.view.run
      | [.nodes[]? | select(.state == "running" or .state == "waiting")
          | . as $node | (.external_ref // "" | ltrimstr("pane:")) as $pane
          | (first($panes[] | select((.paneId | tostring) == $pane) | .agent) // {}) as $agent
          | {node_id, pane: $pane, state: .state,
             begun: ($node.state == "running" and ($agent.seq // 0) > 0
               and ($agent.state != "permission" and $agent.state != "input")),
             approval: ((.approval_digest // null) != null)}] as $active
      | if .id != $run then "replaced"
        elif $active == [] and (.state == "failed" or .state == "canceled") then .state
        elif $active == [] and .state == "succeeded" then "succeeded"
        elif $active != [] and all($active[]; .begun or .approval) then "started"
        else ($active[] | select((.begun or .approval) | not) | [.node_id, .state, .pane] | @tsv) end')
    case $begun in
      started | succeeded) jq -nc --arg r "$begun" --arg id "$run" '{reason: $r, run_id: $id}'; return 0 ;;
      replaced | failed | canceled) jq -nc --arg r "$begun" --arg id "$run" '{reason: $r, run_id: $id}'; return 1 ;;
    esac
    stopped=$(printf '%s\n' "$begun" | while IFS="$(printf '\t')" read -r node state pane; do
      [ -n "$pane" ] || continue
      screen=$("$noa" +ctl read "$pane" 2>/dev/null | grep -v '^[[:space:]]*$' | tail -20)
      trust=false
      if printf '%s' "$screen" | asks_for_trust; then trust=true; fi
      if [ "$trust" = true ] || [ "$late" = true ] || [ "$state" = waiting ]; then
        jq -nc --arg n "$node" --arg p "$pane" --arg s "$screen" --argjson t "$trust" \
          '{node_id: $n, pane: $p, agent: "not working", trust_prompt: $t, screen: $s}'
      fi
    done | jq -sc .)
    if [ "$stopped" != '[]' ]; then
      jq -nc --arg id "$run" --argjson s "$stopped" '{reason: "pane_stopped", run_id: $id, stopped: $s}'
      return 1
    fi
    if [ "$late" = true ]; then
      jq -nc --arg id "$run" '{reason: "no_pane_yet", run_id: $id}'
      return 1
    fi
    sleep 2
  done
}

stopped_panes() {
  panes=$("$noa" +ctl ls 2>/dev/null) || return 0
  printf '%s' "$1" | jq -r --argjson panes "$(printf '%s' "$panes" | jq -sc .)" --argjson now "$(date +%s)" '
    .view.run.nodes[] | select(.state == "running" and ((.external_ref // "") | startswith("pane:")))
    | . as $node | (.external_ref | ltrimstr("pane:")) as $pane
    | first($panes[] | select((.paneId | tostring) == $pane)) | .agent
    | select(((.seq // 0) == 0 and $now - $node.started_at / 1000 > 15) or .state == "permission" or .state == "input")
    | [$node.node_id, $pane, .state // "never started"] | @tsv' |
    while IFS="$(printf '\t')" read -r node pane state; do
      screen=$("$noa" +ctl read "$pane" 2>/dev/null | grep -v '^[[:space:]]*$' | tail -20)
      trust=false
      if printf '%s' "$screen" | asks_for_trust; then trust=true; fi
      jq -nc --arg n "$node" --arg p "$pane" --arg s "$state" --arg screen "$screen" --argjson t "$trust" \
        '{node_id: $n, pane: $p, agent: $s, trust_prompt: $t, screen: $screen}'
    done
}

told_lately() {
  mark="$marks/$run.told-$1"
  print=$(printf '%s' "$2" | cksum)
  if [ -f "$mark" ] && [ "$(sed 1d "$mark")" = "$print" ] && [ $((now - $(sed -n 1p "$mark"))) -lt 600 ]; then
    unresolved=$1
    return 0
  fi
  (umask 077 && mkdir -p "$marks")
  printf '%s\n%s\n' "$now" "$print" > "$mark"
  return 1
}

cmd_follow() {
  repo='' run='' secs=540 handled=''
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;;
      --run-id) run=$2; shift 2 ;;
      --timeout-secs) secs=$2; shift 2 ;;
      --handled-waits) handled=$2; shift 2 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -n "$repo" ] && [ -n "$run" ] || { echo "error: --repo and --run-id are required" >&2; exit 2; }
  case $secs in '' | *[!0-9]*) echo "error: --timeout-secs takes a number" >&2; exit 2 ;; esac
  wfc=$(find_bin)
  end=$(($(date +%s) + secs))
  paths=$("$wfc" paths --repo "$repo" --run-id "$run") || { printf '%s\n' "$paths"; exit 1; }
  run_dir=$(printf '%s' "$paths" | jq -r .run_dir)
  marks="$(printf '%s' "$paths" | jq -r .state_root)/wfc-helper"
  for mark in "$marks"/*; do
    case ${mark##*/} in "$run".* | '*') ;; *) rm -f "$mark" ;; esac
  done
  for key in $(printf '%s' "$handled" | tr ',' ' '); do
    case $key in *[!A-Za-z0-9_-]*) echo "error: not a wait key: $key" >&2; exit 2 ;; esac
    [ -f "$marks/$run.$key" ] || { (umask 077 && mkdir -p "$marks") && date +%s > "$marks/$run.$key"; }
  done
  uncertain=0
  stopped_before=''
  noa=$(noa_bin) || noa=''
  while :; do
    left=$((end - $(date +%s)))
    [ "$left" -gt 0 ] || left=0
    slice=$left
    [ "$slice" -le 30 ] || slice=30
    [ "$slice" -ge 1 ] || slice=1
    out=$("$wfc" wait --repo "$repo" --run-id "$run" --timeout-secs "$slice" ${handled:+--handled-waits "$handled"}) ||
      { rc=$?; printf '%s\n' "$out"; exit "$rc"; }
    reason=$(printf '%s' "$out" | jq -r 'if .reason == "stalled" and .state == "uncertain" and (.deferred | not) then "uncertain" else .reason end')
    now=$(date +%s)
    case $reason in
      uncertain)
        [ "$uncertain" -ne 0 ] || uncertain=$now
        if [ $((now - uncertain)) -ge 180 ] || [ "$now" -ge "$end" ]; then printf '%s\n' "$out"; return 0; fi
        if [ "$left" -lt 10 ]; then sleep "$left"; else sleep 10; fi
        ;;
      timeout)
        uncertain=0
        view=$("$wfc" status --repo "$repo") || { printf '%s\n' "$view"; exit 1; }
        unresolved=''
        stopped=''
        [ -z "$noa" ] || stopped=$(stopped_panes "$view")
        stopped_now=''
        if [ -n "$stopped" ]; then
          stopped=$(printf '%s' "$stopped" | jq -sc .)
          stopped_now=$(printf '%s' "$stopped" | jq -r 'map(.pane + .agent) | join(",")')
        else
          rm -f "$marks/$run.told-pane_stopped"
        fi
        if [ -n "$stopped_now" ] && { [ "$stopped_now" = "$stopped_before" ] ||
          printf '%s' "$stopped" | jq -e 'any(.[]; .agent == "never started" and .trust_prompt)' >/dev/null; } &&
          ! told_lately pane_stopped "$stopped"; then
          printf '%s' "$out" | jq -c --argjson s "$stopped" '. + {reason: "pane_stopped", stopped: $s}'
          return 0
        fi
        stopped_before=$stopped_now
        stuck=$(stuck_stages "$view")
        if [ -n "$stuck" ] && ! told_lately stuck "$stuck"; then
          printf '%s' "$out" | jq -c --argjson s "$(printf '%s' "$stuck" | jq -sc .)" '. + {reason: "stuck", stuck: $s}'
          return 0
        fi
        open=''
        [ -z "$handled" ] || open=$(printf '%s' "$out" | jq -r --arg h "$handled" '($h | split(",")) as $k | .open_waits[]? | select(. as $w | $k | index($w))')
        for key in $open; do
          if [ $((now - $(cat "$marks/$run.$key"))) -ge 300 ] && ! told_lately answer_ignored "$key"; then
            printf '%s' "$out" | jq -c '. + {reason: "answer_ignored"}'
            return 0
          fi
        done
        if [ "$now" -ge "$end" ]; then
          if [ -n "$unresolved" ]; then
            printf '%s' "$out" | jq -c --arg u "$unresolved" '. + {unresolved: $u}'
          else
            printf '%s\n' "$out"
          fi
          return 0
        fi
        ;;
      waiting)
        view=$("$wfc" status --repo "$repo") || { printf '%s\n' "$out"; return 0; }
        printf '%s' "$view" | jq -c --argjson o "$out" '(.view.run.nodes // {}) as $n
          | $o | .waiting |= map(. + {pane: (($n[.node_id].external_ref // "") | ltrimstr("pane:"))})'
        return 0
        ;;
      *) printf '%s\n' "$out"; return 0 ;;
    esac
  done
}

cmd_make_definition() {
  status_file='' out='' pr=true plan=true implement='' review='' verify=''
  while [ $# -gt 0 ]; do
    case $1 in
      --status-file) status_file=$2; shift 2 ;;
      --out) out=$2; shift 2 ;;
      --no-pr) pr=false; shift ;;
      --no-plan) plan=false; shift ;;
      --implement) implement=$2; shift 2 ;;
      --review) review=$2; shift 2 ;;
      --verify) verify=$2; shift 2 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  [ -f "$status_file" ] && [ -n "$out" ] || { echo "error: --status-file and --out are required" >&2; exit 2; }
  for agent in "$implement" "$review" "$verify"; do
    case $agent in
      '' | claude:?* | codex:?* | agy:?*) ;;
      *) echo "error: expected claude, codex or agy as PROVIDER:EFFORT, not $agent" >&2; exit 2 ;;
    esac
  done
  stages=$(cd "$(dirname "$(readlink -f "$0")")/../stages" && pwd)
  json=$(jq --argjson pr "$pr" --argjson plan "$plan" \
    --arg implement "$implement" --arg review "$review" --arg verify "$verify" \
    --rawfile implement_rules "$stages/implement.md" --rawfile review_rules "$stages/review.md" \
    --rawfile verify_rules "$stages/verify.md" '
    {implement: $implement_rules, review: $review_rules, verify: $verify_rules} as $rules
    | {implement: $implement, review: $review, verify: $verify} as $agents
    | .view.definition
    | [.nodes[] | select((.kind == "pull_request" and ($pr | not)) or (.kind == "plan" and ($plan | not))) | .id] as $removed
    | (.nodes[] | select(.kind == "trigger") | .id) as $task
    | (.nodes[] | select(.kind == "implement") | .id) as $implement_id
    | .nodes |= map(select(.id as $id | $removed | index($id) | not)
        | .kind as $kind
        | if $rules[$kind] then .instruction = ([.instruction // "", $rules[$kind]] | map(select(. != "")) | join("\n\n")) else . end
        | if ($agents[$kind] // "") != "" then .agent = ($agents[$kind] | split(":") | {provider: .[0], effort: .[1]}) else . end)
    | .edges |= map(select([.from, .to] - $removed | length == 2))
    | .nodes |= map((({implement: 120, review: 60, verify: 90, approval: 480}[.kind] // 0) * 60000) as $least
        | if (.timeout_ms // 0) < $least then .timeout_ms = $least else . end)
    | (if (.limits.max_duration_ms // 0) < 28800000 then .limits.max_duration_ms = 28800000 else . end)
    | if $plan then . else .edges = (.edges + [{from: $task, to: $implement_id, artifact: "task"}] | unique) end
  ' "$status_file")
  write_atomic "$out" "$json"
  printf '%s\n' "$out"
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
  answer) cmd_send_one answer "$@" ;;
  approve) cmd_send_one approve "$@" ;;
  cancel) cmd_send_one cancel "$@" ;;
  check-start) cmd_check_start "$@" ;;
  follow) cmd_follow "$@" ;;
  make-definition) cmd_make_definition "$@" ;;
  -h | --help) usage ;;
  *) echo "unknown subcommand: $sub" >&2; usage >&2; exit 2 ;;
esac
