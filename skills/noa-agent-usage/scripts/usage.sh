#!/usr/bin/env bash
# Agent usage from the shell: the Agent Usage widget's headless export plus
# the rate-limit samples it has already recorded. Never reads credentials and
# never calls a provider's usage endpoint.
set -euo pipefail

usage() {
  cat <<'USAGE'
usage: usage.sh find-bin
       usage.sh export [--period today|7d|30d|all] [--agent all|claude|codex|agy]
                       [--project EXACT_LABEL] [--format json|csv] [--demo]
       usage.sh summary [same options as export, json only]
       usage.sh limits [--history FILE] [--now EPOCH]

find-bin  Print the agent-usage executable (env AGENT_USAGE_BIN wins).
export    Run `agent-usage --export=-` and print the report (JSON by default).
summary   One compact JSON object: totals, per agent/model/project, top tools
          and skills, coverage, and the change against the previous period.
limits    Latest recorded sample per rate-limit window from the widget's
          limits.jsonl, with its age. Samples exist only while the Agent Usage
          widget has been open; this command does not fetch fresh numbers.
USAGE
}

die() { printf 'usage.sh: %s\n' "$*" >&2; exit 1; }

data_dir() {
  case $(uname -s) in
    Darwin) printf '%s\n' "$HOME/Library/Application Support" ;;
    *) printf '%s\n' "${XDG_DATA_HOME:-$HOME/.local/share}" ;;
  esac
}

find_bin() {
  if [ -n "${AGENT_USAGE_BIN:-}" ]; then
    [ -x "$AGENT_USAGE_BIN" ] || die "AGENT_USAGE_BIN is not executable: $AGENT_USAGE_BIN"
    printf '%s\n' "$AGENT_USAGE_BIN"; return
  fi
  local here repo c
  here=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")")" && pwd)
  repo=$(cd "$here/../../.." && pwd)
  for c in \
    "$repo/widgets/agent-usage/target/release/agent-usage" \
    "$repo/widgets/agent-usage/target/debug/agent-usage" \
    "/Applications/Noa.app/Contents/Helpers/Noa Agent Usage" \
    "$HOME/Applications/Noa.app/Contents/Helpers/Noa Agent Usage"; do
    [ -x "$c" ] && { printf '%s\n' "$c"; return; }
  done
  if [ -n "${NOA_BIN:-}" ]; then
    c="$(dirname "$NOA_BIN")/../Helpers/Noa Agent Usage"
    [ -x "$c" ] && { printf '%s\n' "$c"; return; }
  fi
  command -v agent-usage 2>/dev/null && return
  die "agent-usage not found; build it with: cargo build --manifest-path $repo/widgets/agent-usage/Cargo.toml"
}

run_export() {
  local period="" agent="" project="" project_set=0 format="" demo=0
  while [ $# -gt 0 ]; do
    case $1 in
      --period) period=${2:?--period needs a value}; shift 2 ;;
      --agent) agent=${2:?--agent needs a value}; shift 2 ;;
      --project) project=${2-}; project_set=1; shift 2 ;;
      --format) format=${2:?--format needs a value}; shift 2 ;;
      --demo) demo=1; shift ;;
      *) die "unknown option: $1" ;;
    esac
  done
  local bin args=()
  bin=$(find_bin)
  [ "$demo" = 1 ] && args+=(--demo)
  args+=(--export=-)
  [ -n "$format" ] && args+=("--format=$format")
  [ -n "$period" ] && args+=("--period=$period")
  [ -n "$agent" ] && args+=("--agent=$agent")
  [ "$project_set" = 1 ] && args+=("--project=$project")
  "$bin" "${args[@]}"
}

summary() {
  local a
  for a in "$@"; do [ "$a" = --format ] && die "summary is JSON only"; done
  run_export "$@" | jq '
    def v: if type == "object" and has("value") then .value else . end;
    def m: with_entries(.value |= v);
    def pct(c; p): if (c|type) == "number" and (p|type) == "number" and p != 0
                   then ((c - p) * 1000 / p | round / 10) else null end;
    {
      selection, generated_at,
      range: .report.range,
      coverage: .report.coverage,
      totals: (.report.totals | m),
      per_agent: [.report.per_agent[] | {agent, availability} + (.metrics | m)],
      per_model: [.report.per_model[] | {agent, name} + (.metrics | m)],
      per_project: [.report.per_project[] | {name} + (.metrics | m)],
      top_tools: [(.report.tools.rows // [])[:10][] | {name, calls: (.calls | v)}],
      top_skills: [(.report.skills.rows // [])[:10][] | {name, agent, uses: (.uses | v), last_used: .last_used_local_label}],
      change_vs_previous_percent: (
        if .comparison == null then null else
          (.comparison.current.totals | m) as $c | (.comparison.previous.totals | m) as $p |
          {tokens_total: pct($c.tokens_total; $p.tokens_total),
           estimated_cost_usd: pct($c.estimated_cost_usd; $p.estimated_cost_usd),
           sessions: pct($c.sessions; $p.sessions),
           turns: pct($c.turns; $p.turns),
           active_seconds: pct($c.active_seconds; $p.active_seconds)}
        end),
      notes
    }'
}

limits() {
  local file now
  file="$(data_dir)/noa/agent-usage/limits.jsonl"
  now=$(date +%s)
  while [ $# -gt 0 ]; do
    case $1 in
      --history) file=${2:?--history needs a file}; shift 2 ;;
      --now) now=${2:?--now needs epoch seconds}; shift 2 ;;
      *) die "unknown option: $1" ;;
    esac
  done
  [ -f "$file" ] || die "no recorded limits at $file (open the Agent Usage widget once to start sampling)"
  # Skip lines that are not JSON objects instead of failing the whole read.
  jq -R -s --argjson now "$now" '
    [split("\n")[] | select(length > 0) | (try fromjson catch null)
     | select(type == "object" and has("window_id") and has("ts"))]
    | group_by(.agent + "\u0000" + .window_id)
    | map(max_by(.ts))
    | sort_by(.agent, .window_minutes)
    | map({agent, window_id, label,
           used_percent: (if .used_percent == null then null else (.used_percent * 10 | round / 10) end),
           resets_at, window_minutes,
           sampled_at: .ts,
           age_minutes: ((($now - .ts) / 60) | floor),
           resets_in_minutes: (if .resets_at == null then null else (((.resets_at - $now) / 60) | floor) end),
           reset_since_sample: (.resets_at != null and .resets_at <= $now),
           stale: (($now - .ts) > 900)})' "$file"
}

[ $# -gt 0 ] || { usage >&2; exit 2; }
cmd=$1; shift
case $cmd in
  -h|--help|help) usage ;;
  find-bin) find_bin ;;
  export) run_export "$@" ;;
  summary) summary "$@" ;;
  limits) limits "$@" ;;
  *) usage >&2; exit 2 ;;
esac
