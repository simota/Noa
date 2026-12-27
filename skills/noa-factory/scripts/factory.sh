#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'USAGE'
usage: factory.sh <command> [options]

  init --slug SLUG [--repo DIR] [--lanes N] [--implement P:E] [--review P:E] [--verify P:E]
      Create factory/SLUG from HEAD (kept when it exists), the factory directory,
      N lanes with their controllers, the check worktree and definition.json.
      The agents default to claude:high, codex:medium and claude:medium, and an
      existing definition.json is kept. Prints the factory directory. Safe to run again after an interruption.
  start DIR KEY N LANE [KEY N LANE]... [--definition FILE]
      Start attempt N of KEY in LANE with DIR/KEY.objective.N.md. An existing
      request file is replayed. Starts one run after another, then waits up to
      60 s for all their agents at once; exits 1 with the screen of one that does
      not work, for example at a folder trust prompt. Refuses a KEY with two
      KEY.infra.* markers.
  follow DIR KEY N [--timeout-secs S] [--handled-waits K,...]
      wfc-helper.sh follow for that attempt.
  land DIR KEY N
      Save the evidence, check that Review and Verify passed and that every
      change is committed, approve, wait for the end and enqueue the branch.
  reject DIR KEY N
      Cancel that attempt's run, which frees its lane.
  integrate DIR [--check-timeout-secs N] -- CHECK [ARG...]
      Merge the oldest waiting entry after CHECK passed. `waiting` in the output
      is the number of entries left.
  status DIR
      One line per key, from its latest attempt: KEY N LANE STATE STAGES QUEUE MIN RUN.
      A succeeded or canceled run never moves again: its line is kept in
      DIR/KEY.view.N.json.
  stop DIR
      Stop the lanes' controllers and close the boards their runs opened.

exit: 0 done, 1 refused or returned (the reason is printed), 2 wrong arguments.
USAGE
}

die() { printf 'factory.sh: %s\n' "$*" >&2; exit 1; }
wrong() { printf 'factory.sh: %s\n' "$*" >&2; exit 2; }

here=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")" && pwd)
wfc_sh="$here/../../noa-workflow/scripts/wfc-helper.sh"
[ -x "$wfc_sh" ] || die "the noa-workflow skill is not installed beside this one"

open_factory() {
  [ -f "$1/factory.json" ] || wrong "not a factory directory: $1"
  dir=$(cd "$1" && pwd)
  repo=$(jq -r .repo "$dir/factory.json")
  branch=$(jq -r .branch "$dir/factory.json")
  wfc=$("$wfc_sh" find-bin)
}

lane_of() { printf '%s/lanes/%s\n' "$dir" "$(cat "$dir/$1.start.$2.lane")"; }
run_of() { jq -r '.receipt.run_id // empty' "$dir/$1.started.$2.json" 2>/dev/null || true; }

lane_state() {
  "$wfc" status --repo "$1" | jq -r '.view.run
    | if . == null then "free"
      elif (.state | IN("succeeded", "failed", "canceled"))
        and all(.nodes[]; .state | IN("running", "waiting", "uncertain") | not) then "free"
      else "\(.id) is \(.state)" end'
}

