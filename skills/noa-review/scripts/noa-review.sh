#!/usr/bin/env bash
# Deterministic parts of a multi-agent review run from the noa-review skill:
# target capture, briefs, reply validation, the finding fold, report and fix task.
set -euo pipefail

prog=noa-review
MAX_FILES=400
MAX_TOTAL=$((24 * 1024 * 1024))
MAX_DIFF=$((4 * 1024 * 1024))
MAX_FILE=$((1024 * 1024))

usage() {
  cat <<'EOF'
usage: noa-review.sh <command> [options]

  init [--repo DIR] [--kind git|files|document] [--base REF] [--head REF]
       [--path P]... [--paths-from FILE] [--document FILE] [--workdir DIR]
       [--panel ID=LENS,...] [--lead ID] [--max-rounds N] [--request TEXT]
       [--recheck PREV_SESSION_DIR]
      Capture the target into <repo>/.noa/reviews/skill-<ms>/ and print the
      session directory. --head defaults to the work tree (HEAD + uncommitted +
      untracked). LENS: correctness security performance design tests ux_docs,
      or custom:<text>. Default panel: claude=correctness,codex=security,agy=design.
  brief --session DIR --round N --part ID|lead
      Write briefs/r<N>-<part>.md for a reviewer or the lead and print its path.
  validate-reviewer --session DIR --round N --reviewer ID FILE
  validate-lead --session DIR --round N FILE
      Exit 0 if the reply is acceptable; otherwise print the correction note
      (send it to the worker as is) and exit 1.
  state --session DIR [--through N]
      Print the folded findings (JSON) from accepted replies of rounds 1..N.
  report --session DIR [--ended-by-user]
      Write <session>/report.md from the accepted replies and print its path.
  unreviewed --session DIR
      Print captured files that no reviewer's coverage.reviewed covers.
  fix-task --session DIR --ids F1,F2
      Write <session>/fix-<n>.md and print its path.
EOF
}

die() { printf '%s: %s\n' "$prog" "$*" >&2; exit 2; }
need() { command -v "$1" >/dev/null 2>&1 || die "$1 is required"; }
need jq; need git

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

sha256() {
  if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d' ' -f1
  else sha256sum "$1" | cut -d' ' -f1; fi
}
now_ms() { echo $(( $(date +%s) * 1000 )); }

# Isolate git from the caller's environment and settings.
while IFS= read -r v; do unset "$v"; done < <(env | sed -n 's/^\(GIT_[A-Za-z0-9_]*\)=.*/\1/p')
g() {
  git -c core.fsmonitor=false -c core.quotePath=false -c color.ui=false \
      -c diff.external= -c diff.noprefix=false -c diff.mnemonicPrefix=false \
      -c diff.relative=false "$@"
}

is_text() { # file → 0 when no NUL in the first 8 KiB and valid UTF-8
  local f=$1 n
  n=$(head -c 8192 "$f" | LC_ALL=C tr -d '\000' | wc -c)
  [ "$n" -eq "$(head -c 8192 "$f" | wc -c)" ] || return 1
  iconv -f UTF-8 -t UTF-8 "$f" >/dev/null 2>&1
}
lines_of() { # count lines like an editor: a last line without \n counts
  local f=$1 n
  n=$(wc -l < "$f" | tr -d ' ')
  if [ -s "$f" ] && [ "$(tail -c1 "$f" | od -An -c | tr -d ' ')" != '\n' ]; then n=$((n + 1)); fi
  echo "$n"
}

ensure_gitignore() { # repo
  local dir=$1/.noa
  mkdir -p "$dir"
  [ -e "$dir/.gitignore" ] || printf '*\n' > "$dir/.gitignore"
}

strip_fence() { # file → normalized JSON on stdout, or exit 1
  local f=$1
  [ -f "$f" ] && [ ! -L "$f" ] || { echo "the file is missing or not a regular file"; return 1; }
  local first; first=$(head -n1 "$f")
  if [[ $first == '```'* ]]; then
    sed '1d;$d' "$f" | jq -c . 2>&1 || return 1
  else
    jq -c . "$f" 2>&1 || return 1
  fi
}

lens_text() {
  case $1 in
    correctness) echo "Logic errors, edge cases, error handling, concurrency, data loss, contract violations, regressions." ;;
    security) echo "Validation at system boundaries, injection, authn/authz, secrets, path traversal, unsafe deserialization, privilege, dependency risk." ;;
    performance) echo "Complexity, allocations and copies on hot paths, blocking I/O, unbounded growth, caching, startup cost." ;;
    design) echo "Boundaries and layering (the repo's AGENTS.md/CLAUDE.md rules), coupling, duplication, API shape, more code than the problem needs." ;;
    tests) echo "Changed behaviour without tests, weak assertions, flakiness, untested error paths." ;;
    ux_docs) echo "User-visible text, error messages, accessibility, docs/CHANGELOG/feature-list drift, comments." ;;
    *) return 1 ;;
  esac
}

