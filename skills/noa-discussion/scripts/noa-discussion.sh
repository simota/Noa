#!/usr/bin/env bash
# Deterministic parts of a skill-run discussion, mirroring widgets/discussion.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage:
  noa-discussion.sh init --topic-file FILE --panel KINDS --moderator KIND
                         [--repo DIR] [--rounds N] [--follow-up SESSION]
  noa-discussion.sh brief-panelist SESSION ROUND PART
  noa-discussion.sh brief-moderator SESSION ROUND
  noa-discussion.sh intervene SESSION --to all|moderator|ID --text TEXT
  noa-discussion.sh validate-reply SESSION ROUND PART [FILE]
  noa-discussion.sh validate-moderator SESSION ROUND [FILE]
  noa-discussion.sh apply SESSION ROUND
  noa-discussion.sh debate SESSION (--issue ID --pro IDS --con IDS | --approve | --decline)
  noa-discussion.sh status SESSION
  noa-discussion.sh extend SESSION N
  noa-discussion.sh close SESSION --conclusion TEXT
  noa-discussion.sh minutes SESSION
  noa-discussion.sh report SESSION
  noa-discussion.sh implement SESSION
  noa-discussion.sh task SESSION --action TEXT [--title TITLE] [--main]

KINDS is a comma list of claude|codex|agy (1-6 panelists; ids claude,
claude-2, ...). The moderator's id is "noa". Rounds default 5 (1..20); the
moderator may move the limit up to twice the starting one. A reply is cited
as r<N>/<part> (the file r<N>/<part>.md).

validate-* print "ok" and exit 0, or print the correction note to send to the
agent and exit 1. apply validates, then updates state.json. Nothing here
writes to Noa's data directory.
EOF
}

die() { printf 'noa-discussion: %s\n' "$*" >&2; exit 2; }
command -v jq >/dev/null 2>&1 || die "jq is required"

# Linux takes at most 128 KiB in one argument, which the replies of a panel
# exceed: values that could reach it go to jq through files.
jq() {
  local v tmp='' lead='' filter='' rc=0
  local -a out=()
  for v in "$@"; do [ "${#v}" -le 30000 ] || { tmp=$(mktemp -d) || return; break; }; done
  [ -n "$tmp" ] || { command jq "$@"; return; }
  while [ $# -gt 0 ]; do
    case $1 in
      --arg | --argjson)
        if [ "${#3}" -le 30000 ]; then
          out+=("$1" "$2" "$3")
        else
          printf '%s' "$3" >"$tmp/$2"
          if [ "$1" = --arg ]; then out+=(--rawfile "$2" "$tmp/$2")
          else out+=(--slurpfile "$2" "$tmp/$2"); lead="$lead\$$2[0] as \$$2 | "; fi
        fi
        shift 3 ;;
      --slurpfile | --rawfile) out+=("$1" "$2" "$3"); shift 3 ;;
      -*) out+=("$1"); shift ;;
      *) if [ -z "$filter" ]; then filter=${#out[@]}; fi; out+=("$1"); shift ;;
    esac
  done
  out[filter]="$lead${out[filter]}"
  command jq "${out[@]}" || rc=$?
  rm -r "$tmp"
  return "$rc"
}
here=$(cd "$(dirname "$(realpath "${BASH_SOURCE[0]}" 2>/dev/null || printf '%s' "${BASH_SOURCE[0]}")")" && pwd -P)

sess() { [ -f "$1/session.json" ] || die "$1 is not a discussion session"; cat "$1/session.json"; }
state() { cat "$1/state.json"; }
put_state() { # keeps the old state when the command that makes the new one failed
  local t; t=$(mktemp "$1/.state.XXXXXX"); cat >"$t"
  # The size too: jq 1.6 takes an empty file for a success.
  { [ -s "$t" ] && jq -e 'type == "object"' "$t" >/dev/null 2>&1; } || { rm -f "$t"; die "the new state could not be made; $1/state.json is unchanged"; }
  mv "$t" "$1/state.json"
}