cmd_init() {
  local slug='' lanes=3 i lane state root implement=claude:high review=codex:medium verify=claude:medium
  repo=.
  while [ $# -gt 0 ]; do
    case $1 in
      --slug) slug=$2; shift 2 ;;
      --repo) repo=$2; shift 2 ;;
      --lanes) lanes=$2; shift 2 ;;
      --implement) implement=$2; shift 2 ;;
      --review) review=$2; shift 2 ;;
      --verify) verify=$2; shift 2 ;;
      *) wrong "init: unknown option $1" ;;
    esac
  done
  case $slug in '' | *[!A-Za-z0-9._-]*) wrong "init: --slug takes letters, digits, '.', '-' and '_'" ;; esac
  case $lanes in [1-9]) ;; *) wrong "init: --lanes takes 1 to 9" ;; esac
  repo=$(git -C "$repo" rev-parse --show-toplevel)
  branch="factory/$slug"
  wfc=$("$wfc_sh" find-bin)
  "$wfc" wait --help >/dev/null && "$wfc" queue --repo "$repo" --branch "$branch" >/dev/null ||
    die "this workflow-control has no lanes or integration queue; update Noa or set WFC_BIN"
  root=$("$wfc" paths --repo "$repo" | jq -er '.state_root // empty') || die "workflow-control paths reports no state root"
  git -C "$repo" show-ref --verify --quiet "refs/heads/$branch" || git -C "$repo" branch "$branch" HEAD
  dir="$root/factory/$slug"
  if [ ! -f "$dir/definition.json" ]; then
    for i in "$implement" "$review" "$verify"; do
      command -v "${i%%:*}" >/dev/null || die "${i%%:*} is not installed; name another agent with --implement, --review or --verify"
    done
  fi
  mkdir -p -m 700 "$dir/lanes"
  jq -n --arg repo "$repo" --arg branch "$branch" '{repo: $repo, branch: $branch}' >"$dir/factory.json"
  for ((i = 1; i <= lanes; i++)); do
    lane="$dir/lanes/$i"
    [ -d "$lane" ] || git -C "$repo" worktree add -q --detach "$lane" "$branch"
    "$wfc_sh" ensure-serve --repo "$lane" >"$dir/lane-$i.status.json"
    state=$(jq -r .view.can_control "$dir/lane-$i.status.json")
    [ "$state" = true ] || die "another process owns the runner of lane $i"
  done
  [ -d "$dir/check" ] || git -C "$repo" worktree add -q --detach "$dir/check" "$branch"
  [ -f "$dir/definition.json" ] || "$wfc_sh" make-definition --status-file "$dir/lane-1.status.json" \
    --out "$dir/definition.json" --no-pr --no-plan \
    --implement "$implement" --review "$review" --verify "$verify" >/dev/null
  if [ -n "$(git -C "$repo" status --porcelain)" ]; then
    echo "note: the checkout has uncommitted or untracked files; they are not on $branch" >&2
  fi
  printf '%s\n' "$dir"
}

start_run() {
  local key=$1 n=$2 i=$3 definition=$4 lane state objective out
  case $key in '' | *[!A-Za-z0-9_-]*) wrong "start: a key has only letters, digits, '-' and '_'" ;; esac
  case $n in '' | *[!0-9]*) wrong "start: the attempt is a number" ;; esac
  objective="$dir/$key.objective.$n.md"
  [ ! -e "$dir/$key.start.$n.lane" ] || i=$(cat "$dir/$key.start.$n.lane")
  case $i in '' | *[!0-9]*) wrong "start: the lane is a number" ;; esac
  lane="$dir/lanes/$i"
  [ -d "$lane" ] || wrong "start: no lane $i"
  if [ ! -e "$dir/$key.start.$n.json" ]; then
    [ -s "$objective" ] || wrong "start: write the objective first: $objective"
    [ "$(find "$dir" -maxdepth 1 -name "$key.infra.*" | wc -l)" -lt 2 ] ||
      die "$key already ended twice without a report: leave it until a provider works again, then remove its .infra markers"
    state=$(lane_state "$lane")
    [ "$state" = free ] || die "lane $i is busy: $state"
    jq -e 'all(.nodes[]; .kind != "pull_request")' "$definition" >/dev/null ||
      wrong "start: $definition has a draft-PR stage; make it with --no-pr --no-plan"
    git -C "$lane" checkout -q --detach "$branch"
    [ -z "$(git -C "$lane" status --porcelain)" ] || die "lane $i holds files that are not committed: $(git -C "$lane" status --porcelain | head -3)"
    printf '%s\n' "$i" >"$dir/$key.start.$n.lane"
  fi
  if out=$("$wfc" start --repo "$lane" --request "$dir/$key.start.$n.json" \
    --objective-file "$objective" --definition "$definition"); then
    printf '%s\n' "$out" >"$dir/$key.started.$n.json"
    printf '%s attempt %s lane %s %s\n' "$key" "$n" "$i" "$(run_of "$key" "$n")"
    return
  fi
  case $(jq -r '.error.code // ""' <<<"$out") in
    conflict | invalid_request)
      [ ! -e "$dir/$key.start.$n.json" ] || mv "$dir/$key.start.$n.json" "$dir/$key.start.$n.refused.json"
      die "refused, so the next attempt is $((n + 1)): $(jq -r .error.message <<<"$out")" ;;
    *) die "no confirmed outcome; run the same command again: $out" ;;
  esac
}