# ---------------------------------------------------------------- init
cmd_init() {
  local repo=. kind=git base='' head='' workdir='' panel='claude=correctness,codex=security,agy=design'
  local lead=claude max_rounds=3 request='' recheck='' document=''
  local -a paths=()
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;;
      --kind) kind=$2; shift 2 ;;
      --base) base=$2; shift 2 ;;
      --head) head=$2; shift 2 ;;
      --path) paths+=("$2"); shift 2 ;;
      --paths-from) while IFS= read -r p; do [ -n "${p//[[:space:]]/}" ] && paths+=("$p"); done < "$2"; shift 2 ;;
      --document) document=$2; shift 2 ;;
      --workdir) workdir=$2; shift 2 ;;
      --panel) panel=$2; shift 2 ;;
      --lead) lead=$2; shift 2 ;;
      --max-rounds) max_rounds=$2; shift 2 ;;
      --request) request=$2; shift 2 ;;
      --recheck) recheck=$2; shift 2 ;;
      *) die "init: unknown option $1" ;;
    esac
  done
  case $max_rounds in ''|*[!0-9]*) die "--max-rounds must be 1..10" ;; esac
  [ "$max_rounds" -ge 1 ] && [ "$max_rounds" -le 10 ] || die "--max-rounds must be 1..10"
  case $kind in git|files|document) ;; *) die "--kind must be git, files or document" ;; esac

  # Panel → reviewers JSON.
  local reviewers='[]' entry id lens text n_custom=0 lid seen=' '
  local -a entries
  IFS=',' read -r -a entries <<< "$panel"
  for entry in "${entries[@]}"; do
    id=${entry%%=*}; lens=${entry#*=}
    [[ $id =~ ^(claude|codex|agy)(-[0-9]+)?$ ]] || die "panel id '$id' must be claude, codex or agy, optionally -<n>"
    case $seen in *" $id "*) die "panel id '$id' appears twice" ;; esac
    seen="$seen$id "
    if [[ $lens == custom:* ]]; then
      text=${lens#custom:}
      [ "${#text}" -ge 1 ] && [ "${#text}" -le 500 ] || die "a custom lens is 1-500 characters"
      n_custom=$((n_custom + 1))
      if [ "$n_custom" -eq 1 ]; then lid=custom; else lid=custom-$n_custom; fi
    else
      text=$(lens_text "$lens") || die "unknown lens '$lens'"
      lid=$lens
    fi
    reviewers=$(jq -c --arg id "$id" --arg lens "$lid" --arg text "$text" '. + [{id:$id, lens:$lens, checklist:$text}]' <<< "$reviewers")
  done
  local nrev; nrev=$(jq length <<< "$reviewers")
  [ "$nrev" -ge 2 ] && [ "$nrev" -le 6 ] || die "the panel needs 2-6 reviewers"
  [[ $lead =~ ^(claude|codex|agy)$ ]] || die "--lead must be claude, codex or agy"

  local top
  if [ "$kind" = document ]; then
    top=$(g -C "$repo" rev-parse --show-toplevel 2>/dev/null || (cd "$repo" && pwd))
  elif [ "$kind" = files ]; then
    top=$(g -C "$repo" rev-parse --show-toplevel 2>/dev/null || (cd "$repo" && pwd))
  else
    top=$(g -C "$repo" rev-parse --show-toplevel) || die "not a git work tree: $repo"
  fi
  [ -n "$workdir" ] || workdir=$top

  local root="$top/.noa/reviews" id ms sdir
  ensure_gitignore "$top"
  mkdir -p "$root"
  ms=$(now_ms); id="skill-$ms"; local k=1
  while ! mkdir "$root/$id" 2>/dev/null; do k=$((k + 1)); id="skill-$ms-$k"; done
  sdir="$root/$id"
  trap "rm -r $(printf %q "$sdir")" EXIT
  mkdir -p "$sdir/target/files" "$sdir/briefs"

  local files='[]' omitted='[]' total=0 label base_sha='' head_sha='' mb='' uncommitted=false
  add_file() { # path status lines bytes adds dels digest [from]
    files=$(jq -c --arg p "$1" --arg s "$2" --argjson l "$3" --argjson b "$4" --argjson a "$5" \
      --argjson d "$6" --arg h "$7" --arg from "${8:-}" \
      '. + [{path:$p, status:$s, lines:$l, bytes:$b, additions:$a, deletions:$d, digest:$h} + (if $from != "" then {from:$from} else {} end)]' <<< "$files")
  }
  omit() { omitted=$(jq -c --arg p "$1" --arg r "$2" '. + [{path:$p, reason:$r}]' <<< "$omitted"); }
  capture_copy() { # src relpath status adds dels [from]
    local src=$1 rel=$2 bytes
    bytes=$(wc -c < "$src" | tr -d ' ')
    if [ "$bytes" -gt "$MAX_FILE" ]; then omit "$rel" "over 1 MiB"; return; fi
    if ! is_text "$src"; then omit "$rel" "binary or not UTF-8"; return; fi
    mkdir -p "$sdir/target/files/$(dirname "$rel")"
    cp "$src" "$sdir/target/files/$rel"
    total=$((total + bytes))
    add_file "$rel" "$3" "$(lines_of "$src")" "$bytes" "$4" "$5" "sha256:$(sha256 "$src")" "${6:-}"
  }

  if [ "$kind" = git ]; then
    if [ -z "$base" ]; then
      base=$(g -C "$top" symbolic-ref --short refs/remotes/origin/HEAD 2>/dev/null || true)
      [ -n "$base" ] || { g -C "$top" rev-parse -q --verify main >/dev/null && base=main; } || true
      [ -n "$base" ] || { g -C "$top" rev-parse -q --verify master >/dev/null && base=master; } || true
      [ -n "$base" ] || die "no base: pass --base (no origin/HEAD, main or master)"
    fi
    base_sha=$(g -C "$top" rev-parse --verify "$base^{commit}") || die "unknown base $base"
    local headc=${head:-HEAD}
    head_sha=$(g -C "$top" rev-parse --verify "$headc^{commit}") || die "unknown head $headc"
    mb=$(g -C "$top" merge-base "$base_sha" "$head_sha") || die "no merge base between $base and $headc"
    local -a range=("$mb"); [ -n "$head" ] && range+=("$head")
    local -a spec=(--) p; for p in ${paths[@]+"${paths[@]}"}; do spec+=(":(top,literal)$p"); done
    g -C "$top" diff --no-color --no-ext-diff --no-textconv --find-renames "${range[@]}" "${spec[@]}" > "$sdir/target/diff.patch"
    # Changed files with numstat.
    local status_tsv="$sdir/.status"
    g -C "$top" diff --no-ext-diff --find-renames --name-status "${range[@]}" "${spec[@]}" > "$status_tsv"
    local numstat="$sdir/.numstat"
    g -C "$top" diff --no-ext-diff --find-renames --numstat -z "${range[@]}" "${spec[@]}" \
      | jq -Rrs 'split("\u0000") | . as $t | [range(0; length)] | reduce .[] as $i ({out:[], skip:0};
          if .skip > 0 then .skip -= 1
          elif ($t[$i] | test("^[0-9-]+\t[0-9-]+\t")) then
            ($t[$i] | split("\t")) as $f
            | if $f[2] == "" then .out += ["\($f[0])\t\($f[1])\t\($t[$i + 2])"] | .skip = 2
              else .out += ["\($f[0])\t\($f[1])\t\($f[2])"] end
          else . end) | .out[]' > "$numstat"
    local st p1 p2 a d
    while IFS=$'\t' read -r st p1 p2; do
      a=$(awk -F'\t' -v p="${p2:-$p1}" '$3 == p { print $1; exit }' "$numstat"); a=${a:-0}
      d=$(awk -F'\t' -v p="${p2:-$p1}" '$3 == p { print $2; exit }' "$numstat"); d=${d:-0}
      [ "$a" = - ] && a=0; [ "$d" = - ] && d=0
      case $st in
        D) add_file "$p1" deleted 0 0 "$a" "$d" "" ;;
        R*|C*)
          if [ -n "$head" ]; then g -C "$top" show "$head:$p2" > "$sdir/.blob" 2>/dev/null || true; capture_copy "$sdir/.blob" "$p2" renamed "$a" "$d" "$p1"
          else capture_copy "$top/$p2" "$p2" renamed "$a" "$d" "$p1"; fi ;;
        *)
          local s=modified; [ "$st" = A ] && s=added
          if [ -n "$head" ]; then g -C "$top" show "$head:$p1" > "$sdir/.blob" 2>/dev/null || true; capture_copy "$sdir/.blob" "$p1" "$s" "$a" "$d"
          elif [ -f "$top/$p1" ] && [ ! -L "$top/$p1" ]; then capture_copy "$top/$p1" "$p1" "$s" "$a" "$d"
          else omit "$p1" "not a regular file"; fi ;;
      esac
    done < "$status_tsv"
    rm -f "$status_tsv" "$numstat" "$sdir/.blob"
    if [ -z "$head" ]; then
      [ -z "$(g -C "$top" status --porcelain --untracked-files=no)" ] || uncommitted=true
      local u
      while IFS= read -r -d '' u; do
        [[ $u == .noa/* ]] && continue
        [ -f "$top/$u" ] && [ ! -L "$top/$u" ] || continue
        uncommitted=true
        (cd "$top" && g diff --no-color --no-ext-diff --no-index -- /dev/null "$u" >> "$sdir/target/diff.patch") || true
        capture_copy "$top/$u" "$u" untracked "$(lines_of "$top/$u")" 0
      done < <(g -C "$top" ls-files --others --exclude-standard -z "${spec[@]}")
    fi
    [ -s "$sdir/target/diff.patch" ] || die "差分がありません (empty diff from $base to ${head:-the work tree})"
    label="${head:-作業ツリー} … $base"
  elif [ "$kind" = files ]; then
    local f
    if g -C "$top" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
      while IFS= read -r -d '' f; do
        [[ $f == .noa/* ]] && continue
        [ -f "$top/$f" ] && [ ! -L "$top/$f" ] && capture_copy "$top/$f" "$f" plain 0 0
      done < <(g -C "$top" --literal-pathspecs ls-files -co --exclude-standard -z -- ${paths[@]+"${paths[@]}"})
    else
      local -a roots=(.); [ ${#paths[@]} -gt 0 ] && roots=("${paths[@]}")
      local root
      while IFS= read -r -d '' f; do
        f=${f#./}; capture_copy "$top/$f" "$f" plain 0 0
      done < <(cd "$top" && for root in "${roots[@]}"; do
        find "$root" \( -name '.*' -o -name target -o -name node_modules \) ! -path "$root" -prune -o -type f -print0
      done)
    fi
    : > "$sdir/target/diff.patch"
    label="$(basename "$top") ($(jq length <<< "$files") files)"
  else
    [ -n "$document" ] || die "--kind document needs --document FILE"
    [ "$(wc -c < "$document")" -le "$MAX_FILE" ] || die "the document is over 1 MiB"
    cp "$document" "$sdir/target/document.md"
    : > "$sdir/target/diff.patch"
    add_file document.md plain "$(lines_of "$document")" "$(wc -c < "$document" | tr -d ' ')" 0 0 "sha256:$(sha256 "$document")"
    label="document $(basename "$document")"
  fi

  local nfiles diffb; nfiles=$(jq length <<< "$files"); diffb=$(wc -c < "$sdir/target/diff.patch" | tr -d ' ')
  [ "$nfiles" -gt 0 ] || die "nothing to review: no text file was captured"
  [ "$nfiles" -le "$MAX_FILES" ] || die "$nfiles files exceed $MAX_FILES: narrow the paths with --path"
  [ "$total" -le "$MAX_TOTAL" ] || die "$total bytes exceed 24 MiB: narrow the paths with --path"
  [ "$diffb" -le "$MAX_DIFF" ] || die "the diff ($diffb bytes) exceeds 4 MiB: narrow the paths with --path"

  jq -n --arg name "$label" --arg repo "$top" --arg base "$base" --arg base_sha "$base_sha" \
    --arg head "$head" --arg head_sha "$head_sha" --arg mb "$mb" --argjson files "$files" \
    --argjson omitted "$omitted" --argjson diffb "$diffb" --arg dd "sha256:$(sha256 "$sdir/target/diff.patch")" \
    --argjson unc "$uncommitted" --argjson at "$(now_ms)" --arg doc "$(basename "${document:-}")" \
    '{label:$name, repo:$repo, files:$files, omitted:$omitted, diff_bytes:$diffb, diff_digest:$dd, captured_at:$at}
     + (if $base != "" then {base_ref:$base, base_sha:$base_sha, merge_base:$mb} else {} end)
     + (if $head_sha != "" then {head_sha:$head_sha} else {} end)
     + (if $head != "" then {head_ref:$head} else {} end)
     + (if $unc then {uncommitted:true} else {} end)
     + (if $doc != "" then {document_name:$doc} else {} end)' > "$sdir/target/manifest.json"

  local rc='null'
  if [ -n "$recheck" ]; then
    [ -f "$recheck/session.json" ] || die "--recheck: $recheck is not a noa-review session"
    local prev_state prev_id
    prev_id=$(jq -r .id "$recheck/session.json")
    prev_state=$(cmd_state --session "$recheck")
    rc=$(jq -c --arg pid "$prev_id" --slurpfile pm "$recheck/target/manifest.json" '
      def isin($a): . as $x | any($a[]; . == $x);
      (.verdict.must_fix // []) as $mf
      | {session:$pid, manifest_label:$pm[0].label, verdict:.verdict,
         previous:[.findings[] | select((.status) | isin(["open","agreed","disputed"]))
           | {key:"\($pid)/\(.id)", claim, location, severity, status, must_fix:(.id as $i | $mf | index($i) != null)}]}' <<< "$prev_state")
  fi

  jq -n --arg id "$id" --arg repo "$top" --arg workdir "$workdir" --arg kind "$kind" \
    --argjson max "$max_rounds" --arg lead "$lead" --argjson reviewers "$reviewers" \
    --arg request "$request" --argjson at "$(now_ms)" --argjson recheck "$rc" \
    '{id:$id, repo:$repo, workdir:$workdir, kind:$kind, request:$request, max_rounds:$max,
      lead:$lead, reviewers:$reviewers, created_at:$at} + (if $recheck != null then {recheck:$recheck} else {} end)' \
    > "$sdir/session.json"
  trap - EXIT
  echo "$sdir"
}

# ---------------------------------------------------------------- fold
# Folds accepted replies of rounds 1..N into findings. Reads r<k>/<reviewer>.json
# and r<k>/lead.json; a round's lead output is applied after its reviewers.
FOLD=$(cat <<'JQ'

def origins_of($raw): $raw | map(split("/")[0]) | unique;
reduce $rounds[] as $r ({findings:{}, raw:{}, placed:{}, verdict:null, rechecks:[], summaries:[], closed:false, coverage:{}};
  # Raw findings and stances of the round.
  reduce ($r.replies | to_entries[]) as $e (.;
    .coverage[$e.key] = ((.coverage[$e.key] // []) + ($e.value.coverage.reviewed // []))
    | reduce ($e.value.findings // [])[] as $f (.;
        .raw["\($e.key)/\($f.id)"] = ($f + {reviewer:$e.key, round:$r.round}))
    | reduce ($e.value.stances // [])[] as $s (.;
        if .findings[$s.finding] then
          .findings[$s.finding].stances[$e.key] = ($s + {round:$r.round})
        else . end))
  # Withdrawn: every origin withdrew.
  | .findings |= with_entries(
      .value as $f
      | if ($f.origins | length) > 0 and ($f.origins | all(. as $o | ($f.stances[$o].stance // "") == "withdraw"))
        then .value.status = "withdrawn" else . end)
  | if $r.lead then
      reduce ($r.lead.ops // [])[] as $op (.;
        if $op.op == "add" then
          .findings[$op.id] = ($op | del(.op, .from) + {sources:$op.from, origins:origins_of([$op.from[] | select(contains("/"))]), stances:{}, round:$r.round})
          | reduce $op.from[] as $k (.; .placed[$k] = $op.id)
        elif $op.op == "merge" then
          reduce $op.from[] as $k (.;
            if .findings[$k] then
              .findings[$op.id].sources += .findings[$k].sources
              | .findings[$op.id].origins = ((.findings[$op.id].origins + .findings[$k].origins) | unique)
              | .findings[$op.id].stances = (.findings[$k].stances + .findings[$op.id].stances)
              | .findings[$k].status = "merged" | .findings[$k].merged_into = $op.id
            else
              .findings[$op.id].sources += [$k]
              | .findings[$op.id].origins = ((.findings[$op.id].origins + [$k | split("/")[0]]) | unique)
              | .placed[$k] = $op.id
            end)
        elif $op.op == "update" then
          .findings[$op.id] += ($op | del(.op, .id))
        elif $op.op == "dismiss" then
          .placed[$op.raw] = "dismissed" | .raw[$op.raw].dismissed = $op.reason
        else . end)
      | .verdict = ($r.lead.verdict // .verdict)
      | .rechecks += [($r.lead.rechecks // [])[] + {round:$r.round}]
      | .summaries += [{round:$r.round, summary:$r.lead.summary}]
      | .closed = ($r.lead.close // false)
    else . end)
| .findings |= with_entries(.value.id = .key)
| .findings = (.findings | to_entries | map(.value) | sort_by(.round, .id))
JQ
)

rounds_json() { # session through → JSON array of {round, replies:{id:obj}, lead:obj|null}
  local s=$1 through=$2 out='[]' r rev j lead
  for ((r = 1; r <= through; r++)); do
    [ -d "$s/r$r" ] || break
    local reps='{}'
    for rev in $(jq -r '.reviewers[].id' "$s/session.json"); do
      [ -f "$s/r$r/$rev.json" ] || continue
      j=$(strip_fence "$s/r$r/$rev.json") || continue
      reps=$(jq -c --arg k "$rev" --argjson v "$j" '.[$k] = $v' <<< "$reps")
    done
    lead=null
    if [ -f "$s/r$r/lead.json" ]; then lead=$(strip_fence "$s/r$r/lead.json") || lead=null; fi
    out=$(jq -c --argjson r "$r" --argjson reps "$reps" --argjson lead "$lead" '. + [{round:$r, replies:$reps, lead:$lead}]' <<< "$out")
  done
  echo "$out"
}

cmd_state() {
  local s='' through=999
  while [ $# -gt 0 ]; do
    case $1 in --session) s=$2; shift 2 ;; --through) through=$2; shift 2 ;; *) die "state: unknown option $1" ;; esac
  done
  [ -f "$s/session.json" ] || die "not a session: $s"
  jq -n --argjson rounds "$(rounds_json "$s" "$through")" "$FOLD"
}

correction() { # kind path errors
  printf 'Your %s JSON could not be used:\n%s\n\nFix it and write the whole file again at:\n%s\n' "$1" "$3" "$2"
}

# ---------------------------------------------------------------- validate
COMMON_JQ=$(cat <<'JQ'

def isin($a): . as $x | any($a[]; . == $x);
def idok: type == "string" and test("^[A-Za-z0-9_-]{1,16}$");
def nonempty: type == "string" and (gsub("\\s"; "") | length) > 0;
def unknown($p; $allowed): (keys - $allowed) | map("\($p): unknown field \(.)");
def enum($p; $field; $vals):
  if (.[$field] | type) == "string" and (.[$field] | isin($vals)) then []
  else ["\($p).\($field): must be one of \($vals | join(", "))"] end;
def locerr($p; $m):
  if . == null then []
  elif type != "object" then ["\($p).location: must be null or an object"]
  else unknown("\($p).location"; ["path", "line", "end_line"])
    + (if (.path | type) != "string" or (.path | length) == 0 then ["\($p).location.path: required"]
       elif (.path | startswith("/")) or (.path | split("/") | index("..")) != null then ["\($p).location.path: must be relative, without .. or a leading /"]
       else
         .path as $path | ([$m.files[] | select(.path == $path)] | first) as $f
         | if $f == null then []
           else
             (if .line == null then []
              elif (.line | type) != "number" or .line < 1 or .line > $f.lines then ["\($p).location.line: must be in 1..\($f.lines) for \($path)"]
              else [] end)
             + (if .end_line == null then []
                elif .line == null then ["\($p).location.end_line: needs line"]
                elif (.end_line | type) != "number" or .end_line < .line or .end_line > $f.lines then ["\($p).location.end_line: must be in \(.line)..\($f.lines)"]
                else [] end)
           end
       end)
  end;
JQ
)

cmd_validate_reviewer() {
  local s='' round='' rev='' file=''
  while [ $# -gt 0 ]; do
    case $1 in --session) s=$2; shift 2 ;; --round) round=$2; shift 2 ;; --reviewer) rev=$2; shift 2 ;; -*) die "unknown option $1" ;; *) file=$1; shift ;; esac
  done
  [ -n "$s" ] && [ -n "$round" ] && [ -n "$rev" ] && [ -n "$file" ] || die "validate-reviewer needs --session --round --reviewer FILE"
  local errs j
  if ! j=$(strip_fence "$file"); then
    correction review "$file" "not valid JSON: $j"; return 1
  fi
  local st used
  st=$(cmd_state --session "$s" --through $((round - 1)))
  used=$(jq -c --arg r "$rev" '[.raw | to_entries[] | select(.value.reviewer == $r) | .value.id]' <<< "$st")
  errs=$(jq -r --argjson m "$(cat "$s/target/manifest.json")" --argjson sess "$(cat "$s/session.json")" \
    --argjson st "$st" --argjson round "$round" --arg rev "$rev" --argjson used "$used" "$COMMON_JQ"'
    ($sess.reviewers | map(.lens) + ["correctness","security","performance","design","tests","ux_docs","other"] | unique) as $cats
    | if type != "object" then ["the file must hold one JSON object"] else
    unknown("reply"; ["summary", "findings", "stances", "coverage", "reviewer"])
    + (if (.summary | nonempty) then [] else ["summary: required, non-empty"] end)
    + (if .reviewer == null or .reviewer == $rev then [] else ["reviewer: must be \($rev)"] end)
    + ((.findings // []) as $fs
       | (if ($fs | type) != "array" then ["findings: must be an array"]
          elif ($fs | length) > 50 then ["findings: \($fs | length) is over 50; merge and prioritize"]
          else [] end)
       + ([$fs[]? | .id] | group_by(.) | map(select(length > 1) | "findings: id \(.[0]) is used twice"))
       + [ $fs | to_entries[]? | .key as $i | .value | "findings[\($i)]" as $p
           | unknown($p; ["id","location","severity","category","confidence","claim","evidence","fix"])
             + (if (.id | idok) then [] else ["\($p).id: 1-16 ASCII letters, digits, - or _"] end)
             + (if ((.id) | isin($used)) and (.id | idok) then ["\($p).id: \(.id) was used in an earlier round"] else [] end)
             + (.location | locerr($p; $m))
             + enum($p; "severity"; ["critical","high","medium","low","info"])
             + enum($p; "category"; $cats)
             + enum($p; "confidence"; ["high","medium","low"])
             + (if (.claim | nonempty) and (.claim | length) <= 300 and ((.claim | contains("\n")) | not) then [] else ["\($p).claim: one line, 1-300 characters"] end)
             + (if (.evidence | nonempty) then [] else ["\($p).evidence: required"] end)
           | .[] ])
    + ((.stances // []) as $ss
       | if $round == 1 then (if ($ss | length) > 0 then ["stances: not allowed in round 1"] else [] end)
         else
           ([$st.findings[] | {key:.id, value:.}] | from_entries) as $F
           | ([$ss[]? | .finding] | group_by(.) | map(select(length > 1) | "stances: more than one stance on \(.[0])"))
           + [ $ss | to_entries[]? | .key as $i | .value | "stances[\($i)]" as $p
               | unknown($p; ["finding","stance","note","evidence","severity"])
                 + (if $F[.finding] == null then ["\($p).finding: \(.finding) does not exist"] else
                     ($F[.finding].origins | index($rev) != null) as $origin
                     | enum($p; "stance"; ["confirm","dispute","refine","unsure","withdraw"])
                     + (if $origin and ((.stance) | isin(["refine","withdraw"]) | not) then ["\($p).stance: you raised \(.finding); give refine or withdraw"]
                        elif ($origin | not) and .stance == "withdraw" then ["\($p).stance: only an origin may withdraw \(.finding)"] else [] end)
                   end)
                 + (if ((.stance) | isin(["dispute","refine"])) and ((.note | nonempty) | not) then ["\($p).note: required for \(.stance)"] else [] end)
                 + (if .severity == null or ((.severity) | isin(["critical","high","medium","low","info"])) then [] else ["\($p).severity: must be critical, high, medium, low or info"] end)
               | .[] ]
           + ([$st.findings[] | select((.status) | isin(["open","agreed","disputed"]))
               | select(.origins | index($rev) | not) | select(.stances[$rev] == null) | .id] as $req
              | ($req - [$ss[]? | .finding]) as $miss
              | if ($miss | length) > 0 then ["stances: missing \($miss | join(", ")) (give confirm, dispute, refine or unsure)"] else [] end)
         end)
    + ((.coverage // {}) as $c
       | ($m.files | map(.path)) as $paths
       | def covers($e): $e == "*" or ([$paths[] | select(. == $e or ($e | endswith("/")) and startswith($e))] | length) > 0;
         ($c | unknown("coverage"; ["reviewed","skipped"]))
       + [ ($c.reviewed // [])[] | select(covers(.) | not) | "coverage.reviewed: \(.) matches no captured file" ]
       + [ ($c.skipped // [])[] | select(covers(.path // "") | not) | "coverage.skipped: \(.path) matches no captured file" ])
    end | .[]' <<< "$j") || errs="validator failed on this reply"
  if [ -n "$errs" ]; then correction review "$file" "$errs"; return 1; fi
  echo "ok: $file accepted"
}

cmd_validate_lead() {
  local s='' round='' file=''
  while [ $# -gt 0 ]; do
    case $1 in --session) s=$2; shift 2 ;; --round) round=$2; shift 2 ;; -*) die "unknown option $1" ;; *) file=$1; shift ;; esac
  done
  [ -n "$s" ] && [ -n "$round" ] && [ -n "$file" ] || die "validate-lead needs --session --round FILE"
  local errs j
  if ! j=$(strip_fence "$file"); then
    correction lead "$file" "not valid JSON: $j"; return 1
  fi
  local prev cur
  prev=$(cmd_state --session "$s" --through $((round - 1)))
  # Raw findings of this round (reviewer replies of round N, lead excluded).
  cur=$(jq -n --argjson rounds "$(rounds_json "$s" "$round" | jq -c 'map(.lead = null)')" "$FOLD")
  errs=$(jq -r --argjson m "$(cat "$s/target/manifest.json")" --argjson sess "$(cat "$s/session.json")" \
    --argjson prev "$prev" --argjson cur "$cur" --argjson round "$round" "$COMMON_JQ"'
    ($sess.reviewers | map(.lens) + ["correctness","security","performance","design","tests","ux_docs","other"] | unique) as $cats
    | ($sess.max_rounds) as $max
    | ([$cur.raw | to_entries[] | select(.value.round == $round) | .key]) as $raws
    | ([$prev.findings[] | {key:.id, value:.}] | from_entries) as $F0
    | if type != "object" then ["the file must hold one JSON object"] else
    . as $out
    | unknown("lead"; ["summary","ops","questions","verdict","close","rechecks"])
    + (if (.summary | nonempty) then [] else ["summary: required, non-empty"] end)
    # Simulate ops to know live ids after this output.
    + ( reduce (.ops // [])[] as $op ({ids:($F0 | with_entries(.value = .value.status)), errs:[], placed:[]};
          if ($op | type) != "object" then .errs += ["ops: every op is an object"]
          elif $op.op == "add" then
            (if ($op.id | idok) | not then .errs += ["add: id 1-16 ASCII letters, digits, - or _"]
             elif .ids[$op.id] != null then .errs += ["add \($op.id): id is taken"] else . end)
            | .errs += ($op | unknown("add \($op.id)"; ["op","id","from","claim","location","severity","category","confidence","status","rationale","fix"]))
            | .errs += (if ($op.from | type) == "array" and ($op.from | length) > 0 then [] else ["add \($op.id): from must be non-empty"] end)
            | .errs += ($op | enum("add \($op.id)"; "severity"; ["critical","high","medium","low","info"]) + enum("add \($op.id)"; "category"; $cats)
                            + enum("add \($op.id)"; "confidence"; ["high","medium","low"]) + enum("add \($op.id)"; "status"; ["open","agreed","disputed","rejected"]))
            | .errs += (if ($op.claim | nonempty) and ($op.claim | length) <= 300 then [] else ["add \($op.id): claim, one line, 1-300 characters"] end)
            | .errs += (if ($op.rationale | nonempty) then [] else ["add \($op.id): rationale required"] end)
            | .errs += ($op.location | locerr("add \($op.id)"; $m))
            | .placed += ($op.from // []) | .ids[$op.id] = $op.status
          elif $op.op == "merge" then
            (if .ids[$op.id] == null or ((.ids[$op.id]) | isin(["merged","withdrawn","rejected"])) then .errs += ["merge \($op.id): not a live finding"] else . end)
            | reduce ($op.from // [])[] as $k (.;
                if (.ids[$k] != null) then .ids[$k] = "merged"
                elif (($k) | isin($raws)) then .placed += [$k]
                else .errs += ["merge \($op.id): \($k) is neither a raw finding of this round nor a finding"] end)
          elif $op.op == "update" then
            (if .ids[$op.id] == null then .errs += ["update \($op.id): no such finding"] else . end)
            | .errs += ($op | unknown("update \($op.id)"; ["op","id","claim","location","severity","category","confidence","status","rationale","fix"]))
            | .errs += (if ($op | keys - ["op","id"] | length) == 0 then ["update \($op.id): change at least one field"] else [] end)
            | .errs += (if $op.status == null or (($op.status) | isin(["open","agreed","disputed","rejected"])) then [] else ["update \($op.id): status must be open, agreed, disputed or rejected"] end)
            | .errs += (if $op.status == "rejected" and (($op.rationale | nonempty) | not) and (($F0[$op.id].rationale // "") | nonempty | not) then ["update \($op.id): rejected needs a rationale"] else [] end)
            | .errs += (if $op.location == null then [] else ($op.location | locerr("update \($op.id)"; $m)) end)
            | (if $op.status then .ids[$op.id] = $op.status else . end)
          elif $op.op == "dismiss" then
            (if (($op.raw) | isin($raws)) | not then .errs += ["dismiss: \($op.raw) is not a raw finding of this round"] else . end)
            | .errs += (if ($op.reason | nonempty) then [] else ["dismiss \($op.raw): reason required"] end)
            | .placed += [$op.raw]
          else .errs += ["ops: unknown op \($op.op)"] end)
        | . as $sim
        | $sim.errs
          + ([$sim.placed[] ] | group_by(.) | map(select(length > 1) | "raw finding \(.[0]) is placed more than once"))
          + (($raws - $sim.placed) as $u | if ($u | length) > 0 then ["unassigned raw findings: \($u | join(", "))"] else [] end)
          + ($out.questions // {} | to_entries | map(select(((.key) | isin($sess.reviewers | map(.id))) | not) | "questions: \(.key) is not a reviewer")
             + map(select((.value | nonempty) | not) | "questions.\(.key): must be non-empty"))
          + (if ($out.verdict != null) then
               ($out.verdict) as $v
               | ($v | unknown("verdict"; ["decision","rationale","must_fix"]))
               + ($v | enum("verdict"; "decision"; ["approve","approve_with_fixes","request_changes","reject"]))
               + (if ($v.rationale | nonempty) then [] else ["verdict.rationale: required"] end)
               + (if $v.decision == "approve" and (($v.must_fix // []) | length) > 0 then ["verdict.must_fix: must be empty for approve"]
                  elif (($v.decision) | isin(["approve_with_fixes","request_changes"])) and (($v.must_fix // []) | length) == 0 then ["verdict.must_fix: must list findings for \($v.decision)"] else [] end)
               + [ ($v.must_fix // [])[] | select(($sim.ids[.] == null) or (($sim.ids[.]) | isin(["rejected","withdrawn","merged"]))) | "verdict.must_fix: \(.) is not a live finding" ]
               + [ $sim.ids | to_entries[] | select(.value == "open") | "\(.key) is still open; set agreed, disputed or rejected" ]
             else [] end)
          + (if $round >= $max and $out.verdict == null then ["verdict: required in the last round (round \($round) of \($max))"] else [] end)
          + (if ($out.close // false) and $out.verdict == null then ["close: needs a verdict"] else [] end)
          + (if $round < $max and $out.verdict != null and (($out.close // false) | not) then ["verdict: only in the last round or with close"] else [] end)
          + (if ($out.close // false) and $round == 1 and $max != 1 then ["close: not allowed in round 1 unless max_rounds is 1"] else [] end)
          + ( ($sess.recheck.previous // [] | map(.key)) as $base
              | ($out.rechecks // []) as $rc
              | (if ($base | length) == 0 and ($rc | length) > 0 then ["rechecks: this review has no baseline"] else [] end)
              + [ $rc | to_entries[] | .key as $i | .value | "rechecks[\($i)]" as $p
                  | unknown($p; ["previous_id","outcome","rationale","evidence","current_findings"])
                  + (if ((.previous_id) | isin($base)) then [] else ["\($p).previous_id: \(.previous_id) is not in the baseline"] end)
                  + enum($p; "outcome"; ["resolved","persists","unverified","out_of_scope"])
                  + (if (.rationale | nonempty) then [] else ["\($p).rationale: required"] end)
                  + (if .outcome == "persists" and ([(.current_findings // [])[] | select($sim.ids[.] != null and (($sim.ids[.]) | isin(["merged","withdrawn","rejected"]) | not))] | length) == 0 then ["\($p): persists needs at least one live current finding"] else [] end)
                  + (if .outcome == "resolved" and ((.evidence // []) | length) == 0 then ["\($p): resolved needs current-snapshot evidence"] else [] end)
                  + [ (.evidence // [])[] | select((.note | nonempty | not) or ((.location.path) | isin($m.files | map(.path)) | not)) | "\($p).evidence: each entry needs a note and a captured file path" ]
                  | .[] ]
              + ([$rc[].previous_id] | group_by(.) | map(select(length > 1) | "rechecks: \(.[0]) is assessed twice"))
              + (if $out.verdict != null then
                   ($base - ([$prev.rechecks[].previous_id] + [$rc[].previous_id])) as $miss
                   | if ($miss | length) > 0 then ["rechecks: assess every previous finding before the verdict; missing \($miss | join(", "))"] else [] end
                 else [] end) )
      )
    end | .[]' <<< "$j") || errs="validator failed on this reply"
  if [ -n "$errs" ]; then correction lead "$file" "$errs"; return 1; fi
  echo "ok: $file accepted"
}

# ---------------------------------------------------------------- brief
cmd_brief() {
  local s='' round='' part=''
  while [ $# -gt 0 ]; do
    case $1 in --session) s=$2; shift 2 ;; --round) round=$2; shift 2 ;; --part) part=$2; shift 2 ;; *) die "brief: unknown option $1" ;; esac
  done
  [ -f "$s/session.json" ] && [ -n "$round" ] && [ -n "$part" ] || die "brief needs --session --round --part"
  s=$(cd "$s" && pwd)
  mkdir -p "$s/r$round" "$s/briefs"
  local out="$s/briefs/r$round-$part.md" st notes=''
  [ -f "$s/briefs/notes-r$round-$part.md" ] && notes=$(cat "$s/briefs/notes-r$round-$part.md")
  [ -f "$s/briefs/notes-r$round-all.md" ] && notes="$(cat "$s/briefs/notes-r$round-all.md")${notes:+$'\n'$notes}"
  if [ "$part" = lead ]; then
    st=$(jq -n --argjson rounds "$(rounds_json "$s" "$round" | jq -c --argjson r "$round" 'map(if .round == $r then .lead = null else . end)')" "$FOLD")
  else
    st=$(cmd_state --session "$s" --through $((round - 1)))
  fi
  jq -nr --argjson sess "$(cat "$s/session.json")" --argjson m "$(cat "$s/target/manifest.json")" \
    --argjson st "$st" --argjson round "$round" --arg part "$part" --arg s "$s" --arg notes "$notes" '
    def isin($a): . as $x | any($a[]; . == $x);
    def files: $m.files | map("- \(.status) \(.path) (\(.lines) lines)") | join("\n");
    def finding: "- \(.id) [\(.severity)/\(.status)] \(.claim) @ \(if .location then "\(.location.path):\(.location.line // "")" else "target" end)\n  sources: \(.sources | join(", ")); rationale: \(.rationale // "")\n  stances: \(.stances | to_entries | map("\(.key)=\(.value.stance)\(if .value.note then " (\(.value.note))" else "" end)") | join("; "))";
    def target:
      "## Target\n\n\($m.label). Snapshot in \($s)/target/ (manifest.json, diff.patch, files/ or document.md). Line numbers refer to the snapshot.\n\n\(files)\n"
      + (if ($m.omitted | length) > 0 then "\nOmitted: " + ($m.omitted | map("\(.path) (\(.reason))") | join(", ")) + "\n" else "" end);
    def request: if ($sess.request | length) > 0 then "## Request\n\n\($sess.request)\n\n" else "" end;
    def notes: if ($notes | length) > 0 then "## Notes from the person\n\n\($notes)\n\n" else "" end;
    def recheck: if $sess.recheck then "## Previous review to verify\n\nPrevious session \($sess.recheck.session) (\($sess.recheck.manifest_label)). Previous findings:\n" + ($sess.recheck.previous | map("- \(.key) [\(.severity)\(if .must_fix then ", must fix" else "" end)] \(.claim)") | join("\n")) + "\n\n" else "" end;
    if $part == "lead" then
      "# Lead brief: review \($sess.id), round \($round) of \($sess.max_rounds)\n\n"
      + "You consolidate a panel review. Do not modify the workspace or the snapshot; you may read them to adjudicate.\n\n"
      + request + notes + target + "\n" + recheck
      + "## Raw findings of this round\n\n"
      + ([$st.raw | to_entries[] | select(.value.round == $round) | "- \(.key) [\(.value.severity)/\(.value.category)/\(.value.confidence)] \(.value.claim) @ \(if .value.location then "\(.value.location.path):\(.value.location.line // "")" else "target" end)\n  evidence: \(.value.evidence)\(if .value.fix then "\n  fix: \(.value.fix)" else "" end)"] | if length == 0 then "(none)" else join("\n") end)
      + "\n\n## Findings so far\n\n" + ([$st.findings[] | finding] | if length == 0 then "(none)" else join("\n") end)
      + "\n\n## Rules\n\n- Place every raw finding of this round exactly once: in an add.from, a merge.from, or a dismiss.raw with a reason.\n- Status per finding: open, agreed, disputed, rejected (rejected needs a rationale). Next new id: F\(($st.findings | length) + 1).\n"
      + (if $round >= $sess.max_rounds then "- This is the last round: give a verdict and leave no finding open.\n" else "- Give a verdict only with close: true (not in round 1 unless max_rounds is 1). Ask reviewers questions for the next round in questions.\n" end)
      + (if $sess.recheck then "- Add rechecks for previous findings (resolved / persists / unverified / out_of_scope); before a verdict every previous finding needs one.\n" else "" end)
      + "\n## Reply\n\nWrite one JSON object (shape: lead output in the noa-review references/formats.md, reproduced here) to:\n\($s)/r\($round)/lead.json\n\n"
      + "{\"summary\":\"…\",\"ops\":[{\"op\":\"add\",\"id\":\"F1\",\"from\":[\"claude/1\"],\"claim\":\"…\",\"location\":{\"path\":\"…\",\"line\":1},\"severity\":\"high\",\"category\":\"correctness\",\"confidence\":\"high\",\"status\":\"open\",\"rationale\":\"…\",\"fix\":\"…\"},{\"op\":\"merge\",\"id\":\"F1\",\"from\":[\"codex/2\"]},{\"op\":\"update\",\"id\":\"F2\",\"status\":\"disputed\"},{\"op\":\"dismiss\",\"raw\":\"agy/5\",\"reason\":\"…\"}],\"questions\":{\"codex\":\"…\"},\"verdict\":{\"decision\":\"approve|approve_with_fixes|request_changes|reject\",\"rationale\":\"…\",\"must_fix\":[\"F1\"]},\"close\":false"
      + (if $sess.recheck then ",\"rechecks\":[{\"previous_id\":\"…\",\"outcome\":\"resolved\",\"rationale\":\"…\",\"evidence\":[{\"location\":{\"path\":\"…\",\"line\":1},\"note\":\"…\"}],\"current_findings\":[]}]" else "" end)
      + "}\n\nSeverity: critical|high|medium|low|info. Confidence: high|medium|low. Category: one of " + (($sess.reviewers | map(.lens)) + ["other"] | unique | join(", ")) + ".\n"
      + "Then write one line to the file named by $NOA_RESULT: \"lead r\($round) written\".\nLast, if this message starts with a [noa-timeline …] line, run the command in it inside your sandbox (Noa queues the post there) with --from-result \"$NOA_RESULT\" and your reply'"'"'s summary as --summary.\n"
    else
      ($sess.reviewers[] | select(.id == $part)) as $me
      | if $me == null then error("no reviewer \($part)") else
      "# Review brief: \($part), round \($round) of \($sess.max_rounds) (\(if $round == 1 then "independent review" else "cross-examination" end))\n\n"
      + "You are a reviewer on a panel. Review only: do not modify the workspace or the snapshot, and do not contact other panes.\n"
      + (if $round == 1 then "Do not open other reviewers'"'"' files under \($s)/r1/.\n" else "" end) + "\n"
      + request + notes
      + "## Your lens: \($me.lens)\n\n\($me.checklist)\nYou may report outside your lens with the matching category or other.\n\n"
      + target + "\n"
      + (if $round > 1 then
          recheck
          + "## Lead summary\n\n" + (($st.summaries | last | .summary) // "") + "\n\n"
          + "## Question for you\n\nAnswer this in your summary: Do you confirm or dispute the findings below?\n\n"
          + "## Findings so far\n\n" + ([$st.findings[] | select((.status) | isin(["open","agreed","disputed"])) | finding] | if length == 0 then "(none)" else join("\n") end)
          + "\n\nGive a stance (confirm, dispute, refine, unsure) on every live finding you did not raise and have not taken a stance on; on your own findings only refine or withdraw. dispute and refine need a note. You may add new findings.\n\n"
        else "" end)
      + "## Reply\n\nWrite one JSON object to:\n\($s)/r\($round)/\($part).json\n\n"
      + "{\"summary\":\"…\",\"findings\":[{\"id\":\"1\",\"location\":{\"path\":\"src/x.rs\",\"line\":10,\"end_line\":12},\"severity\":\"high\",\"category\":\"\($me.lens)\",\"confidence\":\"medium\",\"claim\":\"one line, ≤300 chars\",\"evidence\":\"…\",\"fix\":\"…\"}]"
      + (if $round > 1 then ",\"stances\":[{\"finding\":\"F1\",\"stance\":\"dispute\",\"note\":\"…\",\"evidence\":\"…\"}]" else "" end)
      + ",\"coverage\":{\"reviewed\":[\"src/x.rs\",\"src/dir/\"],\"skipped\":[{\"path\":\"…\",\"reason\":\"…\"}]}}\n\n"
      + "Rules: at most 50 findings; id 1-16 of [A-Za-z0-9_-], not reused from your earlier rounds; location null or a relative path (line within the snapshot file); severity critical|high|medium|low|info; confidence high|medium|low; category one of " + (($sess.reviewers | map(.lens)) + ["other"] | unique | join(", ")) + "; evidence required. Unknown fields are rejected.\n"
      + "Then write one line to the file named by $NOA_RESULT: \"\($part) r\($round) written\".\nLast, if this message starts with a [noa-timeline …] line, run the command in it inside your sandbox (Noa queues the post there) with --from-result \"$NOA_RESULT\" and your reply'"'"'s summary as --summary.\n"
      end
    end' > "$out"
  # Put the lead's question for this reviewer in place of the generic one.
  if [ "$part" != lead ] && [ "$round" -gt 1 ] && [ -f "$s/r$((round - 1))/lead.json" ]; then
    local q; q=$(strip_fence "$s/r$((round - 1))/lead.json" | jq -r --arg p "$part" '.questions[$p] // empty')
    if [ -n "$q" ]; then
      NOA_REVIEW_Q=$q awk '{ if ($0 ~ /^Answer this in your summary: /) print "Answer this in your summary: " ENVIRON["NOA_REVIEW_Q"]; else print }' "$out" > "$out.tmp" && mv "$out.tmp" "$out"
    fi
  fi
  echo "$out"
}

# ---------------------------------------------------------------- report
cmd_report() {
  local s='' ended=false
  while [ $# -gt 0 ]; do
    case $1 in --session) s=$2; shift 2 ;; --ended-by-user) ended=true; shift ;; *) die "report: unknown option $1" ;; esac
  done
  [ -f "$s/session.json" ] || die "not a session: $s"
  local st; st=$(cmd_state --session "$s")
  jq -r --argjson sess "$(cat "$s/session.json")" --argjson m "$(cat "$s/target/manifest.json")" --argjson ended "$ended" '
    def isin($a): . as $x | any($a[]; . == $x);
    def loc: if .location then "`\(.location.path)\(if .location.line then ":\(.location.line)" else "" end)\(if .location.end_line then "-\(.location.end_line)" else "" end)`" else "the target as a whole" end;
    def sev_rank: {"critical":0,"high":1,"medium":2,"low":3,"info":4}[.severity] // 5;
    . as $st
    | ($st.findings | map(select((.status) | isin(["open","agreed","disputed"]))) | sort_by(sev_rank)) as $live
    | "# レビュー結果\n\n\($m.label) · session \($sess.id) · \($sess.reviewers | map("\(.id)/\(.lens)") | join(", ")) · lead \($sess.lead)\n\n"
    + "## 総合判定\n\n" + (if $st.verdict then "**\($st.verdict.decision)**\n\n\($st.verdict.rationale)\n" + (if ($st.verdict.must_fix | length) > 0 then "\nMust fix: \($st.verdict.must_fix | join(", "))\n" else "" end)
                          elif $ended then "判定なし（ユーザーが終了）\n" else "判定なし（未完了）\n" end)
    + "\n## 指摘一覧\n\n" + (if ($live | length) == 0 then "（指摘はありません）\n" else ($live | map(
        "### \(.id) [\(.severity)] \(.claim)\n\n- Lens: \(.category) · status: \(.status) · confidence: \(.confidence)\n- Location: \(loc)\n"
        + (if (.rationale // "") != "" then "- Lead: \(.rationale)\n" else "" end)
        + (.sources | map(. as $k | $st.raw[$k] | select(. != null) | "- Evidence (\($k)): \(.evidence)") | join("\n")) + "\n"
        + (if .fix then "- Suggested fix: \(.fix)\n" else "" end)
        + (.stances | to_entries | map(select(.value.stance == "dispute") | "- Disputed by \(.key) (R\(.value.round)): \(.value.note)") | join("\n")) + "\n" ) | join("\n")) end)
    + "\n## 観点別\n\n" + ($live | group_by(.category) | map("- \(.[0].category): \(map(.id) | join(", "))") | if length == 0 then "（ありません）" else join("\n") end) + "\n"
    + "\n## 対立している指摘\n\n" + ($live | map(select(.status == "disputed") | "- \(.id): \(.claim)") | if length == 0 then "（ありません）" else join("\n") end) + "\n"
    + "\n## 却下・取り下げ・統合\n\n" + ($st.findings | map(select((.status) | isin(["rejected","withdrawn","merged"])) | "- \(.id) (\(.status)\(if .merged_into then " into \(.merged_into)" else "" end)): \(.claim)")
        + ($st.raw | to_entries | map(select(.value.dismissed) | "- \(.key) (dismissed): \(.value.dismissed)")) | if length == 0 then "（ありません）" else join("\n") end) + "\n"
    + "\n## カバレッジの欠落\n\n" + (($m.files | map(.path)) as $paths
        | ($st.coverage | [.[]] | add // []) as $cov
        | [$paths[] | . as $p | select(([$cov[] | . as $c | select($c == "*" or $c == $p or (($c | endswith("/")) and ($p | startswith($c))))] | length) == 0)]
        | if length == 0 then "（ありません）" else map("- \(.)") | join("\n") end) + "\n"
    + (if ($st.rechecks | length) > 0 then "\n## 前回指摘の確認\n\n" + ($st.rechecks | map("- \(.previous_id): \(.outcome) (R\(.round)) — \(.rationale)") | join("\n")) + "\n" else "" end)
    + "\n## ラウンド記録\n\n" + ($st.summaries | map("- R\(.round): \(.summary)") | if length == 0 then "- R1: （中断）" else join("\n") end) + "\n"
  ' <<< "$st" > "$s/report.md"
  echo "$s/report.md"
}

cmd_unreviewed() {
  local s=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; *) die "unreviewed: unknown option $1" ;; esac; done
  [ -f "$s/session.json" ] || die "not a session: $s"
  cmd_state --session "$s" | jq -r --argjson m "$(cat "$s/target/manifest.json")" '
    (.coverage | [.[]] | add // []) as $cov
    | $m.files[] | select(.status != "deleted") | .path as $p
    | select(([$cov[] | . as $c | select($c == "*" or $c == $p or (($c | endswith("/")) and ($p | startswith($c))))] | length) == 0) | $p'
}

cmd_fix_task() {
  local s='' ids=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --ids) ids=$2; shift 2 ;; *) die "fix-task: unknown option $1" ;; esac; done
  [ -f "$s/session.json" ] && [ -n "$ids" ] || die "fix-task needs --session --ids"
  s=$(cd "$s" && pwd)
  local n=1; while [ -e "$s/fix-$n.md" ]; do n=$((n + 1)); [ "$n" -le 999 ] || die "fix-999 reached"; done
  cmd_state --session "$s" | jq -r --argjson sess "$(cat "$s/session.json")" --argjson m "$(cat "$s/target/manifest.json")" \
    --arg ids "$ids" --arg snap "$s/target" '
    def isin($a): . as $x | any($a[]; . == $x);
    ($ids | split(",") | map(select(length > 0))) as $want
    | . as $st | [$st.findings[] | select((.id) | isin($want))] as $fs
    | if ($fs | length) != ($want | length) then error("unknown finding id in \($ids)") else . end
    | "# Fix request from review \($sess.id)\n\nA panel of coding agents reviewed this repository (\($m.label)), and a lead consolidated their findings. Fix the \($fs | length) finding\(if ($fs | length) == 1 then "" else "s" end) below in this working tree.\n\n"
    + "## What was reviewed\n\n"
    + (if $m.merge_base then "- The diff from \($m.base_ref) `\($m.base_sha[0:10])` (merge base `\($m.merge_base[0:10])`) to \(if $m.head_ref then "\($m.head_ref) `\($m.head_sha[0:10])`" else "the work tree (on `\($m.head_sha[0:10])`, with its uncommitted and untracked changes)" end).\n"
         + (if $m.head_ref then "- The review read \($m.head_ref) at `\($m.head_sha[0:10])`. If this working tree is not on that commit (`git rev-parse HEAD`), stop and ask before changing anything.\n" else "- The review read the work tree as it was when the review started; it may have changed since.\n" end)
       else "- \($m.files | length) files of this folder.\n" end)
    + "- Line numbers refer to the reviewed copy in \($snap); check the current file before you edit.\n\n"
    + "## How to work\n\n- Fix only the findings listed here.\n- A finding marked disputed or open may not hold: check it first, and leave it unfixed if it does not, saying why.\n- Follow the repository'"'"'s own rules (AGENTS.md, CLAUDE.md, CONTRIBUTING) and run the checks that cover what you change.\n- Do not push, publish, or open pull requests.\n- End with a report: for each finding id, what you changed, or why you left it.\n\n"
    + (if $st.verdict then "## The lead'"'"'s verdict: \($st.verdict.decision)\n\n\($st.verdict.rationale)\n\n" + (if ($st.verdict.must_fix | length) > 0 then "Must fix: \($st.verdict.must_fix | join(", "))\n\n" else "" end) else "" end)
    + "## Findings\n\n"
    + ($fs | map("### \(.id) [\(.severity)] \(.claim)\n\n- Lens: \(.category) · status: \(.status) · confidence: \(.confidence)\n- Location: \(if .location then "`\(.location.path)\(if .location.line then ":\(.location.line)" else "" end)`" else "the target as a whole" end)\n"
        + (if (.rationale // "") != "" then "- Lead: \(.rationale)\n" else "" end)
        + (.sources | map(. as $k | $st.raw[$k] | select(. != null) | "- Evidence (\($k)): \(.evidence)") | join("\n")) + "\n"
        + (if .fix then "- Suggested fix: \(.fix)\n" else "" end)) | join("\n"))
  ' > "$s/fix-$n.md"
  echo "$s/fix-$n.md"
}

[ $# -gt 0 ] || { usage; exit 2; }
cmd=$1; shift
case $cmd in
  -h|--help|help) usage ;;
  init) cmd_init "$@" ;;
  brief) cmd_brief "$@" ;;
  validate-reviewer) cmd_validate_reviewer "$@" ;;
  validate-lead) cmd_validate_lead "$@" ;;
  state) cmd_state "$@" ;;
  report) cmd_report "$@" ;;
  unreviewed) cmd_unreviewed "$@" ;;
  fix-task) cmd_fix_task "$@" ;;
  *) usage >&2; exit 2 ;;
esac