strip_fence() {
  awk 'NR==1 && /^```/ {f=1; next} {l[NR]=$0; n=NR} END {
    for (i = 1; i <= n; i++) { if (f && i == n && l[i] ~ /^```[[:space:]]*$/) break; if (i in l) print l[i] } }' "$1"
}

correction() { # id path problems...
  local id=$1 path=$2; shift 2
  printf 'Your previous output (%s) could not be accepted:\n' "$id"
  printf -- '- %s\n' "$@"
  printf '\nPlease fix these issues and rewrite: %s\n' "$path"
}

lines_to_correction() { # id path problems-text
  local arr=() l
  while IFS= read -r l; do arr+=("$l"); done <<<"$3"
  correction "$1" "$2" "${arr[@]}"
}

cmd_init() {
  local repo="" topic="" panel="" mod="" rounds=5 follow=""
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;;
      --topic-file) topic=$2; shift 2 ;;
      --panel) panel=$2; shift 2 ;;
      --moderator) mod=$2; shift 2 ;;
      --rounds) rounds=$2; shift 2 ;;
      --follow-up) follow=$2; shift 2 ;;
      *) die "init: unknown option $1" ;;
    esac
  done
  [ -n "$topic" ] && [ -s "$topic" ] || die "init: --topic-file must name a non-empty file"
  case $mod in claude|codex|agy) ;; *) die "init: --moderator must be claude, codex or agy" ;; esac
  case $rounds in ''|*[!0-9]*) die "init: --rounds must be a number" ;; esac
  [ "$rounds" -ge 1 ] && [ "$rounds" -le 20 ] || die "init: --rounds must be 1..20"
  local pj
  pj=$(jq -n --arg kinds "$panel" '
    ($kinds | split(",") | map(gsub("^\\s+|\\s+$"; "")) | map(select(. != ""))) as $k
    | if ($k | map(select(. != "claude" and . != "codex" and . != "agy")) | length) > 0
      then error("kinds") else . end
    | reduce $k[] as $kind ({out: [], seen: {}};
        .seen[$kind] = ((.seen[$kind] // 0) + 1)
        | .out += [{id: (if .seen[$kind] == 1 then $kind else "\($kind)-\(.seen[$kind])" end), kind: $kind}])
    | .out') || die "init: --panel kinds must be claude, codex or agy"
  local n; n=$(jq length <<<"$pj")
  [ "$n" -ge 1 ] && [ "$n" -le 6 ] || die "init: 1-6 panelists"
  local fj=null
  if [ -n "$follow" ]; then
    [ -f "$follow/state.json" ] || die "init: --follow-up must name a discussion session"
    jq -e '.closed' "$follow/state.json" >/dev/null || die "init: follow up only from an ended discussion"
    local fr; fr=$(cmd_report "$follow")
    [ "${#fr}" -le 262144 ] || die "init: the prior result is over 256 KiB"
    fj=$(jq -n --arg r "$fr" --argjson s "$(sess "$follow")" --argjson st "$(state "$follow")" \
      '{session_id: $s.id, source_topic: ($s.topic | split("\n")[0]), source_rev: $st.round, result_markdown: $r}')
  fi
  [ -n "$repo" ] || repo=$(git rev-parse --show-toplevel 2>/dev/null) || die "init: not in a git repository; pass --repo"
  repo=$(cd "$repo" && pwd -P)
  mkdir -p "$repo/.noa/discussions"
  [ -e "$repo/.noa/.gitignore" ] || printf '*\n' >"$repo/.noa/.gitignore"
  local ms id dir k=1
  ms=$(($(date +%s) * 1000)); id="skill-$ms"
  until mkdir "$repo/.noa/discussions/$id" 2>/dev/null; do k=$((k + 1)); id="skill-$ms-$k"; done
  dir="$repo/.noa/discussions/$id"
  jq -n --arg id "$id" --arg repo "$repo" --arg dir "$dir" --rawfile topic "$topic" --argjson r "$rounds" \
    --arg mk "$mod" --argjson p "$pj" --argjson f "$fj" \
    '{schema: 1, id: $id, repo: $repo, dir: $dir, topic: $topic, max_rounds: $r, round_limit_cap: (2 * $r),
      moderator: {id: "noa", kind: $mk}, panelists: $p, follow_up: $f, created_at: (now | floor)}' >"$dir/session.json"
  jq -n --argjson r "$rounds" '{round: 0, round_limit: $r, issues: [], minutes: {decisions: [], contested: [], open_questions: [], actions: []},
    questions: {}, summaries: [], debate: null, debates: [], conclusion: null, closed: false}' >"$dir/state.json"
  : >"$dir/interventions.jsonl"
  printf '%s\n' "$dir"
}

# Whether round R is a debate exchange (an active debate exists when R is briefed).
round_kind() { # session round -> "open" | "debate"
  state "$1" | jq -r --argjson r "$2" 'if .debate != null and .debate.status == "active" and $r == .round + 1 then "debate" else "open" end'
}

issue_tree() {
  state "$1" | jq -r '
    if (.issues | length) == 0 then "(no issues yet)" else
    .issues as $all
    | def show($id; $depth): ($all[] | select(.id == $id)) as $i
        | "\("  " * $depth)- [\($i.id)] \($i.title) — \($i.state)\(if ($i.stances | length) > 0 then " · " + ([$i.stances | to_entries[] | "\(.key): \(.value.pos)"] | join(", ")) else "" end)",
          ($all[] | select(.parent == $id) | show(.id; $depth + 1));
      ($all[] | select(.parent == null) | show(.id; 0)) end'
}

interventions_for() { # session who
  jq -r --arg p "$2" 'select(.to == "all" or .to == $p) | "- [after R\(.after_round)] to \(.to): \(.text)"' "$1/interventions.jsonl"
}

replies_of_round() { # session round -> inline replies
  local s=$1 r=$2 p f
  for p in $(jq -r '.panelists[].id' "$s/session.json"); do
    f="$s/r$r/$p.md"
    printf '### [r%s/%s] R%s · %s\n' "$r" "$p" "$r" "$p"
    if [ -s "$f" ]; then cat "$f"; echo; else echo "(no reply)"; fi
    echo
  done
}

cmd_brief_panelist() {
  local s=$1 r=$2 p=$3 sj st kind limit
  sj=$(sess "$s"); st=$(state "$s")
  jq -e --arg p "$p" 'any(.panelists[]; .id == $p)' <<<"$sj" >/dev/null || die "$p is not a panelist"
  kind=$(round_kind "$s" "$r"); limit=$(jq -r .round_limit <<<"$st")
  cat <<EOF
## 1. Topic and round
Topic: $(jq -r .topic <<<"$sj")
Round: $r of $limit ($(if [ "$kind" = debate ]; then jq -r '"debate \(.debate.id) on issue \(.debate.issue)"' <<<"$st"; else echo "open discussion"; fi))
Panelists: $(jq -r '[.panelists[].id] | join(", ")' <<<"$sj")
Moderator: noa
EOF
  if [ "$(jq -r '.follow_up != null' <<<"$sj")" = true ]; then
    printf 'This discussion follows up %s. Its result is the reference: %s/follow-up.md\n' \
      "$(jq -r .follow_up.session_id <<<"$sj")" "$s"
    [ -f "$s/follow-up.md" ] || jq -r .follow_up.result_markdown <<<"$sj" >"$s/follow-up.md"
  fi
  printf '\n## 2. Issue tree\n%s\n\n## 3. Previous round\n' "$(issue_tree "$s")"
  if [ "$r" -gt 1 ]; then
    jq -r '.summaries[-1] | "Moderator summary (R\(.round)): \(.summary)"' <<<"$st"
    echo "Replies of round $((r - 1)) (read them): $(for q in $(jq -r '.panelists[].id' <<<"$sj"); do printf '%s ' "$s/r$((r - 1))/$q.md"; done)"
  else
    echo "(this is the opening round)"
  fi
  printf '\n## 5. User interventions\n'
  local iv; iv=$(interventions_for "$s" "$p"); printf '%s\n' "${iv:-(none)}"
  printf '\n## 6. Your question\n'
  echo "$((limit - r)) rounds are left after this one; the discussion concludes by round $limit. Help it converge: focus on the issues still open or contested rather than opening new ones."
  if [ "$kind" = debate ]; then
    jq -r --arg p "$p" '.debate as $d
      | if ($d.pro | index($p)) != null then "Your role in debate \($d.id): you argue FOR issue \($d.issue)."
        elif ($d.con | index($p)) != null then "Your role in debate \($d.id): you argue AGAINST issue \($d.issue)."
        else "Your role in debate \($d.id): you observe the debate on issue \($d.issue)." end' <<<"$st"
  fi
  jq -r --arg p "$p" --argjson r "$r" '.questions[$p] // (if $r == 1
    then "This is the opening round. Give your position on the topic: the main issues you see, where you stand on each, and why."
    else "Respond to the latest round: where do you now stand on the open and contested issues, and why?" end)' <<<"$st"
  cat <<EOF

## 7. How to reply
Write your reply as a Markdown file at:
$s/r$r/$p.md
Write the whole file in one go when you are done: the file appearing is how your reply is collected. Do not answer in the terminal.
Then write one line to the file named by \$NOA_RESULT: "replied $s/r$r/$p.md".
Last, if this message starts with a [noa-timeline …] line, run the command in it inside your sandbox (Noa queues the post there) with --from-result "$s/r$r/$p.md".

The file starts with this header (every line in it is optional):
---
issues: [A]          # the issues your reply is about
reply_to: [r1/codex] # the replies you answer, as r<N>/<part>
stance: {A: against} # your position per issue: for, against, neutral or unknown
---
Then your reply.

Issue ids: $(jq -r 'if (.issues | length) == 0 then "(none yet)" else [.issues[].id] | join(", ") end' <<<"$st")
EOF
}

cmd_brief_moderator() {
  local s=$1 r=$2 sj st kind limit cap
  sj=$(sess "$s"); st=$(state "$s")
  kind=$(round_kind "$s" "$r"); limit=$(jq -r .round_limit <<<"$st"); cap=$(jq -r .round_limit_cap <<<"$sj")
  cat <<EOF
## 1. Topic and round
Topic: $(jq -r .topic <<<"$sj")
Round: $r of $limit ($(if [ "$kind" = debate ]; then jq -r '"debate \(.debate.id) on issue \(.debate.issue)"' <<<"$st"; else echo "open discussion"; fi))
Panelists: $(jq -r '[.panelists[].id] | join(", ")' <<<"$sj")
Moderator: noa (you)

## 2. Issue tree
$(issue_tree "$s")

## 3. Minutes so far
$(jq -r '.minutes | to_entries[] | select(.value | length > 0) | "\(.key):", (.value[] | "- \(.text)")' <<<"$st")

## 4. Replies this round
$(replies_of_round "$s" "$r")
## 5. User interventions
$(iv=$(interventions_for "$s" moderator); printf '%s' "${iv:-(none)}")

## 6. This round
EOF
  if [ "$kind" = debate ]; then
    jq -r '.debate | "Debate \(.id) on issue \(.issue): pro \(.pro | join(", ")) · con \(.con | join(", ")) · exchange \(.exchanges + 1) of \(.max).",
      "Give a \"verdict\" once the debate is settled; otherwise the next exchange runs. It is required on the last exchange."' <<<"$st"
  fi
  cat <<EOF
$((limit - r)) rounds are left after this one; the discussion must reach a conclusion by round $limit. Narrow the questions to the issues still open or contested, mark settled ones agreed, and open no new side issues unless they decide the topic. If the issues are settled sooner, give the "conclusion" now.
Only if the discussion clearly cannot converge within the limit ($limit), you may change it with "round_limit": raise it (at most $cap) if more rounds would settle it, or lower it (not below $r). Say why in the summary. A "conclusion" ends the discussion, so leave it out whenever the new limit is above $r.

## 7. Your output
Summarize the round, update the issue tree and the minutes, and ask each panelist the next question. Write ONLY this JSON to the file:
$s/r$r/moderator.json
Write the whole file in one go when you are done. Do not answer in the terminal.
Then write one line to the file named by \$NOA_RESULT: "moderated $s/r$r/moderator.json".
Last, if this message starts with a [noa-timeline …] line, run the command in it inside your sandbox (Noa queues the post there) with --from-result "\$NOA_RESULT" and the round's summary as --summary.

{ "summary": "…",
  "issue_ops": [{"op":"add","id":"C","parent":null,"title":"…"},
                {"op":"set_state","id":"B","state":"contested"},
                {"op":"set_stance","id":"B","part":"codex","pos":"against","basis":"r$r/codex"}],
  "minutes_ops": [{"op":"add","section":"decisions","text":"…","issues":["A"]}],
  "questions": {"codex": "…"},
$(if [ "$kind" = debate ]; then echo '  "verdict": {"outcome":"agreed","rationale":"…"},'; else echo '  "propose_debate": {"issue":"B","pro":["claude"],"con":["codex"]},'; fi)
  "close": false }

Only "summary" is required. Rules:
- issue ids: 1-16 letters, digits, '-' or '_'; existing: $(jq -r 'if (.issues | length) == 0 then "(none yet)" else [.issues[].id] | join(", ") end' <<<"$st")
- states: open, contested, agreed, conditional, deferred
- stance pos: for, against, neutral, unknown; "basis" is a reply id r<N>/<part> from this or an earlier round
- minutes sections: decisions, contested, open_questions, actions
- panelists (for questions, stances and debate sides): $(jq -r '[.panelists[].id] | join(", ")' <<<"$sj")
- a panelist with no question gets a default one
$(if [ "$kind" = debate ]; then echo '- verdict: outcome agreed, conditional or deferred; it ends the debate'; else echo '- propose_debate: a debate on one issue; it runs once the user approves it'; fi)
- conclusion: your answer to the topic, deciding it yourself where the panel did not agree; it ends the discussion. Required in the last round, unless "round_limit" raises the limit past it
- round_limit: a new round limit, only as section 6 allows
- close: true ends the discussion and needs a "conclusion"
EOF
}

cmd_intervene() {
  local s=$1 to="" text=""; shift
  while [ $# -gt 0 ]; do
    case $1 in --to) to=$2; shift 2 ;; --text) text=$2; shift 2 ;; *) die "intervene: unknown option $1" ;; esac
  done
  [ -n "$to" ] && [ -n "$text" ] || die "intervene: --to and --text are required"
  sess "$s" | jq -e --arg t "$to" '$t == "all" or $t == "moderator" or any(.panelists[]; .id == $t)' >/dev/null \
    || die "intervene: --to must be all, moderator or a panelist id"
  jq -nc --arg to "$to" --arg text "$text" --argjson r "$(state "$s" | jq .round)" \
    '{to: $to, text: $text, after_round: $r, at: (now | floor)}' >>"$s/interventions.jsonl"
  echo ok
}

reply_header() { # file -> JSON {issues, reply_to, stance}
  awk 'NR==1 && $0 != "---" {exit} NR==1 {next} $0 == "---" {exit} {print}' "$1" | jq -R -s '
    def items: gsub("^\\s*\\[|\\]\\s*$"; "") | split(",") | map(gsub("^\\s+|\\s+$"; "")) | map(select(. != ""));
    split("\n") | map(sub("\\s+#.*$"; "")) | map(select(test("^[a-z_]+:")))
    | map(capture("^(?<k>[a-z_]+):\\s*(?<v>.*)$")) | (map({(.k): .v}) | add // {})
    | {issues: ((.issues // "") | items), reply_to: ((.reply_to // "") | items),
       stance: ((.stance // "") | gsub("^\\s*\\{|\\}\\s*$"; "") | split(",") | map(select(test(":")))
                | map(capture("^\\s*(?<k>[^:]+?)\\s*:\\s*(?<v>.*?)\\s*$")) | map({(.k): .v}) | add // {})}'
}

cmd_validate_reply() {
  local s=$1 r=$2 p=$3 f=${4:-} h probs
  f=${f:-$s/r$r/$p.md}
  [ -s "$f" ] || { correction "r$r/$p" "$f" "the reply file is missing or empty"; exit 1; }
  h=$(reply_header "$f") || { correction "r$r/$p" "$f" "the header between the --- lines could not be read"; exit 1; }
  probs=$(jq -r --argjson st "$(state "$s")" --argjson h "$h" -n '
    def inl($a): . as $x | any($a[]; . == $x);
    [$st.issues[].id] as $ids
    | ($h.issues[] | select(((.) | inl($ids) | not)) | "issues: unknown issue \(tojson)"),
      ($h.stance | to_entries[]
        | (if ((.key) | inl($ids) | not) then "stance: unknown issue \(.key | tojson)" else empty end),
          (if ([.value] | inside(["for","against","neutral","unknown"])) | not
           then "stance: \(.key): \(.value | tojson) must be for, against, neutral or unknown" else empty end)),
      ($h.reply_to[] | select(test("^r[0-9]+/[A-Za-z0-9_-]+$") | not) | "reply_to: \(tojson) is not a reply id r<N>/<part>")')
  local body; body=$(awk 'NR==1 && $0=="---" {h=1; next} h && $0=="---" {h=0; next} !h' "$f" | tr -d '[:space:]')
  [ -n "$body" ] || probs=$(printf '%s\n%s' "$probs" "the reply has no text after the header" | sed '/^$/d')
  if [ -n "$probs" ]; then lines_to_correction "r$r/$p" "$f" "$probs"; exit 1; fi
  echo ok
}

# Prints problems (one per line) for a moderator output; empty when valid.
moderator_problems() { # session round text
  local s=$1 r=$2 text=$3 kind refs
  kind=$(round_kind "$s" "$r")
  refs=$(for ((k = 1; k <= r; k++)); do for p in $(jq -r '.panelists[].id' "$s/session.json"); do
    [ -s "$s/r$k/$p.md" ] && printf 'r%s/%s\n' "$k" "$p"; done; done | jq -R . | jq -s .)
  jq -r --argjson sj "$(sess "$s")" --argjson st "$(state "$s")" --argjson r "$r" --arg kind "$kind" \
    --argjson refs "$refs" '
    def inl($a): . as $x | any($a[]; . == $x);
    def blank: (. // "") | (type != "string") or (gsub("\\s"; "") == "");
    [$sj.panelists[].id] as $parts
    | . as $o
    | ($st.issues | map(.id)) as $old
    | ([($o.issue_ops // [])[] | select(.op == "add") | .id]) as $added
    | ($old + $added) as $ids
    | ($o.round_limit // null) as $rl
    | (if $rl != null then $rl else $st.round_limit end) as $limit
    | ($r >= $limit) as $last
    | [ (keys - ["summary","issue_ops","minutes_ops","questions","propose_debate","verdict","conclusion","round_limit","close"])[]
          | "unknown field \(tojson)" ],
      [ if ($o.summary | blank) then "\"summary\" is empty" else empty end ],
      [ ($o.issue_ops // []) | to_entries[] | "issue_ops[\(.key)]" as $at | .value
        | if .op == "add" then
            (if (.id | type) != "string" or (.id | test("^[A-Za-z0-9_-]{1,16}$") | not) then "\($at): issue id \(.id | tojson) must be 1-16 letters, digits, - or _"
             elif ((.id) | inl($old)) then "\($at): issue \(.id) already exists" else empty end),
            (if .parent != null and ((.parent) | inl($ids) | not) then "\($at): unknown parent \(.parent | tojson)" else empty end),
            (if (.title | blank) then "\($at): title is empty" else empty end)
          elif .op == "set_state" then
            (if ((.id) | inl($ids) | not) then "\($at): unknown issue \(.id | tojson)" else empty end),
            (if ([.state] | inside(["open","contested","agreed","conditional","deferred"])) | not
             then "\($at): unknown state \(.state | tojson); expected open, contested, agreed, conditional or deferred" else empty end)
          elif .op == "set_stance" then
            (if ((.id) | inl($ids) | not) then "\($at): unknown issue \(.id | tojson)" else empty end),
            (if ((.part) | inl($parts) | not) then "\($at): unknown panelist \(.part | tojson)" else empty end),
            (if ([.pos] | inside(["for","against","neutral","unknown"])) | not then "\($at): unknown pos \(.pos | tojson)" else empty end),
            (if .basis != null and ((.basis) | inl($refs) | not) then "\($at): basis \(.basis | tojson) is not a reply id (r<N>/<part>)" else empty end)
          else "\($at): unknown op \(.op | tojson); expected add, set_state or set_stance" end ],
      [ $added | group_by(.)[] | select(length > 1) | "issue_ops: issue \(.[0]) is added more than once" ],
      [ ($o.minutes_ops // []) | to_entries[] | "minutes_ops[\(.key)]" as $at | .value
        | (if .op != "add" then "\($at): unknown op \(.op | tojson); expected add" else empty end),
          (if ([.section] | inside(["decisions","contested","open_questions","actions"])) | not
           then "\($at): unknown section \(.section | tojson)" else empty end),
          (if (.text | blank) then "\($at): text is empty" else empty end),
          ((.issues // [])[] | select(((.) | inl($ids) | not)) | "\($at): unknown issue \(tojson)") ],
      [ ($o.questions // {}) | keys[] | select(((.) | inl($parts) | not)) | "questions: unknown panelist \(tojson)" ],
      [ if $o.propose_debate != null then
          ($o.propose_debate) as $d
          | (if $kind == "debate" then "propose_debate: a debate is already running" else empty end),
            (if ($ids | index($d.issue)) == null then "propose_debate: unknown issue \($d.issue | tojson)" else empty end),
            (if (($d.pro // []) | length) == 0 or (($d.con // []) | length) == 0 then "propose_debate: both pro and con need a panelist" else empty end),
            ((($d.pro // []) + ($d.con // []))[] | select(((.) | inl($parts) | not)) | "propose_debate: unknown panelist \(tojson)"),
            ((($d.pro // []) + ($d.con // [])) | group_by(.)[] | select(length > 1) | "propose_debate: \(.[0] | tojson) is named more than once")
        else empty end ],
      [ if $o.verdict != null and $kind != "debate" then "verdict: only allowed in a debate round"
        elif $o.verdict != null then
          (if ([$o.verdict.outcome] | inside(["agreed","conditional","deferred"])) | not
           then "verdict: unknown outcome \($o.verdict.outcome | tojson); expected agreed, conditional or deferred" else empty end),
          (if ($o.verdict.rationale | blank) then "verdict: \"rationale\" is empty" else empty end)
        elif $kind == "debate" and ($st.debate.exchanges + 1) >= $st.debate.max then
          "verdict: required, this was the last of \($st.debate.max) exchanges of debate \($st.debate.id)"
        elif $kind == "debate" and $last then "verdict: required, debate \($st.debate.id) cannot go on after the last round"
        else empty end ],
      [ if $rl != null then
          (if ($rl | type) != "number" or $rl != ($rl | floor) then "round_limit: must be a whole number"
           elif $rl < $r then "round_limit: \($rl) is below this round (\($r))"
           elif $rl > $sj.round_limit_cap then "round_limit: \($rl) is above the most allowed (\($sj.round_limit_cap))" else empty end)
        else empty end ],
      [ ($o.conclusion | blank | not) as $has
        | (if ($has | not) and ($last or $o.close == true) then
             "conclusion: required, \(if $last then "this is the last round" else "\"close\" is true" end); give your answer to the topic, deciding it yourself where the panel did not agree"
           else empty end),
          (if $has and $rl != null and $rl > $r then
             "conclusion: leave it out when round_limit (\($rl)) leaves rounds after this one (\($r)); a conclusion ends the discussion"
           else empty end) ]
    | .[]' <<<"$text"
}

load_moderator() { # session round file -> prints text or exits with correction
  local f=$3
  [ -f "$f" ] || { correction "r$2/moderator" "$f" "the file does not exist"; exit 1; }
  local text; text=$(strip_fence "$f")
  jq -e 'type == "object"' >/dev/null 2>&1 <<<"$text" || { correction "r$2/moderator" "$f" "not valid moderator JSON (one JSON object expected)"; exit 1; }
  printf '%s' "$text"
}

cmd_validate_moderator() {
  local s=$1 r=$2 f=${3:-} text probs
  sess "$s" >/dev/null; f=${f:-$s/r$r/moderator.json}
  text=$(load_moderator "$s" "$r" "$f")
  probs=$(moderator_problems "$s" "$r" "$text")
  if [ -n "$probs" ]; then lines_to_correction "r$r/moderator" "$f" "$probs"; exit 1; fi
  echo ok
}

cmd_apply() {
  local s=$1 r=$2 f text probs kind
  sess "$s" >/dev/null; f="$s/r$r/moderator.json"
  [ "$(state "$s" | jq .round)" -eq $((r - 1)) ] || die "apply: round $r is not the next round (state is at $(state "$s" | jq .round))"
  ! state "$s" | jq -e .closed >/dev/null || die "apply: the discussion has ended"
  text=$(load_moderator "$s" "$r" "$f")
  probs=$(moderator_problems "$s" "$r" "$text")
  if [ -n "$probs" ]; then lines_to_correction "r$r/moderator" "$f" "$probs"; exit 1; fi
  kind=$(round_kind "$s" "$r")
  state "$s" | jq --argjson o "$text" --argjson r "$r" --arg kind "$kind" '
    .round = $r
    | reduce ($o.issue_ops // [])[] as $op (.;
        if $op.op == "add" then .issues += [{id: $op.id, parent: $op.parent, title: $op.title, state: "open", stances: {}}]
        elif $op.op == "set_state" then .issues |= map(if .id == $op.id then .state = $op.state else . end)
        else .issues |= map(if .id == $op.id then .stances[$op.part] = {pos: $op.pos, basis: $op.basis} else . end) end)
    | reduce ($o.minutes_ops // [])[] as $m (.; .minutes[$m.section] += [{text: $m.text, issues: ($m.issues // []), round: $r}])
    | .questions = ($o.questions // {})
    | .summaries += [{round: $r, summary: $o.summary}]
    | (if $o.round_limit != null then .round_limit = $o.round_limit else . end)
    | (if $kind == "debate" then
         .debate.exchanges += 1
         | (if $o.verdict != null then
              .debate.verdict = $o.verdict
              | .debate.status = "settled"
              | (.debate.issue) as $iss
              | .issues |= map(if .id == $iss then .state = $o.verdict.outcome else . end)
              | .debates += [.debate] | .debate = null
            else . end)
       else . end)
    | (if $o.propose_debate != null then
         .debate = {id: "d\((.debates | length) + 1)", issue: $o.propose_debate.issue, pro: $o.propose_debate.pro,
                    con: $o.propose_debate.con, exchanges: 0, max: 3, status: "proposed", by: "moderator"}
       else . end)
    | (if ($o.conclusion // "" | gsub("\\s"; "")) != "" then .conclusion = $o.conclusion | .closed = true else . end)' \
    | put_state "$s"
  cmd_status "$s"
}

cmd_debate() {
  local s=$1 issue="" pro="" con="" act=""; shift
  while [ $# -gt 0 ]; do
    case $1 in
      --issue) issue=$2; shift 2 ;; --pro) pro=$2; shift 2 ;; --con) con=$2; shift 2 ;;
      --approve) act=approve; shift ;; --decline) act=decline; shift ;;
      *) die "debate: unknown option $1" ;;
    esac
  done
  local st; st=$(state "$s")
  ! jq -e .closed <<<"$st" >/dev/null || die "debate: the discussion has ended"
  case $act in
    approve)
      jq -e '.debate.status == "proposed"' <<<"$st" >/dev/null || die "debate: no proposed debate to approve"
      jq '.debate.status = "active"' <<<"$st" | put_state "$s" ;;
    decline)
      jq -e '.debate.status == "proposed"' <<<"$st" >/dev/null || die "debate: no proposed debate to decline"
      jq '.debates += [.debate + {status: "declined"}] | .debate = null' <<<"$st" | put_state "$s" ;;
    *)
      [ -n "$issue" ] && [ -n "$pro" ] && [ -n "$con" ] || die "debate: --issue, --pro and --con are required"
      jq -e '.debate == null or .debate.status == "proposed"' <<<"$st" >/dev/null || die "debate: a debate is already running"
      jq -n --argjson st "$st" --argjson sj "$(sess "$s")" --arg i "$issue" --arg pro "$pro" --arg con "$con" -e '
        ($pro | split(",")) as $p | ($con | split(",")) as $c | [$sj.panelists[].id] as $parts
        | any($st.issues[]; .id == $i) and ($p + $c | all(. as $x | $parts | index($x) != null))
          and (($p + $c) | length) == (($p + $c) | unique | length)' >/dev/null \
        || die "debate: unknown issue or panelist, or a panelist on both sides"
      jq --arg i "$issue" --arg pro "$pro" --arg con "$con" \
        '.debate = {id: "d\((.debates | length) + 1)", issue: $i, pro: ($pro | split(",")), con: ($con | split(",")),
                    exchanges: 0, max: 3, status: "active", by: "user"}' <<<"$st" | put_state "$s" ;;
  esac
  cmd_status "$s"
}

cmd_status() {
  local s=$1
  jq -n --argjson sj "$(sess "$s")" --argjson st "$(state "$s")" '
    {id: $sj.id, round: $st.round, round_limit: $st.round_limit, closed: $st.closed,
     next_round: (if $st.closed then null else $st.round + 1 end),
     next_kind: (if $st.closed then null elif $st.debate != null and $st.debate.status == "active" then "debate" else "open" end),
     debate: $st.debate, issues: ($st.issues | map({id, state})), conclusion: $st.conclusion}'
}

cmd_extend() { # widget +1/+3: raise the round limit of a discussion that has not ended
  local s=$1 n=$2
  case $n in ''|*[!0-9]*) die "extend: N must be a number" ;; esac
  ! state "$s" | jq -e .closed >/dev/null || die "extend: the discussion has ended"
  state "$s" | jq --argjson n "$n" '.round_limit += $n' | put_state "$s"
  state "$s" | jq -r '"round_limit \(.round_limit)"'
}

cmd_close() {
  local s=$1 c=""; shift
  while [ $# -gt 0 ]; do case $1 in --conclusion) c=$2; shift 2 ;; *) die "close: unknown option $1" ;; esac; done
  [ -n "$c" ] || die "close: --conclusion is required"
  state "$s" | jq --arg c "$c" '.conclusion = $c | .closed = true | .closed_by = "human"' | put_state "$s"
  echo ok
}

head_lines() { # session -> provenance bullet lines
  jq -rn --argjson sj "$(sess "$1")" --argjson st "$(state "$1")" '
    "- ラウンド: \($st.round)（上限 \($st.round_limit)）・\(if $st.closed then "終了" else "進行中" end)",
    "- 進行役: noa（\($sj.moderator.kind)）・パネル: \([$sj.panelists[].id] | join(", "))",
    "- 作業ディレクトリ: \($sj.repo)",
    (if $sj.follow_up != null then "- 引き継ぎ元: \($sj.follow_up.session_id)（版 \($sj.follow_up.source_rev)）・\($sj.follow_up.source_topic)" else empty end)'
}

minutes_body() {
  state "$1" | jq -r '
    def sec($k; $t): if (.minutes[$k] | length) > 0 then "## \($t)", (.minutes[$k][] | "- \(.text)\(if (.issues | length) > 0 then "（\(.issues | join(", "))）" else "" end)"), "" else empty end;
    sec("decisions"; "決定事項"), sec("contested"; "対立点"), sec("open_questions"; "未解決の問い"), sec("actions"; "次のアクション")'
}

cmd_minutes() {
  local s=$1
  printf '# 議事録: %s\n\n' "$(jq -r '.topic | split("\n")[0]' "$s/session.json")"
  head_lines "$s"; echo
  minutes_body "$s"
  echo "## ラウンドの要約"
  state "$s" | jq -r '.summaries[] | "- R\(.round): \(.summary)"'
}

cmd_report() {
  local s=$1
  printf '# %s\n\n' "$(jq -r '.topic | split("\n")[0]' "$s/session.json")"
  head_lines "$s"; echo
  state "$s" | jq -r 'if .conclusion then "## 結論\n\(.conclusion)\n" else empty end'
  minutes_body "$s"
  printf '## 論点\n%s\n' "$(issue_tree "$s")"
  state "$s" | jq -r '(.debates | map(select(.verdict != null)))
    | if length > 0 then "\n## ディベート", (.[] | "- \(.id)（論点 \(.issue)）: \(.verdict.outcome) — \(.verdict.rationale)") else empty end'
}

cmd_implement() {
  local s=$1 task
  task="$s/implementation.md"
  {
    printf '# Implementation request from discussion %s\n\n' "$(jq -r .id "$s/session.json")"
    printf 'This file (%s) is the outcome of a moderated discussion between coding agents. Implement its decisions and next actions in this repository.\n\n' "$task"
    printf -- '- Follow the decisions. Where an issue is only conditionally agreed, keep to its conditions.\n'
    printf -- '- Leave open questions and contested points undecided; list them in your final report.\n'
    printf -- '- Do not push or publish anything.\n\n'
    cmd_report "$s"
  } >"$task"
  printf '%s\n' "$task"
}

cmd_task() {
  local s=$1 action="" title="" main=(); shift
  while [ $# -gt 0 ]; do
    case $1 in --action) action=$2; shift 2 ;; --title) title=$2; shift 2 ;; --main) main=(--main); shift ;; *) die "task: unknown option $1" ;; esac
  done
  [ -n "$action" ] || die "task: --action is required"
  local tasks_sh="$here/../../noa-tasks/scripts/noa-tasks.sh"
  [ -x "$tasks_sh" ] || die "task: the noa-tasks skill is not next to this one ($tasks_sh)"
  [ -n "$title" ] || title=$(jq -rn --arg a "$action" '$a | split("\n")[0] | .[0:120]')
  local body; body=$(
    printf '## 実施するアクション\n%s\n\n' "$action"
    printf '## 議論の出典\n- ディスカッション: %s\n- トピック: %s\n- 記録: %s\n\n' \
      "$(jq -r .id "$s/session.json")" "$(jq -r '.topic | split("\n")[0]' "$s/session.json")" "$s"
    state "$s" | jq -r 'if .conclusion then "## 結論\n\(.conclusion)\n" else empty end'
    printf '## 関連する論点\n%s\n\n' "$(issue_tree "$s")"
    state "$s" | jq -r 'if (.minutes.decisions | length) > 0 then "## 決定事項", (.minutes.decisions[] | "- \(.text)") else empty end'
  )
  (cd "$(jq -r .repo "$s/session.json")" && "$tasks_sh" create ${main[@]+"${main[@]}"} --title "$title" --labels discussion --body "$body")
}

[ $# -gt 0 ] || { usage; exit 2; }
c=$1; shift
case $c in
  -h|--help|help) usage ;;
  init) cmd_init "$@" ;;
  brief-panelist) [ $# -eq 3 ] || die "usage: brief-panelist SESSION ROUND PART"; cmd_brief_panelist "$@" ;;
  brief-moderator) [ $# -eq 2 ] || die "usage: brief-moderator SESSION ROUND"; cmd_brief_moderator "$@" ;;
  intervene) [ $# -ge 1 ] || die "usage: intervene SESSION --to T --text X"; cmd_intervene "$@" ;;
  validate-reply) [ $# -ge 3 ] || die "usage: validate-reply SESSION ROUND PART [FILE]"; cmd_validate_reply "$@" ;;
  validate-moderator) [ $# -ge 2 ] || die "usage: validate-moderator SESSION ROUND [FILE]"; cmd_validate_moderator "$@" ;;
  apply) [ $# -eq 2 ] || die "usage: apply SESSION ROUND"; cmd_apply "$@" ;;
  debate) [ $# -ge 2 ] || die "usage: debate SESSION ..."; cmd_debate "$@" ;;
  status) [ $# -eq 1 ] || die "usage: status SESSION"; cmd_status "$@" ;;
  extend) [ $# -eq 2 ] || die "usage: extend SESSION N"; cmd_extend "$@" ;;
  close) [ $# -ge 1 ] || die "usage: close SESSION --conclusion TEXT"; cmd_close "$@" ;;
  minutes) [ $# -eq 1 ] || die "usage: minutes SESSION"; cmd_minutes "$@" ;;
  report) [ $# -eq 1 ] || die "usage: report SESSION"; cmd_report "$@" ;;
  implement) [ $# -eq 1 ] || die "usage: implement SESSION"; cmd_implement "$@" ;;
  task) [ $# -ge 1 ] || die "usage: task SESSION --action TEXT"; cmd_task "$@" ;;
  *) usage >&2; exit 2 ;;
esac