cmd_start() {
  local definition='' work at worst=0 rc
  local -a wanted=() begun=() checks=()
  open_factory "$1"; shift
  definition="$dir/definition.json"
  while [ $# -gt 0 ]; do
    case $1 in
      --definition) definition=$2; shift 2 ;;
      -*) wrong "start: unknown option $1" ;;
      *) wanted+=("$1"); shift ;;
    esac
  done
  [ "${#wanted[@]}" -gt 0 ] && [ $((${#wanted[@]} % 3)) -eq 0 ] || wrong "start DIR KEY N LANE [KEY N LANE]..."
  for ((at = 0; at < ${#wanted[@]}; at += 3)); do
    (start_run "${wanted[@]:at:3}" "$definition") &
    rc=0; wait $! || rc=$?
    if [ "$rc" -eq 0 ]; then begun+=("$at"); elif [ "$rc" -gt "$worst" ]; then worst=$rc; fi
  done
  work=$(mktemp -d "${TMPDIR:-/tmp}/factory.XXXXXX") || exit 1
  for at in ${begun[@]+"${begun[@]}"}; do
    "$wfc_sh" check-start --repo "$(lane_of "${wanted[at]}" "${wanted[at + 1]}")" \
      --run-id "$(run_of "${wanted[at]}" "${wanted[at + 1]}")" >"$work/$at" 2>&1 &
    checks+=("$at:$!")
  done
  for at in ${checks[@]+"${checks[@]}"}; do
    rc=0; wait "${at#*:}" || rc=$?
    at=${at%%:*}
    printf '%s attempt %s: %s\n' "${wanted[at]}" "${wanted[at + 1]}" "$(cat "$work/$at")"
    if [ "$rc" -ne 0 ]; then
      echo "factory.sh: that run exists, but no agent works on it: act on the reason above, then follow" >&2
      [ "$worst" -gt 0 ] || worst=1
    fi
  done
  rm -r "$work"
  return "$worst"
}

cmd_follow() {
  local key=$2 n=$3 run
  open_factory "$1"; shift 3
  run=$(run_of "$key" "$n"); [ -n "$run" ] || die "$key attempt $n has no run"
  "$wfc_sh" follow --repo "$(lane_of "$key" "$n")" --run-id "$run" "$@"
}

cmd_land() {
  local key=$2 n=$3 run lane tip node state ended=false
  open_factory "$1"
  run=$(run_of "$key" "$n"); [ -n "$run" ] || die "$key attempt $n has no run"
  lane=$(lane_of "$key" "$n")
  "$wfc" evidence --repo "$lane" --run-id "$run" >"$dir/$key.evidence.$n.json" || die "$(cat "$dir/$key.evidence.$n.json")"
  "$wfc" run --repo "$lane" --run-id "$run" >"$dir/$key.run.$n.json" || die "$(cat "$dir/$key.run.$n.json")"
  jq -e '[.bundles[] | select(.kind == "review" or .kind == "verify")]
    | group_by(.node_id) | map(max_by(.attempt))
    | (map(.kind) | unique) == ["review", "verify"] and all(.passed)' "$dir/$key.evidence.$n.json" >/dev/null ||
    die "not landed: the last Review and Verify have not both passed"
  tip=$(git -C "$repo" rev-parse --verify -q "noa-workflow/$run^{commit}") || die "not landed: no branch noa-workflow/$run"
  jq -e --arg tip "$tip" '.run.target
    | .dirty_digest == "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
      and .head_sha == $tip and .head_sha != .base_sha' "$dir/$key.run.$n.json" >/dev/null ||
    die "not landed: the verified changes are not all committed on noa-workflow/$run"
  state=$(jq -r .run.state "$dir/$key.run.$n.json")
  if [ "$state" != succeeded ]; then
    node=$(jq -r 'first(.run.definition.nodes[] | select(.kind == "approval") | .id)' "$dir/$key.run.$n.json")
    "$wfc_sh" approve --repo "$lane" --run-id "$run" --node "$node" >"$dir/$key.approved.$n.json" || die "not approved: $(cat "$dir/$key.approved.$n.json")"
    jq -e '.receipt.status == "completed"' "$dir/$key.approved.$n.json" >/dev/null || die "not approved: $(cat "$dir/$key.approved.$n.json")"
    "$wfc" wait --repo "$lane" --run-id "$run" --timeout-secs 120 | jq -e '.reason == "ended" and .state == "succeeded"' >/dev/null && ended=true
    [ "$ended" = true ] || die "approved, but the run has not succeeded yet; run land again"
  fi
  "$wfc" enqueue --repo "$repo" --branch "$branch" --run-id "$run" --run-repo "$lane" >"$dir/$key.enqueue.$n.json" ||
    die "not enqueued: $(cat "$dir/$key.enqueue.$n.json")"
  printf '%s attempt %s %s\n' "$key" "$n" "$(jq -r .entry.state "$dir/$key.enqueue.$n.json")"
}

cmd_reject() {
  local key=$2 n=$3 run lane out
  open_factory "$1"
  run=$(run_of "$key" "$n"); [ -n "$run" ] || die "$key attempt $n has no run"
  lane=$(lane_of "$key" "$n")
  out=$("$wfc_sh" cancel --repo "$lane" --run-id "$run") || die "not canceled: $out"
  "$wfc" wait --repo "$lane" --run-id "$run" --timeout-secs 60 | jq -e '.reason == "ended"' >/dev/null ||
    die "canceled, but a stage has not stopped yet; follow it before the lane is used"
  printf '%s attempt %s canceled\n' "$key" "$n"
}

cmd_integrate() {
  local out
  local -a limit=()
  open_factory "$1"; shift
  if [ "${1:-}" = --check-timeout-secs ]; then limit=("$1" "${2:-}"); shift 2; fi
  if [ "${1:-}" = -- ]; then shift; fi
  [ $# -gt 0 ] || wrong "integrate: the check command is missing"
  out="$dir/integrate.$(date +%s).$$.json"
  "$wfc" integrate --repo "$repo" --branch "$branch" ${limit[@]+"${limit[@]}"} -- "$@" >"$out" || die "$(cat "$out")"
  jq -c '{outcome, waiting} + (.entry // {} | {run_id, reason, conflicts, merge_commit, log: .check.log})' "$out"
  [ "$(jq -r .outcome "$out")" != returned ]
}

latest_attempts() {
  (cd "$dir" && ls) | grep -E '^[A-Za-z0-9_-]+\.start\.[0-9]+\.(refused\.|aborted\.)?json$' |
    sort -t. -k1,1 -k3,3n | awk -F. '{ latest[$1] = $0 } END { for (k in latest) print latest[k] }' | sort || true
}

cmd_status() {
  local work file key n kind lane run view saved
  local -a files=() receipts=()
  open_factory "$1"
  work=$(mktemp -d "${TMPDIR:-/tmp}/factory.XXXXXX") || exit 1
  "$wfc" queue --repo "$repo" --branch "$branch" >"$work/queue.json" || die "the queue cannot be read: $(cat "$work/queue.json")"
  while read -r file; do
    [ -n "$file" ] || continue
    files+=("$file")
    IFS=. read -r key _ n _ <<<"$file"
    [ ! -s "$dir/$key.started.$n.json" ] || receipts+=("$dir/$key.started.$n.json")
  done < <(latest_attempts)
  : >"$work/runs"
  [ "${#receipts[@]}" -eq 0 ] || jq -r '[input_filename, .receipt.run_id // ""] | join("\t")' "${receipts[@]}" >"$work/runs"
  for file in ${files[@]+"${files[@]}"}; do
    IFS=. read -r key _ n kind _ <<<"$file"
    lane=-
    [ ! -f "$dir/$key.start.$n.lane" ] || lane=$(<"$dir/$key.start.$n.lane")
    run='' view=null
    while IFS=$'\t' read -r file saved; do
      [ "$file" != "$dir/$key.started.$n.json" ] || { run=$saved; break; }
    done <"$work/runs"
    saved="$dir/$key.view.$n.json"
    if [ "$kind" = refused ]; then run=''
    elif [ -z "$run" ]; then kind=unconfirmed
    elif [ -s "$saved" ]; then view=$(<"$saved")
    elif "$wfc" run --repo "$dir/lanes/$lane" --run-id "$run" >"$work/run.json"; then
      jq -c '.run | .nodes as $nodes
        | any($nodes[]; .state | IN("running", "waiting", "uncertain")) as $active
        | {state: (if .state == "failed" and $active then "running" else .state end),
           stages: ([.definition.nodes[] | select(.kind != "trigger")
             | "\(.id):\($nodes[.id].state)" + (if $nodes[.id].attempt > 1 then "#\($nodes[.id].attempt)" else "" end)] | join(" ")),
           from: (first(.definition.nodes[] | select(.kind == "trigger") | $nodes[.id].started_at) // null),
           to: (if $active then null else ([$nodes[].finished_at // 0] | max) end)}' "$work/run.json" >"$work/view.json"
      view=$(<"$work/view.json")
      case $view in
        '{"state":"succeeded",'*'"to":null}' | '{"state":"canceled",'*'"to":null}') ;;
        '{"state":"succeeded",'* | '{"state":"canceled",'*) mv "$work/view.json" "$saved" ;;
      esac
    else kind=unreadable
    fi
    printf '{"key":"%s","n":"%s","lane":"%s","kind":"%s","run":"%s","view":%s}\n' "$key" "$n" "$lane" "$kind" "$run" "$view"
  done >"$work/rows"
  printf 'KEY\tN\tLANE\tSTATE\tSTAGES\tQUEUE\tMIN\tRUN\n'
  jq -r --argjson now "$(date +%s)" --slurpfile queue "$work/queue.json" -n '
    ($queue[0].entries | INDEX(.run_id)) as $entries
    | inputs
    | if .view == null then [.key, .n, .lane, .kind, "-", "-", "-", (if .run == "" then "-" else .run end)] else
        .view as $v | $entries[.run] as $entry
        | [.key, .n, .lane, $v.state + (if .kind == "aborted" then "/aborted" else "" end), $v.stages,
           (if $entry then $entry.state + (if $entry.reason then "(\($entry.reason))" else "" end) else "-" end),
           (if $v.from then ((($v.to // ($now * 1000)) - $v.from) / 60000 | floor) else "-" end), .run]
      end | @tsv' "$work/rows"
  rm -r "$work"
}

cmd_stop() {
  local lane
  open_factory "$1"
  for lane in "$dir"/lanes/*/; do "$wfc_sh" stop-serve --repo "${lane%/}"; done
  "$wfc" close-boards --repo "$repo" || echo "note: the boards stay open" >&2
}

command=${1:-}
[ -n "$command" ] || { usage >&2; exit 2; }
shift
case $command in
  -h | --help | help) usage ;;
  init) cmd_init "$@" ;;
  start) [ $# -ge 4 ] || wrong "start DIR KEY N LANE [KEY N LANE]..."; cmd_start "$@" ;;
  follow) [ $# -ge 3 ] || wrong "follow DIR KEY N"; cmd_follow "$@" ;;
  land) [ $# -eq 3 ] || wrong "land DIR KEY N"; cmd_land "$@" ;;
  reject) [ $# -eq 3 ] || wrong "reject DIR KEY N"; cmd_reject "$@" ;;
  integrate) [ $# -ge 2 ] || wrong "integrate DIR -- CHECK"; cmd_integrate "$@" ;;
  status) [ $# -eq 1 ] || wrong "status DIR"; cmd_status "$@" ;;
  stop) [ $# -eq 1 ] || wrong "stop DIR"; cmd_stop "$@" ;;
  *) usage >&2; exit 2 ;;
esac
