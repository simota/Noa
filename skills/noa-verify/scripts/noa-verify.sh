#!/usr/bin/env bash
# Deterministic parts of a multi-agent verification run from the noa-verify
# skill: capture, criteria, verifier worktrees, evidence ingest with SHA-256,
# re-runs, judge validation against the evidence standard, report, fix task.
set -euo pipefail

prog=noa-verify
MAX_FILES=400
MAX_TOTAL=$((24 * 1024 * 1024))
MAX_DIFF=$((4 * 1024 * 1024))
MAX_WT_PATCH=$((16 * 1024 * 1024))
MAX_FILE=$((1024 * 1024))
MAX_LOG=$((8 * 1024 * 1024))
MAX_EVIDENCE_FILE=$((15 * 1024 * 1024))
MAX_MEDIA=$((200 * 1024 * 1024))
RERUN_TIMEOUT=600

usage() {
  cat <<'EOF'
usage: noa-verify.sh <command> [options]

  init [--repo DIR] [--kind diff|state] [--base REF] [--head REF] [--path P]...
       [--spec FILE] [--criteria-file FILE] [--panel ID=STRATEGY,...]
       [--judge ID] [--max-rounds N] [--isolation worktree|shared]
       [--request TEXT] [--reuse-criteria PREV_SESSION_DIR]
      Capture the target into <repo>/.noa/verify/skill-<ms>/ and print the
      session directory. STRATEGY: conformance falsify regression e2e
      nonfunctional, or custom:<text>.
      Default panel: claude=conformance,codex=falsify,claude-2=regression.
  brief --session DIR --part criteria|judge|ID [--round N]
      Write briefs/<...>.md and print its path.
  validate-criteria --session DIR [FILE]     (default FILE: <session>/c/criteria.json)
  freeze --session DIR                       Freeze the accepted criteria before round 1.
  prepare-worktree --session DIR --verifier ID --worktree WT
      Detach WT at the captured head and apply the work-tree recipe.
  reply-path --session DIR --round N --verifier ID
      Print where the verifier must write reply.json.
  ingest --session DIR --round N --verifier ID
      Validate the verifier's reply (prints the correction note and exits 1 on
      failure), then copy it and its evidence into the session with SHA-256.
  rerun-script --session DIR --round N --verifier ID
      Write r<N>/<ID>/rerun/run.sh for the reply's rerun:true commands and
      print the directory to run it in (exit 3: nothing to re-run).
  rerun-collect --session DIR --round N --verifier ID
      Compare re-run exit statuses and store the logs.
  assignments --session DIR --round N        Cross-check assignments (JSON).
  validate-judge --session DIR --round N [FILE]
  state --session DIR [--through N]
  report --session DIR [--ended-by-user]
  fix-task --session DIR [--criteria AC-1,...] [--defects D1,...]
  cleanup --session DIR    Remove the verifier worktrees recorded by prepare-worktree.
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
fsize() { wc -c < "$1" | tr -d ' '; }

while IFS= read -r v; do unset "$v"; done < <(env | sed -n 's/^\(GIT_[A-Za-z0-9_]*\)=.*/\1/p')
g() {
  git -c core.fsmonitor=false -c core.quotePath=false -c color.ui=false \
      -c diff.external= -c diff.noprefix=false -c diff.mnemonicPrefix=false \
      -c diff.relative=false -c diff.context=3 -c diff.interHunkContext=0 \
      -c diff.ignoreSubmodules=none -c core.bigFileThreshold=512m "$@"
}

is_text() {
  local f=$1 n
  n=$(head -c 8192 "$f" | LC_ALL=C tr -d '\000' | wc -c)
  [ "$n" -eq "$(head -c 8192 "$f" | wc -c)" ] || return 1
  iconv -f UTF-8 -t UTF-8 "$f" >/dev/null 2>&1
}
lines_of() {
  local f=$1 n
  n=$(wc -l < "$f" | tr -d ' ')
  if [ -s "$f" ] && [ "$(tail -c1 "$f" | od -An -c | tr -d ' ')" != '\n' ]; then n=$((n + 1)); fi
  echo "$n"
}
ensure_gitignore() { mkdir -p "$1/.noa"; [ -e "$1/.noa/.gitignore" ] || printf '*\n' > "$1/.noa/.gitignore"; }

strip_fence() {
  local f=$1 first
  [ -f "$f" ] && [ ! -L "$f" ] || { echo "the file is missing or not a regular file"; return 1; }
  first=$(head -n1 "$f")
  if [[ $first == '```'* ]]; then sed '1d;$d' "$f" | jq -c . 2>&1 || return 1
  else jq -c . "$f" 2>&1 || return 1; fi
}
correction() { printf 'Your %s JSON could not be used:\n%s\n\nFix it and write the whole file again at:\n%s\n' "$1" "$3" "$2"; }

strategy_text() {
  case $1 in
    conformance) echo "Exercise each criterion's how as written; record the command and its output; stop checking a criterion at the first deviation from what it states, record that as its result, and go on to the next criterion." ;;
    falsify) echo "Try to make each criterion fail: boundaries, invalid input, empty/huge data, concurrency, interrupted runs; write throwaway tests in your worktree; a criterion you could not break is a pass only with the attempts as evidence." ;;
    regression) echo "Run the repository's own checks (AGENTS.md / CLAUDE.md commands, CI scripts) and the tests of code the diff touches; compare with the base when a failure may be pre-existing (git stash is not allowed; check out the base in a second detached worktree of your own under your worktree's .noa/)." ;;
    e2e) echo "Build and run the product as a user would (GUI, CLI, server); capture screenshots, videos or transcripts as file evidence." ;;
    nonfunctional) echo "Measure what the criteria or the change imply: time, memory, CPU, output size, security-relevant behaviour; give numbers with the command that produced them." ;;
    *) return 1 ;;
  esac
}

web_preview_skill() {
  local dir
  dir=$(cd "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/../../noa-web-preview" 2>/dev/null && pwd) || return 1
  "$dir/scripts/web-preview.sh" find-bin >/dev/null 2>&1 || return 1
  printf '%s/SKILL.md\n' "$dir"
}

sess() { [ -f "$1/session.json" ] || die "not a noa-verify session: $1"; (cd "$1" && pwd); }
sget() { jq -r "$2" "$1/session.json"; }

# ---------------------------------------------------------------- init
cmd_init() {
  local repo=. kind=diff base='' head='' spec='' crit='' panel='claude=conformance,codex=falsify,claude-2=regression'
  local judge=claude max_rounds=2 isolation=worktree request='' reuse=''
  local -a paths=()
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=$2; shift 2 ;; --kind) kind=$2; shift 2 ;; --base) base=$2; shift 2 ;;
      --head) head=$2; shift 2 ;; --path) paths+=("$2"); shift 2 ;; --spec) spec=$2; shift 2 ;;
      --criteria-file) crit=$2; shift 2 ;; --panel) panel=$2; shift 2 ;; --judge) judge=$2; shift 2 ;;
      --max-rounds) max_rounds=$2; shift 2 ;; --isolation) isolation=$2; shift 2 ;;
      --request) request=$2; shift 2 ;; --reuse-criteria) reuse=$2; shift 2 ;;
      *) die "init: unknown option $1" ;;
    esac
  done
  case $kind in diff|state) ;; *) die "--kind must be diff or state" ;; esac
  case $isolation in worktree|shared) ;; *) die "--isolation must be worktree or shared" ;; esac
  case $max_rounds in ''|*[!0-9]*) die "--max-rounds must be 1..6" ;; esac
  [ "$max_rounds" -ge 1 ] && [ "$max_rounds" -le 6 ] || die "--max-rounds must be 1..6"
  [[ $judge =~ ^(claude|codex|agy)$ ]] || die "--judge must be claude, codex or agy"

  local verifiers='[]' entry id st text n_custom=0 sid seen=' '
  local -a entries
  IFS=',' read -r -a entries <<< "$panel"
  for entry in "${entries[@]}"; do
    id=${entry%%=*}; st=${entry#*=}
    [[ $id =~ ^(claude|codex|agy)(-[0-9]+)?$ ]] || die "panel id '$id' must be claude, codex or agy, optionally -<n>"
    case $seen in *" $id "*) die "panel id '$id' appears twice" ;; esac
    seen="$seen$id "
    if [[ $st == custom:* ]]; then
      text=${st#custom:}
      [ "${#text}" -ge 1 ] && [ "${#text}" -le 500 ] || die "a custom strategy is 1-500 characters"
      n_custom=$((n_custom + 1)); if [ "$n_custom" -eq 1 ]; then sid=custom; else sid=custom-$n_custom; fi
    else
      text=$(strategy_text "$st") || die "unknown strategy '$st'"; sid=$st
    fi
    verifiers=$(jq -c --arg id "$id" --arg s "$sid" --arg t "$text" '. + [{id:$id, strategy:$s, checklist:$t}]' <<< "$verifiers")
  done
  local nv; nv=$(jq length <<< "$verifiers")
  [ "$nv" -ge 1 ] && [ "$nv" -le 6 ] || die "the panel needs 1-6 verifiers"

  local top; top=$(g -C "$repo" rev-parse --show-toplevel 2>/dev/null) || die "検証は git の作業ツリーでのみ行えます (not a git work tree: $repo)"
  local root="$top/.noa/verify" ms sid_ sdir k=1
  ensure_gitignore "$top"; mkdir -p "$root"
  ms=$(now_ms); sid_="skill-$ms"
  while ! mkdir "$root/$sid_" 2>/dev/null; do k=$((k + 1)); sid_="skill-$ms-$k"; done
  sdir="$root/$sid_"
  trap "rm -r $(printf %q "$sdir")" EXIT
  mkdir -p "$sdir/target/files" "$sdir/target/untracked" "$sdir/briefs" "$sdir/c" "$sdir/evidence"

  local files='[]' omitted='[]' total=0 base_sha='' head_sha='' mb='' uncommitted=false label
  add_file() {
    files=$(jq -c --arg p "$1" --arg s "$2" --argjson l "$3" --argjson b "$4" --argjson a "$5" --argjson d "$6" --arg h "$7" \
      '. + [{path:$p, status:$s, lines:$l, bytes:$b, additions:$a, deletions:$d, digest:$h}]' <<< "$files")
  }
  omit() { omitted=$(jq -c --arg p "$1" --arg r "$2" '. + [{path:$p, reason:$r}]' <<< "$omitted"); }
  capture_copy() {
    local src=$1 rel=$2 bytes
    bytes=$(fsize "$src")
    if [ "$bytes" -gt "$MAX_FILE" ]; then omit "$rel" "over 1 MiB"; return; fi
    if ! is_text "$src"; then omit "$rel" "binary or not UTF-8"; return; fi
    mkdir -p "$sdir/target/files/$(dirname "$rel")"; cp "$src" "$sdir/target/files/$rel"
    total=$((total + bytes))
    add_file "$rel" "$3" "$(lines_of "$src")" "$bytes" "$4" "$5" "sha256:$(sha256 "$src")"
  }

  local headc=${head:-HEAD}
  head_sha=$(g -C "$top" rev-parse --verify "$headc^{commit}") || die "unknown head $headc"
  local -a spec_args=(--) p; for p in ${paths[@]+"${paths[@]}"}; do spec_args+=(":(top,literal)$p"); done

  if [ "$kind" = diff ]; then
    if [ -z "$base" ]; then
      base=$(g -C "$top" symbolic-ref --short refs/remotes/origin/HEAD 2>/dev/null || true)
      [ -n "$base" ] || { g -C "$top" rev-parse -q --verify main >/dev/null && base=main; } || true
      [ -n "$base" ] || { g -C "$top" rev-parse -q --verify master >/dev/null && base=master; } || true
      [ -n "$base" ] || die "no base: pass --base (no origin/HEAD, main or master)"
    fi
    base_sha=$(g -C "$top" rev-parse --verify "$base^{commit}") || die "unknown base $base"
    mb=$(g -C "$top" merge-base "$base_sha" "$head_sha") || die "no merge base between $base and $headc"
    local -a range=("$mb"); [ -n "$head" ] && range+=("$head")
    g -C "$top" diff --no-color --no-ext-diff --no-textconv --find-renames "${range[@]}" "${spec_args[@]}" > "$sdir/target/diff.patch"
    local st1 p1 a d
    while IFS=$'\t' read -r a d p1; do
      [ "$a" = - ] && a=0; [ "$d" = - ] && d=0
      st1=modified
      if [ -n "$head" ]; then
        if g -C "$top" cat-file -e "$head:$p1" 2>/dev/null; then g -C "$top" show "$head:$p1" > "$sdir/.blob"; capture_copy "$sdir/.blob" "$p1" "$st1" "$a" "$d"
        else add_file "$p1" deleted 0 0 "$a" "$d" ""; fi
      elif [ -f "$top/$p1" ] && [ ! -L "$top/$p1" ]; then capture_copy "$top/$p1" "$p1" "$st1" "$a" "$d"
      elif [ ! -e "$top/$p1" ]; then add_file "$p1" deleted 0 0 "$a" "$d" ""
      else omit "$p1" "not a regular file"; fi
    done < <(g -C "$top" diff --no-ext-diff --no-renames --numstat "${range[@]}" "${spec_args[@]}")
    rm -f "$sdir/.blob"
    label="${head:-作業ツリー} … $base"
  else
    if [ -z "$head" ]; then g -C "$top" diff --no-color --no-ext-diff --no-textconv HEAD > "$sdir/target/diff.patch"
    else : > "$sdir/target/diff.patch"; fi
    label="${head:-作業ツリー} (現在の状態)"
  fi

  # Work-tree recipe: the uncommitted tracked changes and every untracked file.
  : > "$sdir/target/worktree.patch"
  if [ -z "$head" ]; then
    g -C "$top" diff --binary --no-color --no-ext-diff --no-textconv HEAD > "$sdir/target/worktree.patch"
    [ "$(fsize "$sdir/target/worktree.patch")" -le "$MAX_WT_PATCH" ] || die "the work-tree patch exceeds 16 MiB"
    [ -s "$sdir/target/worktree.patch" ] && uncommitted=true
    local u
    while IFS= read -r -d '' u; do
      [[ $u == .noa/* ]] && continue
      [ -f "$top/$u" ] && [ ! -L "$top/$u" ] || continue
      uncommitted=true
      [ "$(fsize "$top/$u")" -le "$MAX_FILE" ] || die "untracked file $u is over 1 MiB; it cannot be carried into the verifiers' worktrees"
      mkdir -p "$sdir/target/untracked/$(dirname "$u")"; cp "$top/$u" "$sdir/target/untracked/$u"
      if [ "$kind" = diff ]; then
        (cd "$top" && g diff --no-color --no-ext-diff --no-index -- /dev/null "$u" >> "$sdir/target/diff.patch") || true
        capture_copy "$top/$u" "$u" untracked "$(lines_of "$top/$u")" 0
      fi
    done < <(g -C "$top" ls-files --others --exclude-standard -z "${spec_args[@]}")
  fi
  if [ "$kind" = diff ]; then
    [ -s "$sdir/target/diff.patch" ] || die "差分がありません (empty diff from $base to ${head:-the work tree})"
    local nfiles; nfiles=$(jq length <<< "$files")
    [ "$nfiles" -le "$MAX_FILES" ] || die "$nfiles files exceed $MAX_FILES: narrow with --path"
    [ "$total" -le "$MAX_TOTAL" ] || die "$total bytes exceed 24 MiB: narrow with --path"
  fi
  [ "$(fsize "$sdir/target/diff.patch")" -le "$MAX_DIFF" ] || die "the diff exceeds 4 MiB: narrow with --path"

  if [ -n "$spec" ]; then
    [ -f "$spec" ] && is_text "$spec" && [ "$(fsize "$spec")" -le "$MAX_FILE" ] || die "--spec must be a text file of at most 1 MiB"
    cp "$spec" "$sdir/target/spec.md"
  fi
  local user='[]'
  if [ -n "$crit" ]; then
    user=$(jq -Rsc 'split("\n") | map(gsub("^\\s+|\\s+$"; "")) | map(select(length > 0))' < "$crit")
  fi
  local reused=null
  if [ -n "$reuse" ]; then
    [ -f "$reuse/session.json" ] || die "--reuse-criteria: $reuse is not a noa-verify session"
    reused=$(jq -c '{session:.id, criteria:(.criteria // error("that session has no frozen criteria"))}' "$reuse/session.json") || die "--reuse-criteria: that session has no frozen criteria"
  fi

  jq -n --arg name "$label" --arg repo "$top" --arg base "$base" --arg base_sha "$base_sha" \
    --arg head "$head" --arg head_sha "$head_sha" --arg mb "$mb" --argjson files "$files" \
    --argjson omitted "$omitted" --argjson diffb "$(fsize "$sdir/target/diff.patch")" \
    --argjson unc "$uncommitted" --argjson at "$(now_ms)" --arg kind "$kind" \
    '{label:$name, repo:$repo, kind:$kind, head_sha:$head_sha, files:$files, omitted:$omitted, diff_bytes:$diffb, captured_at:$at}
     + (if $base != "" then {base_ref:$base, base_sha:$base_sha, merge_base:$mb} else {} end)
     + (if $head != "" then {head_ref:$head} else {} end)
     + (if $unc then {uncommitted:true} else {} end)' > "$sdir/target/manifest.json"

  jq -n --arg id "$sid_" --arg repo "$top" --arg kind "$kind" --arg request "$request" \
    --argjson max "$max_rounds" --arg judge "$judge" --argjson verifiers "$verifiers" \
    --arg isolation "$isolation" --argjson user "$user" --argjson at "$(now_ms)" \
    --argjson reused "$reused" --argjson spec "$([ -n "$spec" ] && echo true || echo false)" \
    '{id:$id, repo:$repo, kind:$kind, request:$request, max_rounds:$max, judge:$judge,
      verifiers:$verifiers, isolation:$isolation, user_criteria:$user, spec:$spec,
      created_at:$at, worktrees:{}}
     + (if $reused != null then {reused_from:$reused.session, criteria:$reused.criteria, frozen:true} else {} end)' \
    > "$sdir/session.json"
  trap - EXIT
  echo "$sdir"
}

# ---------------------------------------------------------------- shared jq
COMMON_JQ=$(cat <<'JQ'
def isin($a): . as $x | any($a[]; . == $x);
def idok: type == "string" and test("^[A-Za-z0-9_-]{1,16}$");
def nonempty: type == "string" and (gsub("\\s"; "") | length) > 0;
def unknown($p; $allowed): if type == "object" then (keys - $allowed) | map("\($p): unknown field \(.)") else ["\($p): must be an object"] end;
def enum($p; $field; $vals):
  if (.[$field] | type) == "string" and (.[$field] | isin($vals)) then []
  else ["\($p).\($field): must be one of \($vals | join(", "))"] end;
def relpath: type == "string" and length > 0 and (startswith("/") | not) and ((split("/") | index("..")) == null);
JQ
)

# ---------------------------------------------------------------- criteria
cmd_validate_criteria() {
  local s='' file=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; -*) die "unknown option $1" ;; *) file=$1; shift ;; esac; done
  s=$(sess "$s"); file=${file:-$s/c/criteria.json}
  [ "$(sget "$s" '.frozen // false')" = false ] || die "the criteria are frozen (round 1 started)"
  local j errs speclines=0
  [ -f "$s/target/spec.md" ] && speclines=$(lines_of "$s/target/spec.md")
  if ! j=$(strip_fence "$file"); then correction criteria "$file" "not valid JSON: $j"; return 1; fi
  errs=$(jq -r --argjson sess "$(cat "$s/session.json")" --argjson sl "$speclines" "$COMMON_JQ"'
    if type != "object" then ["the file must hold one JSON object"] else
    unknown("criteria file"; ["summary","criteria"])
    + (if (.summary | nonempty) then [] else ["summary: required"] end)
    + ((.criteria // []) as $c
       | (if ($c | type) != "array" or ($c | length) < 1 or ($c | length) > 30 then ["criteria: 1-30 criteria"] else [] end)
       + [ $c | to_entries[]? | .key as $i | .value | "criteria[\($i)]" as $p
           | unknown($p; ["id","statement","how","priority","source"])
           + (if .id == "AC-\($i + 1)" then [] else ["\($p).id: must be AC-\($i + 1) (from 1, no gaps)"] end)
           + (if (.statement | nonempty) and (.statement | length) <= 300 then [] else ["\($p).statement: 1-300 characters"] end)
           + (if (.how | nonempty) then [] else ["\($p).how: required"] end)
           + enum($p; "priority"; ["must","should"])
           + (if (.source | isin(["user","request","inferred"])) then []
              elif (.source | type) == "string" and (.source | test("^spec:[0-9]+$")) then
                (if $sl == 0 then ["\($p).source: there is no spec file"]
                 elif ((.source | ltrimstr("spec:") | tonumber) as $n | $n < 1 or $n > $sl) then ["\($p).source: spec line out of 1..\($sl)"] else [] end)
              else ["\($p).source: user, request, inferred or spec:<line>"] end)
           | .[] ]
       + ( $sess.user_criteria as $u
           | ($u - [$c[]? | select(.source == "user") | .statement | gsub("^\\s+|\\s+$"; "")]) as $miss
           | (if ($miss | length) > 0 then ["criteria: missing the person'"'"'s criteria (source user, exact wording): \($miss | join(" | "))"] else [] end)
           + ([$c[]? | select(.source == "user") | .statement | gsub("^\\s+|\\s+$"; "")] | group_by(.) | map(select(length > 1) | "criteria: user criterion \"\(.[0])\" appears twice")) ))
    end | .[]' <<< "$j") || errs="validator failed on this file"
  if [ -n "$errs" ]; then correction criteria "$file" "$errs"; return 1; fi
  echo "ok: $file accepted"
}

cmd_freeze() {
  local s=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; *) die "freeze: unknown option $1" ;; esac; done
  s=$(sess "$s")
  cmd_validate_criteria --session "$s" >/dev/null || { cmd_validate_criteria --session "$s"; return 1; }
  local c; c=$(strip_fence "$s/c/criteria.json" | jq -c .criteria)
  jq --argjson c "$c" '.criteria = $c | .frozen = true' "$s/session.json" > "$s/session.json.tmp" && mv "$s/session.json.tmp" "$s/session.json"
  echo "frozen: $(jq length <<< "$c") criteria"
}

# ---------------------------------------------------------------- worktrees
cmd_prepare_worktree() {
  local s='' v='' wt=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --verifier) v=$2; shift 2 ;; --worktree) wt=$2; shift 2 ;; *) die "prepare-worktree: unknown option $1" ;; esac; done
  s=$(sess "$s"); [ -n "$v" ] && [ -d "$wt" ] || die "prepare-worktree needs --verifier and an existing --worktree"
  wt=$(cd "$wt" && pwd -P)
  local repo head; repo=$(sget "$s" .repo); head=$(jq -r .head_sha "$s/target/manifest.json")
  [ "$(g -C "$wt" rev-parse --path-format=absolute --git-common-dir)" = "$(g -C "$repo" rev-parse --path-format=absolute --git-common-dir)" ] \
    || die "$wt is not a worktree of $repo"
  [ "$wt" != "$repo" ] || die "refusing to prepare the main checkout; pass the verifier's own worktree"
  [ -z "$(g -C "$wt" status --porcelain --untracked-files=no)" ] || die "$wt has uncommitted changes; prepare a fresh worktree"
  local branch; branch=$(g -C "$wt" symbolic-ref --short -q HEAD || true)
  g -C "$wt" -c advice.detachedHead=false checkout -q --detach "$head"
  if [ -s "$s/target/worktree.patch" ]; then
    g -C "$wt" apply --binary --whitespace=nowarn "$s/target/worktree.patch" || die "git apply of the work-tree patch failed in $wt"
  fi
  if [ -d "$s/target/untracked" ]; then
    (cd "$s/target/untracked" && find . -type f -print0) | while IFS= read -r -d '' f; do
      f=${f#./}; mkdir -p "$wt/$(dirname "$f")"; cp "$s/target/untracked/$f" "$wt/$f"
    done
  fi
  ensure_gitignore "$wt"
  jq --arg v "$v" --arg wt "$wt" --arg b "$branch" '.worktrees[$v] = {path:$wt, branch:$b}' "$s/session.json" > "$s/session.json.tmp" && mv "$s/session.json.tmp" "$s/session.json"
  echo "prepared $wt at ${head:0:10}"
}

reply_dir() { # session round verifier → reply dir of the verifier
  local s=$1 r=$2 v=$3 base
  if [ "$(sget "$s" .isolation)" = shared ]; then base=$(sget "$s" .repo)
  else base=$(jq -r --arg v "$v" '.worktrees[$v].path // empty' "$s/session.json"); [ -n "$base" ] || die "no worktree recorded for $v: run prepare-worktree"; fi
  echo "$base/.noa/verify/$(sget "$s" .id)/inbox/r$r/$v"
}

cmd_reply_path() {
  local s='' r='' v=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --round) r=$2; shift 2 ;; --verifier) v=$2; shift 2 ;; *) die "unknown option $1" ;; esac; done
  s=$(sess "$s"); local d; d=$(reply_dir "$s" "$r" "$v"); mkdir -p "$d/logs"; echo "$d/reply.json"
}

# ---------------------------------------------------------------- state
# Rounds: [{round, replies:{v:reply}, index:{key:fact}, reruns:{key:outcome}, judge}]
rounds_json() {
  local s=$1 through=$2 out='[]' r v j judge idx rr
  for ((r = 1; r <= through; r++)); do
    [ -d "$s/r$r" ] || break
    local reps='{}' index='{}' reruns='{}'
    for v in $(jq -r '.verifiers[].id' "$s/session.json"); do
      [ -f "$s/r$r/$v/reply.json" ] || continue
      j=$(strip_fence "$s/r$r/$v/reply.json") || continue
      reps=$(jq -c --arg k "$v" --argjson x "$j" '.[$k] = $x' <<< "$reps")
      [ -f "$s/evidence/r$r/$v.index.json" ] && { idx=$(cat "$s/evidence/r$r/$v.index.json"); index=$(jq -c --argjson x "$idx" '. + $x' <<< "$index"); }
      [ -f "$s/r$r/$v/rerun.json" ] && { rr=$(cat "$s/r$r/$v/rerun.json"); reruns=$(jq -c --argjson x "$rr" '. + ($x | map({key, value:.}) | from_entries)' <<< "$reruns"); }
    done
    judge=null; [ -f "$s/r$r/judge.json" ] && { judge=$(strip_fence "$s/r$r/judge.json") || judge=null; }
    out=$(jq -c --argjson r "$r" --argjson reps "$reps" --argjson idx "$index" --argjson rr "$reruns" --argjson jd "$judge" \
      '. + [{round:$r, replies:$reps, index:$idx, reruns:$rr, judge:$jd}]' <<< "$out")
  done
  echo "$out"
}

FOLD=$(cat <<'JQ'
reduce $rounds[] as $r ({results:[], checks:[], index:{}, reruns:{}, rulings:{}, ruling_log:[], defects:{}, raw:{}, placed:{}, verdict:null, assign:{}, summaries:[], closed:false};
  .index += $r.index | .reruns += $r.reruns
  | reduce ($r.replies | to_entries[]) as $e (.;
      .results += [($e.value.results // [])[] | . + {verifier:$e.key, round:$r.round, keys:[(.evidence // [])[] | "\($e.key)/r\($r.round)/\(.)"]}]
      | .checks += [($e.value.cross_checks // [])[] | . + {verifier:$e.key, round:$r.round, keys:[(.evidence // [])[] | "\($e.key)/r\($r.round)/\(.)"]}]
      | reduce ($e.value.defects // [])[] as $d (.; .raw["\($e.key)/\($d.id)"] = ($d + {verifier:$e.key, round:$r.round})))
  | if $r.judge then
      reduce ($r.judge.rulings // [])[] as $ru (.;
        (if $ru.ruling == "same" then (.rulings[$ru.criterion] // {}) else ($ru + {round:$r.round}) end) as $x
        | .rulings[$ru.criterion] = $x | .ruling_log += [$ru + {round:$r.round}])
      | reduce ($r.judge.defect_ops // [])[] as $op (.;
          if $op.op == "add" then .defects[$op.id] = ($op | del(.op, .from) + {sources:$op.from, round:$r.round}) | reduce $op.from[] as $k (.; .placed[$k] = $op.id)
          elif $op.op == "merge" then reduce $op.from[] as $k (.;
              if .defects[$k] then .defects[$op.id].sources += .defects[$k].sources | .defects[$k].status = "merged" | .defects[$k].merged_into = $op.id
              else .defects[$op.id].sources += [$k] | .placed[$k] = $op.id end)
          elif $op.op == "update" then .defects[$op.id] += ($op | del(.op, .id))
          elif $op.op == "dismiss" then .placed[$op.raw] = "dismissed" | .raw[$op.raw].dismissed = $op.reason
          else . end)
      | .verdict = ($r.judge.verdict // .verdict) | .assign = ($r.judge.assign // {})
      | .summaries += [{round:$r.round, summary:$r.judge.summary}] | .closed = ($r.judge.close // false)
    else . end)
| .defects |= with_entries(.value.id = .key)
JQ
)

cmd_state() {
  local s='' through=999
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --through) through=$2; shift 2 ;; *) die "state: unknown option $1" ;; esac; done
  s=$(sess "$s")
  jq -n --argjson rounds "$(rounds_json "$s" "$through")" "$FOLD"
}

# Assignments for round N (N ≥ 2): the judge's assign of round N-1, else the
# default: every fail and every pass resting on a single verifier, given
# round-robin to a verifier other than the one who reported it.
cmd_assignments() {
  local s='' r=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --round) r=$2; shift 2 ;; *) die "assignments: unknown option $1" ;; esac; done
  s=$(sess "$s"); [ "$r" -ge 2 ] || { echo '{}'; return; }
  cmd_state --session "$s" --through $((r - 1)) | jq -c --argjson vs "$(jq -c '[.verifiers[].id]' "$s/session.json")" '
    if (.assign | length) > 0 then .assign else
      . as $st
      | [ $st.results | group_by(.verifier + "/" + .criterion)[] | max_by(.round) ] as $latest
      | [ $latest[] | . as $x
          | select($x.result == "fail" or ($x.result == "pass" and ([$latest[] | select(.criterion == $x.criterion and .result == "pass")] | length) == 1))
          | "\($x.verifier)/\($x.criterion)" ] as $subjects
      | if ($vs | length) < 2 then {} else
        reduce range(0; $subjects | length) as $i ({};
          ($subjects[$i] | split("/")[0]) as $owner
          | ([$vs[] | select(. != $owner)]) as $others
          | .[$others[$i % ($others | length)]] += [$subjects[$i]])
        end
    end'
}

# ---------------------------------------------------------------- briefs
cmd_brief() {
  local s='' part='' r=1
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --part) part=$2; shift 2 ;; --round) r=$2; shift 2 ;; *) die "brief: unknown option $1" ;; esac; done
  s=$(sess "$s"); mkdir -p "$s/briefs"
  local out notes='' st asg='{}' rp='' wp=''
  if [ "$(sget "$s" .isolation)" = worktree ]; then wp=$(web_preview_skill) || wp=''; fi
  [ -f "$s/briefs/notes-r$r-all.md" ] && notes=$(cat "$s/briefs/notes-r$r-all.md")
  [ -f "$s/briefs/notes-r$r-$part.md" ] && notes="$notes${notes:+$'\n'}$(cat "$s/briefs/notes-r$r-$part.md")"
  case $part in
    criteria) out="$s/briefs/criteria.md"; st='{}' ;;
    judge) out="$s/briefs/r$r-judge.md"; st=$(jq -n --argjson rounds "$(rounds_json "$s" "$r" | jq -c --argjson r "$r" 'map(if .round == $r then .judge = null else . end)')" "$FOLD") ;;
    *) out="$s/briefs/r$r-$part.md"; st=$(cmd_state --session "$s" --through $((r - 1))); asg=$(cmd_assignments --session "$s" --round "$r")
       [ "$(sget "$s" '.frozen // false')" = true ] || die "freeze the criteria before briefing verifiers"
       rp=$(cmd_reply_path --session "$s" --round "$r" --verifier "$part") ;;
  esac
  jq -nr --argjson sess "$(cat "$s/session.json")" --argjson m "$(cat "$s/target/manifest.json")" --argjson st "$st" \
    --argjson asg "$asg" --argjson r "$r" --arg part "$part" --arg s "$s" --arg notes "$notes" --arg rp "$rp" --arg wp "$wp" "$COMMON_JQ"'
    def target: "## Target\n\n\($m.label). Snapshot in \($s)/target/ (manifest.json, diff.patch, files/, worktree.patch, untracked/\(if $sess.spec then ", spec.md" else "" end)).\n" + ($m.files | map("- \(.status) \(.path)") | join("\n")) + "\n\n";
    def request: if ($sess.request | length) > 0 then "## Request\n\n\($sess.request)\n\n" else "" end;
    def notes: if ($notes | length) > 0 then "## Notes from the person\n\n\($notes)\n\n" else "" end;
    def crit: ($sess.criteria // []) | map("- \(.id) [\(.priority)] \(.statement)\n  how: \(.how)") | join("\n");
    def ev($k): ($st.index[$k] // {}) as $f | ($st.reruns[$k].outcome // null) as $ro
      | "\($k) (\($f.kind // "?")\(if $f.kind == "command" then ": `\($f.cmd)` exit \($f.exit)" else "" end)\(if $f.stored == false then ", NOT STORED" else "" end)\(if $ro then ", re-run \($ro)" else "" end))";
    if $part == "criteria" then
      "# Criteria brief: verification \($sess.id)\n\nYou are the judge. Write the acceptance criteria this change must meet. Run nothing and edit nothing.\n\n" + request + notes + target
      + "## The person'"'"'s criteria\n\n" + (if ($sess.user_criteria | length) == 0 then "(none)" else ($sess.user_criteria | map("- \(.)") | join("\n")) end)
      + "\n\nEvery line above must appear as exactly one criterion with source \"user\" and the same wording in statement (you may add how).\n\n"
      + (if $wp == "" then "" else "Verifiers can open web pages in a live browser. For a criterion about a page, let how name the address path, the viewport, what to click or type, and what must then be seen; cover console errors and failed requests too.\n\n" end)
      + "## Reply\n\nWrite one JSON object to:\n\($s)/c/criteria.json\n\n{\"summary\":\"What the change claims and how the criteria cover it.\",\"criteria\":[{\"id\":\"AC-1\",\"statement\":\"one line, ≤300 chars\",\"how\":\"how to verify it\",\"priority\":\"must|should\",\"source\":\"user|request|inferred|spec:<line of target/spec.md>\"}]}\n\n1-30 criteria, ids AC-1, AC-2, … without gaps. Unknown fields are rejected.\nThen write one line to the file named by $NOA_RESULT: \"criteria written\".\nLast, if this message starts with a [noa-timeline …] line, run the command in it inside your sandbox (Noa queues the post there) with --from-result \"$NOA_RESULT\" and your reply'"'"'s summary as --summary.\n"
    elif $part == "judge" then
      "# Judge brief: verification \($sess.id), round \($r) of \($sess.max_rounds)\n\nRule on each criterion from the recorded evidence only. Run nothing and edit nothing.\n\n" + request + notes + target
      + "## Criteria\n\n" + crit + "\n\n## Results so far (every verifier and round)\n\n"
      + ($st.results | map("- \(.verifier)/\(.criterion) R\(.round): \(.result)\(if .note then " — \(.note)" else "" end)\n  evidence: \(.keys | map(ev(.)) | join("; "))") | if length == 0 then "(none)" else join("\n") end)
      + "\n\n## Cross-checks\n\n" + ($st.checks | map("- \(.verifier) R\(.round) on \(.subject): \(.outcome)\(if .note then " — \(.note)" else "" end); evidence: \(.keys | map(ev(.)) | join("; "))") | if length == 0 then "(none)" else join("\n") end)
      + "\n\n## Raw defects of this round\n\n" + ([$st.raw | to_entries[] | select(.value.round == $r) | "- \(.key) [\(.value.severity)] \(.value.claim)\n  repro: \(.value.repro)"] | if length == 0 then "(none)" else join("\n") end)
      + "\n\n## Defects so far\n\n" + ([$st.defects[] | "- \(.id) [\(.severity)/\(.status // "open")] \(.claim)"] | if length == 0 then "(none)" else join("\n") end)
      + "\n\n## Previous rulings\n\n" + ($st.rulings | to_entries | map("- \(.key): \(.value.ruling) (R\(.value.round))") | if length == 0 then "(none)" else join("\n") end)
      + "\n\n## Evidence standard (the validator refuses rulings past it)\n\n- verified: cite a stored command or file that is evidence for the criterion; no open fail (a fail stays open until a not_reproduced cross-check about it cites stored command/file evidence) and no fail that a reproduced cross-check confirmed; and either a cited command of a pass whose re-run matched, or passes from two different verifiers. An observation alone never verifies.\n- failed: cite evidence of a fail result or of a reproduced cross-check.\n- inconclusive and not_applicable need a rationale. \"same\" carries the previous ruling over.\n- Verdict: pass (every must verified, no live critical/high defect), pass_with_issues (every must verified; blocking lists every unverified should and live defect), fail (some must failed; blocking lists every failed must), inconclusive (some must inconclusive, none failed).\n"
      + (if $r >= $sess.max_rounds then "- This is the last round: rule every criterion and give a verdict.\n" else "- A verdict only with close: true. Assign cross-checks for the next round in assign: {verifier: [\"<other verifier>/AC-n\" or defect id]}; never a verifier'"'"'s own result.\n" end)
      + "\n## Reply\n\nWrite one JSON object to:\n\($s)/r\($r)/judge.json\n\n{\"summary\":\"…\",\"rulings\":[{\"criterion\":\"AC-1\",\"ruling\":\"verified|failed|inconclusive|not_applicable|same\",\"rationale\":\"…\",\"evidence\":[\"claude/r1/e1\"]}],\"defect_ops\":[{\"op\":\"add\",\"id\":\"D1\",\"from\":[\"claude/1\"],\"claim\":\"…\",\"severity\":\"high\",\"category\":\"falsify\",\"confidence\":\"high\",\"status\":\"open\",\"rationale\":\"…\"},{\"op\":\"merge\",\"id\":\"D1\",\"from\":[\"codex/2\"]},{\"op\":\"dismiss\",\"raw\":\"codex/3\",\"reason\":\"…\"}],\"assign\":{\"codex\":[\"claude/AC-1\"]},\"verdict\":{\"decision\":\"pass|pass_with_issues|fail|inconclusive\",\"rationale\":\"…\",\"blocking\":[\"AC-1\",\"D1\"]},\"close\":false}\n\nEvidence keys are <verifier>/r<round>/<evidence id>. Place every raw defect of this round once (add, merge or dismiss).\nThen write one line to the file named by $NOA_RESULT: \"judge r\($r) written\".\nLast, if this message starts with a [noa-timeline …] line, run the command in it inside your sandbox (Noa queues the post there) with --from-result \"$NOA_RESULT\" and your reply'"'"'s summary as --summary.\n"
    else
      ($sess.verifiers[] | select(.id == $part)) as $me
      | ($asg[$part] // []) as $mine
      | "# Verification brief: \($part), round \($r) of \($sess.max_rounds) (\(if $r == 1 then "independent verification" else "cross-check" end))\n\n"
      + (if $sess.isolation == "shared" then "You work in the person'"'"'s checkout, read only: do not edit tracked files; run only commands that do not write them.\n" else "You work in your own worktree (\($rp | sub("/\\.noa/verify/.*$"; ""))): it holds the change under test. You may build, run and write throwaway files there. It has its own build cache. Do not read other verifiers'"'"' worktrees or replies, do not push, and do not touch the person'"'"'s checkout.\n" end)
      + "\n" + request + notes + "## Your strategy: \($me.strategy)\n\n\($me.checklist)\n\n" + target
      + "## Criteria\n\n" + crit + "\n\n"
      + (if $r > 1 then "## Your cross-check assignments\n\n" + ($mine | if length == 0 then "(none)" else map("- \(.)") | join("\n") end)
          + "\n\nFor each assignment write one cross_checks entry (reproduced | not_reproduced | disputed) with your own evidence from your worktree. You may also update your own results.\n\n## Results so far\n\n"
          + ($st.results | map("- \(.verifier)/\(.criterion): \(.result) (R\(.round))") | join("\n")) + "\n\n" else "" end)
      + "## Evidence\n\nSave every command'"'"'s combined output yourself, e.g. `cmd > logs/1.log 2>&1; echo $?`, under your reply directory \($rp | sub("/reply.json$"; ""))/ (paths in the reply are relative to it). Files (screenshots, outputs) go there too. Mark a command rerun: true when it is deterministic enough to run again; up to 8 are re-run after your reply.\n\n"
      + (if $wp == "" then "" else "## Web pages\n\nCheck a criterion about a web page on the live page with web-preview-control: read \($wp) first. Your worktree has a page of its own, but other verifiers serve the same change on this machine, so start its server on a free port and open that address. For each such criterion save an annotated screenshot of how it looks (note add, screenshot --annotated), or an annotated recording of steps or motion (record start, record stop --annotated --stills 5), with --out under shots/ of your reply directory as file evidence; copy the stills there too, because the judge cannot watch a video. Save the output of inspect, evaluate, console --level warning and network --failed as the logs of command evidence. console and network exit 0 whatever they list, so judge by the output. Leave rerun off for all of these commands: the page is gone by then. Before you reply, close the session and stop the server.\n\n" end)
      + "## Reply\n\nWrite one JSON object to:\n\($rp)\n\n{\"summary\":\"What I ran and what I found.\",\"environment\":\"OS, toolchain, build\",\"results\":[{\"criterion\":\"AC-1\",\"result\":\"pass|fail|blocked|not_tested\",\"note\":\"…\",\"evidence\":[\"e1\"]}],\"evidence\":[{\"id\":\"e1\",\"kind\":\"command\",\"cmd\":\"cargo test -p x\",\"cwd\":\".\",\"exit\":0,\"log\":\"logs/1.log\",\"rerun\":true},{\"id\":\"e2\",\"kind\":\"file\",\"path\":\"shots/a.png\",\"caption\":\"…\"},{\"id\":\"o1\",\"kind\":\"observation\",\"text\":\"…\"}],\"defects\":[{\"id\":\"1\",\"claim\":\"…\",\"severity\":\"high\",\"category\":\"\($me.strategy)\",\"confidence\":\"high\",\"location\":{\"path\":\"src/x.rs\",\"line\":40},\"repro\":\"1. … 2. …\",\"evidence\":[\"e1\"]}]"
      + (if $r > 1 then ",\"cross_checks\":[{\"subject\":\"codex/AC-2\",\"outcome\":\"not_reproduced\",\"note\":\"…\",\"evidence\":[\"e3\"]}]" else "" end) + "}\n\n"
      + "Rules: " + (if $r == 1 then "exactly one result per criterion; " else "results optional (updates of your own); one cross_check per assignment; " end)
      + "pass needs a command or file evidence; fail needs evidence and a note; blocked and not_tested need a note; every evidence item is cited at least once; at most 40 evidence items and 20 defects; logs ≤ 8 MiB, files ≤ 15 MiB (media ≤ 200 MiB); paths relative, no .., not under rerun/. Unknown fields are rejected.\nAfter your reply, do not touch your worktree until the next brief.\nThen write one line to the file named by $NOA_RESULT: \"\($part) r\($r) written\".\nLast, if this message starts with a [noa-timeline …] line, run the command in it inside your sandbox (Noa queues the post there) with --from-result \"$NOA_RESULT\" and your reply'"'"'s summary as --summary.\n"
    end' > "$out"
  echo "$out"
}

# ---------------------------------------------------------------- reply
# Validates a verifier reply. Emits errors on stdout (none = valid).
validate_reply_errors() { # session round verifier file
  local s=$1 r=$2 v=$3 file=$4 j dir facts='{}' p kind
  if ! j=$(strip_fence "$file"); then echo "not valid JSON: $j"; return; fi
  dir=$(dirname "$file")
  # File facts for every cited path.
  while IFS=$'\t' read -r kind p; do
    [ -n "$p" ] || continue
    local fact
    if [ -L "$dir/$p" ]; then fact='{"ok":false,"why":"is a symbolic link"}'
    elif [ ! -f "$dir/$p" ]; then fact='{"ok":false,"why":"does not exist"}'
    else
      local size media=false; size=$(fsize "$dir/$p")
      case $(file -b --mime-type "$dir/$p" 2>/dev/null) in image/*|video/*) media=true ;; esac
      fact=$(jq -nc --argjson b "$size" --argjson media "$media" '{ok:true, bytes:$b, media:$media}')
    fi
    facts=$(jq -c --arg p "$p" --argjson f "$fact" '.[$p] = $f' <<< "$facts")
  done < <(jq -r '(.evidence // [])[] | if .kind == "command" then "log\t\(.log // "")" elif .kind == "file" then "file\t\(.path // "")" else empty end' <<< "$j" 2>/dev/null || true)
  jq -r --argjson sess "$(cat "$s/session.json")" --argjson r "$r" --arg v "$v" --argjson facts "$facts" \
    --argjson asg "$(cmd_assignments --session "$s" --round "$r")" --argjson ml "$MAX_LOG" --argjson mf "$MAX_EVIDENCE_FILE" --argjson mm "$MAX_MEDIA" "$COMMON_JQ"'
    ($sess.criteria | map(.id)) as $ac
    | ($sess.verifiers | map(.strategy) + ["conformance","falsify","regression","e2e","nonfunctional","other"] | unique) as $cats
    | if type != "object" then ["the file must hold one JSON object"] else
    . as $rep
    | ([(.evidence // [])[] | {key:.id, value:.}] | from_entries) as $E
    | ([(.results // [])[].evidence[]?] + [(.defects // [])[].evidence[]?] + [(.cross_checks // [])[].evidence[]?]) as $cited
    | unknown("reply"; ["summary","environment","results","evidence","defects","cross_checks"])
    + (if (.summary | nonempty) then [] else ["summary: required"] end)
    + (if .environment == null or (.environment | type) == "string" then [] else ["environment: must be text"] end)
    # results
    + ((.results // []) as $rs
       | (if $r == 1 then (($ac - [$rs[].criterion]) as $miss | if ($miss | length) > 0 then ["results: missing \($miss | join(", "))"] else [] end) else [] end)
       + ([$rs[].criterion] | group_by(.) | map(select(length > 1) | "results: more than one result for \(.[0])"))
       + [ $rs | to_entries[] | .key as $i | .value | "results[\($i)]" as $p
           | unknown($p; ["criterion","result","note","evidence"])
           + (if (.criterion | isin($ac)) then [] else ["\($p).criterion: \(.criterion) is not a criterion"] end)
           + enum($p; "result"; ["pass","fail","blocked","not_tested"])
           + (if .result == "pass" and ([(.evidence // [])[] | $E[.].kind | select(. == "command" or . == "file")] | length) == 0 then ["\($p): pass needs a command or file evidence"] else [] end)
           + (if .result == "fail" and (((.evidence // []) | length) == 0 or ((.note | nonempty) | not)) then ["\($p): fail needs evidence and a note"] else [] end)
           + (if (.result | isin(["blocked","not_tested"])) and ((.note | nonempty) | not) then ["\($p): \(.result) needs a note"] else [] end)
           | .[] ])
    # evidence
    + ((.evidence // []) as $es
       | (if ($es | length) > 40 then ["evidence: at most 40 items"] else [] end)
       + ([$es[].id] | group_by(.) | map(select(length > 1) | "evidence: id \(.[0]) is used twice"))
       + [ $cited[] | select($E[.] == null) | "cited evidence \(.) does not exist" ]
       + [ $es[] | select((.id | isin($cited)) | not) | "evidence \(.id) is never cited" ]
       + [ $es | to_entries[] | .key as $i | .value | "evidence[\($i)]" as $p
           | (if (.id | idok) then [] else ["\($p).id: 1-16 of [A-Za-z0-9_-]"] end)
           + (if .kind == "command" then
                unknown($p; ["id","kind","cmd","cwd","exit","log","rerun"])
                + (if (.cmd | nonempty) and (.cmd | length) <= 2000 then [] else ["\($p).cmd: 1-2000 characters"] end)
                + (if (.cwd | relpath) or .cwd == "." then [] else ["\($p).cwd: relative, no .."] end)
                + (if (.exit | type) == "number" and (.exit | floor) == .exit then [] else ["\($p).exit: an integer"] end)
                + (if (.rerun | type) == "boolean" then [] else ["\($p).rerun: true or false"] end)
                + (if (.log | relpath) | not then ["\($p).log: relative path, no .."]
                   elif (.log | startswith("rerun/")) then ["\($p).log: rerun/ is reserved"]
                   elif ($facts[.log].ok | not) then ["\($p).log: \(.log) \($facts[.log].why // "is missing")"]
                   elif $facts[.log].bytes > $ml then ["\($p).log: over 8 MiB"] else [] end)
              elif .kind == "file" then
                unknown($p; ["id","kind","path","caption","marks","shows"])
                + (if (.path | relpath) | not then ["\($p).path: relative path, no .."]
                   elif (.path | startswith("rerun/")) then ["\($p).path: rerun/ is reserved"]
                   elif ($facts[.path].ok | not) then ["\($p).path: \(.path) \($facts[.path].why // "is missing")"]
                   elif ($facts[.path].media and $facts[.path].bytes > $mm) or (($facts[.path].media | not) and $facts[.path].bytes > $mf) then ["\($p).path: over the size limit"] else [] end)
                + (if .shows != null and ($facts[.path].media | not) then ["\($p).shows: only for images and videos"] else [] end)
                + (if .shows != null and ([(.shows // [])[] | select(isin($ac) | not)] | length) > 0 then ["\($p).shows: names a criterion that does not exist"] else [] end)
              elif .kind == "observation" then
                unknown($p; ["id","kind","text"]) + (if (.text | nonempty) then [] else ["\($p).text: required"] end)
              else ["\($p).kind: command, file or observation"] end)
           | .[] ]
       + (if ([$es[] | select(.kind == "command" and .rerun == true)] | length) > 8 then ["evidence: at most 8 commands with rerun: true"] else [] end))
    # defects
    + ((.defects // []) as $ds
       | (if ($ds | length) > 20 then ["defects: at most 20"] else [] end)
       + ([$ds[].id] | group_by(.) | map(select(length > 1) | "defects: id \(.[0]) is used twice"))
       + [ $ds | to_entries[] | .key as $i | .value | "defects[\($i)]" as $p
           | unknown($p; ["id","claim","severity","category","confidence","location","repro","evidence"])
           + (if (.id | idok) then [] else ["\($p).id: 1-16 of [A-Za-z0-9_-]"] end)
           + (if (.claim | nonempty) and (.claim | length) <= 300 then [] else ["\($p).claim: one line, 1-300 characters"] end)
           + enum($p; "severity"; ["critical","high","medium","low","info"]) + enum($p; "category"; $cats) + enum($p; "confidence"; ["high","medium","low"])
           + (if .location == null or ((.location | type) == "object" and (.location.path | relpath)) then [] else ["\($p).location: null or {path, line?, end_line?} with a relative path"] end)
           + (if (.repro | nonempty) then [] else ["\($p).repro: required"] end)
           + (if ((.evidence // []) | length) > 0 then [] else ["\($p).evidence: at least one id"] end)
           | .[] ])
    # cross checks
    + ((.cross_checks // []) as $cs
       | if $r == 1 then (if ($cs | length) > 0 then ["cross_checks: not allowed in round 1"] else [] end)
         else
           ($asg[$v] // []) as $mine
           | (($mine - [$cs[].subject]) as $miss | if ($miss | length) > 0 then ["cross_checks: missing \($miss | join(", "))"] else [] end)
           + [ $cs | to_entries[] | .key as $i | .value | "cross_checks[\($i)]" as $p
               | unknown($p; ["subject","outcome","note","evidence"])
               + (if (.subject | isin($mine)) then [] else ["\($p).subject: \(.subject) is not one of your assignments"] end)
               + enum($p; "outcome"; ["reproduced","not_reproduced","disputed"])
               + (if ((.evidence // []) | length) == 0 and ((.outcome == "disputed" and (.note | nonempty)) | not) then ["\($p): evidence required (or disputed with a note)"] else [] end)
               | .[] ]
         end)
    end | .[]' <<< "$j" || echo "validator failed on this reply"
}

cmd_ingest() {
  local s='' r='' v=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --round) r=$2; shift 2 ;; --verifier) v=$2; shift 2 ;; *) die "ingest: unknown option $1" ;; esac; done
  s=$(sess "$s"); [ "$(sget "$s" '.frozen // false')" = true ] || die "the criteria are not frozen"
  local src errs; src=$(reply_dir "$s" "$r" "$v")/reply.json
  errs=$(validate_reply_errors "$s" "$r" "$v" "$src")
  if [ -n "$errs" ]; then correction verification "$src" "$errs"; return 1; fi
  local dst="$s/r$r/$v" edir="$s/evidence/r$r/$v" sdir; sdir=$(dirname "$src")
  mkdir -p "$dst" "$edir"
  strip_fence "$src" | jq . > "$dst/.reply.json.tmp"
  mv "$dst/.reply.json.tmp" "$dst/reply.json"
  local index='{}' id kind p rest
  while IFS= read -r rest; do
    id=$(jq -r .id <<< "$rest"); kind=$(jq -r .kind <<< "$rest"); p=$(jq -r '.log // .path // ""' <<< "$rest")
    local key="$v/r$r/$id" fact
    if [ "$kind" = observation ]; then
      fact=$(jq -nc --arg k observation '{kind:$k, stored:false}')
    elif [ -n "$p" ] && [ -f "$sdir/$p" ] && [ ! -L "$sdir/$p" ]; then
      mkdir -p "$edir/$(dirname "$p")"; cp "$sdir/$p" "$edir/$p"
      fact=$(jq -nc --arg k "$kind" --arg p "evidence/r$r/$v/$p" --argjson b "$(fsize "$edir/$p")" --arg h "$(sha256 "$edir/$p")" '{kind:$k, path:$p, bytes:$b, sha256:$h, stored:true}')
    else
      fact=$(jq -nc --arg k "$kind" '{kind:$k, stored:false, why:"gone before ingest"}')
    fi
    fact=$(jq -c --argjson e "$rest" '. + ($e | {cmd, cwd, exit, rerun, caption, text} | with_entries(select(.value != null)))' <<< "$fact")
    index=$(jq -c --arg k "$key" --argjson f "$fact" '.[$k] = $f' <<< "$index")
  done < <(jq -c '.evidence[]' "$dst/reply.json")
  printf '%s\n' "$index" | jq . > "$s/evidence/r$r/$v.index.json"
  { printf '# Evidence, round %s\n\n| key | kind | stored | bytes | sha256 |\n|---|---|---|---|---|\n' "$r"
    jq -rs 'add | to_entries[] | "| \(.key) | \(.value.kind) | \(.value.stored) | \(.value.bytes // "") | \(.value.sha256 // "") |"' "$s/evidence/r$r/"*.index.json
  } > "$s/evidence/r$r/manifest.md"
  echo "ingested $v r$r: $(jq length <<< "$index") evidence items"
}

# ---------------------------------------------------------------- reruns
cmd_rerun_script() {
  local s='' r='' v=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --round) r=$2; shift 2 ;; --verifier) v=$2; shift 2 ;; *) die "rerun-script: unknown option $1" ;; esac; done
  s=$(sess "$s"); [ -f "$s/r$r/$v/reply.json" ] || die "ingest $v r$r first"
  [ "$(sget "$s" .isolation)" = worktree ] || { echo "re-runs are off in shared isolation" >&2; exit 3; }
  local wt; wt=$(jq -r --arg v "$v" '.worktrees[$v].path' "$s/session.json")
  local dir="$s/r$r/$v/rerun"; [ ! -e "$dir" ] || die "$dir already exists"
  mkdir -p "$dir"
  local n=0 items='[]' id cmd cwd ex
  while IFS= read -r line; do
    n=$((n + 1)); id=$(jq -r .id <<< "$line"); cmd=$(jq -r .cmd <<< "$line"); cwd=$(jq -r .cwd <<< "$line"); ex=$(jq -r .exit <<< "$line")
    printf '%s\n' "$cmd" > "$dir/$n.cmd"
    items=$(jq -c --argjson n "$n" --arg id "$id" --arg cwd "$cwd" --argjson ex "$ex" --arg h "$(sha256 "$dir/$n.cmd")" \
      '. + [{n:$n, id:$id, cwd:$cwd, reported_exit:$ex, cmd_sha256:$h}]' <<< "$items")
  done < <(jq -c '.evidence[] | select(.kind == "command" and .rerun == true)' "$s/r$r/$v/reply.json" | head -n 8)
  if [ "$n" -eq 0 ]; then rmdir "$dir"; echo "nothing to re-run for $v r$r" >&2; exit 3; fi
  local q_wt q_dir; q_wt=$(printf '%q' "$wt"); q_dir=$(printf '%q' "$dir")
  {
    printf '#!/bin/bash\n# Generated by noa-verify.sh: re-runs %s commands of %s r%s in its worktree.\nset -m\nWT=%s\nD=%s\nLIMIT=%s\n' \
      "$n" "$v" "$r" "$q_wt" "$q_dir" "$RERUN_TIMEOUT"
    cat <<'RUN'
run() { # n cwd
  local n=$1 cwd=$2 pid t=0
  if ! cd "$WT/$cwd" 2>"$D/$n.log"; then : > "$D/$n.nocwd"; return; fi
  "${SHELL:-/bin/sh}" "$D/$n.cmd" < /dev/null >> "$D/$n.log" 2>&1 &
  pid=$!
  echo "$pid" > "$D/$n.pid"
  while kill -0 "$pid" 2>/dev/null; do
    sleep 1; t=$((t + 1))
    if [ "$t" -ge "$LIMIT" ]; then
      kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null
      sleep 5; kill -KILL -- "-$pid" 2>/dev/null || true
      : > "$D/$n.timeout"; break
    fi
  done
  wait "$pid"; echo $? > "$D/$n.exit.tmp" && mv "$D/$n.exit.tmp" "$D/$n.exit"
}
RUN
    jq -r '.[] | "run \(.n) \(.cwd | @sh)"' <<< "$items"
    cat <<'RUN'
: > "$D/done"
echo "re-run finished: $D"
RUN
  } > "$dir/run.sh"
  jq -n --argjson items "$items" --arg h "$(sha256 "$dir/run.sh")" --arg wt "$wt" '{worktree:$wt, script_sha256:$h, items:$items}' > "$dir/request.json"
  echo "$dir"
}

cmd_rerun_collect() {
  local s='' r='' v=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --round) r=$2; shift 2 ;; --verifier) v=$2; shift 2 ;; *) die "rerun-collect: unknown option $1" ;; esac; done
  s=$(sess "$s"); local dir="$s/r$r/$v/rerun"; [ -f "$dir/request.json" ] || die "no re-run requested for $v r$r"
  local changed=false out='[]' n id rep why outcome ex
  [ "$(sha256 "$dir/run.sh")" = "$(jq -r .script_sha256 "$dir/request.json")" ] || changed=true
  mkdir -p "$s/evidence/r$r/$v.rerun"
  while IFS=$'\t' read -r n id rep; do
    why=''; ex=null
    [ "$(sha256 "$dir/$n.cmd")" = "$(jq -r --argjson n "$n" '.items[] | select(.n == $n) | .cmd_sha256' "$dir/request.json")" ] || changed=true
    if $changed; then outcome=not_run; why="re-run script was changed"
    elif [ -e "$dir/$n.nocwd" ]; then outcome=not_run; why="the reported cwd could not be entered in the worktree; the command did not run"
    elif [ -e "$dir/$n.timeout" ]; then outcome=timed_out
    elif [ -f "$dir/$n.exit" ]; then ex=$(cat "$dir/$n.exit"); if [ "$ex" = "$rep" ]; then outcome=matched; else outcome=differed; fi
    elif [ -f "$dir/$n.pid" ]; then outcome=not_run; why="the re-run was stopped before it finished"
    else outcome=not_run; why="re-run did not finish"; fi
    local log=''
    if [ -f "$dir/$n.log" ]; then head -c "$MAX_LOG" "$dir/$n.log" > "$s/evidence/r$r/$v.rerun/$n.log"; log="evidence/r$r/$v.rerun/$n.log"; fi
    out=$(jq -c --arg k "$v/r$r/$id" --arg o "$outcome" --arg why "$why" --argjson rep "$rep" --argjson ex "$ex" --arg log "$log" \
      '. + [{key:$k, outcome:$o, reported_exit:$rep, rerun_exit:$ex} + (if $why != "" then {why:$why} else {} end) + (if $log != "" then {log:$log} else {} end)]' <<< "$out")
  done < <(jq -r '.items[] | [.n, .id, .reported_exit] | @tsv' "$dir/request.json")
  printf '%s\n' "$out" | jq . > "$s/r$r/$v/rerun.json"
  jq -r '.[] | "\(.key): \(.outcome)\(if .why then " (\(.why))" else "" end)"' <<< "$out"
}

# ---------------------------------------------------------------- judge
cmd_validate_judge() {
  local s='' r='' file=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --round) r=$2; shift 2 ;; -*) die "unknown option $1" ;; *) file=$1; shift ;; esac; done
  s=$(sess "$s"); file=${file:-$s/r$r/judge.json}
  local j errs prev cur
  if ! j=$(strip_fence "$file"); then correction judge "$file" "not valid JSON: $j"; return 1; fi
  prev=$(cmd_state --session "$s" --through $((r - 1)))
  cur=$(jq -n --argjson rounds "$(rounds_json "$s" "$r" | jq -c --argjson r "$r" 'map(if .round == $r then .judge = null else . end)')" "$FOLD")
  errs=$(jq -r --argjson sess "$(cat "$s/session.json")" --argjson r "$r" --argjson prev "$prev" --argjson st "$cur" "$COMMON_JQ"'
    ($sess.criteria) as $C | ($C | map(.id)) as $ac | ($sess.verifiers | map(.id)) as $vs | $sess.max_rounds as $max
    | ([$st.raw | to_entries[] | select(.value.round == $r) | .key]) as $raws
    # evidence for a criterion: keys cited by a result on it, or by a check about a result on it, or media whose shows names it
    | def subj_c: split("/") | if length == 2 then .[1] else null end;
      def ev_for($c): [($st.results[] | select(.criterion == $c) | .keys[]), ($st.checks[] | select((.subject | subj_c) == $c) | .keys[])] | unique;
      def counts($k): ($st.index[$k].stored // false) and ($st.index[$k].kind | isin(["command","file"]));
      def contested($res): [$st.checks[] | select(.subject == "\($res.verifier)/\($res.criterion)" and .round > $res.round and .outcome == "not_reproduced" and ([.keys[] | select(counts(.))] | length) > 0)] | length > 0;
      def open_fails($c): [$st.results[] | select(.criterion == $c and .result == "fail") | . as $f
          | select(([$st.checks[] | select(.subject == "\($f.verifier)/\($c)" and .round > $f.round and .outcome == "not_reproduced" and ([.keys[] | select(counts(.))] | length) > 0)] | length) == 0)
          | "\($f.verifier)'"'"'s R\($f.round) fail"];
      def confirmed_fails($c): [$st.results[] | select(.criterion == $c and .result == "fail") | . as $f
          | select(([$st.checks[] | select(.subject == "\($f.verifier)/\($c)" and .round > $f.round and .outcome == "reproduced")] | length) > 0) | "\($f.verifier)'"'"'s R\($f.round) fail"];
      def backs_failure($c): [($st.results[] | select(.criterion == $c and .result == "fail") | .keys[]),
          ($st.checks[] | select(.outcome == "reproduced") | . as $k | select((($k.subject | subj_c) == $c) and ([$st.results[] | select("\(.verifier)/\(.criterion)" == $k.subject and .result == "fail")] | length) > 0) | .keys[]),
          ($st.checks[] | select(.outcome == "reproduced" and ((.subject | contains("/")) | not)) | .keys[])] | unique | map(select(counts(.)));
    if type != "object" then ["the file must hold one JSON object"] else
    . as $out
    | unknown("judge"; ["summary","rulings","defect_ops","assign","verdict","close"])
    + (if (.summary | nonempty) then [] else ["summary: required"] end)
    + ((.rulings // []) as $rs
       | (($ac - [$rs[].criterion]) as $miss | if ($miss | length) > 0 then ["rulings: missing \($miss | join(", "))"] else [] end)
       + ([$rs[].criterion] | group_by(.) | map(select(length > 1) | "rulings: more than one ruling for \(.[0])"))
       + [ $rs[] | . as $ru | "rulings \(.criterion)" as $p
           | unknown($p; ["criterion","ruling","rationale","evidence"])
           + (if (.criterion | isin($ac)) then [] else ["\($p): not a criterion"] end)
           + enum($p; "ruling"; ["verified","failed","inconclusive","not_applicable","same"])
           + [ (.evidence // [])[] | select($st.index[.] == null) | "\($p): cited evidence \(.) does not exist" ]
           + (if .ruling == "same" and $prev.rulings[.criterion] == null then ["\($p): same needs a previous ruling"] else [] end)
           + (if (.ruling | isin(["inconclusive","not_applicable"])) and ((.rationale | nonempty) | not) then ["\($p): \(.ruling) needs a rationale"] else [] end)
           + (if .ruling == "verified" then
                (ev_for($ru.criterion)) as $evc
                | ([(.evidence // [])[] | select(isin($evc) | not)] | map("\($ru.criterion): cited evidence \(.) is not evidence for \($ru.criterion)"))
                + (if ([(.evidence // [])[] | select(counts(.))] | length) == 0 then ["\($ru.criterion): verified needs a cited stored command or file (an observation alone never verifies)"] else [] end)
                + (open_fails($ru.criterion) | map("\($ru.criterion): verified despite \(.), which no not_reproduced cross-check with stored evidence has answered"))
                + (confirmed_fails($ru.criterion) | map("\($ru.criterion): verified despite \(.), which a reproduced cross-check confirmed"))
                + ( [$st.results[] | select(.criterion == $ru.criterion and .result == "pass") | select(contested(.) | not) | select(([.keys[] | select(counts(.))] | length) > 0)] as $passes
                    | ([$passes[].keys[] | select(isin($ru.evidence // []) and $st.index[.].kind == "command" and ($st.reruns[.].outcome // "") == "matched")] | length > 0) as $matched
                    | (([$passes[].verifier] | unique | length) >= 2) as $two
                    | if $matched or $two then [] else ["\($ru.criterion): verified needs a matched re-run or two independent passes"] end )
              elif .ruling == "failed" then
                (backs_failure($ru.criterion)) as $b
                | if ([(.evidence // [])[] | select(isin($b))] | length) == 0 then ["\($ru.criterion): failed needs a cited fail result or reproduced evidence"] else [] end
              else [] end)
           | .[] ])
    + ( reduce (.defect_ops // [])[] as $op ({ids:($prev.defects | with_entries(.value = (.value.status // "open"))), sev:($prev.defects | with_entries(.value = .value.severity)), errs:[], placed:[]};
          if $op.op == "add" then
            (if ($op.id | idok) | not then .errs += ["defect add: id 1-16 of [A-Za-z0-9_-]"] elif .ids[$op.id] != null then .errs += ["defect add \($op.id): id is taken"] elif ($op.id | isin($ac)) then .errs += ["defect add \($op.id): id equals a criterion id"] else . end)
            | .errs += (if ($op.from | type) == "array" and ($op.from | length) > 0 then [] else ["defect add \($op.id): from must be non-empty"] end)
            | .errs += ($op | enum("defect add \($op.id)"; "severity"; ["critical","high","medium","low","info"]) + enum("defect add \($op.id)"; "status"; ["open","agreed","disputed","rejected"]))
            | .errs += (if ($op.claim | nonempty) then [] else ["defect add \($op.id): claim required"] end)
            | .placed += ($op.from // []) | .ids[$op.id] = $op.status | .sev[$op.id] = $op.severity
          elif $op.op == "merge" then
            (if .ids[$op.id] == null then .errs += ["defect merge \($op.id): not a defect"] else . end)
            | reduce ($op.from // [])[] as $k (.; if .ids[$k] != null then .ids[$k] = "merged" elif ($k | isin($raws)) then .placed += [$k] else .errs += ["defect merge \($op.id): \($k) is neither a raw defect of this round nor a defect"] end)
          elif $op.op == "update" then
            (if .ids[$op.id] == null then .errs += ["defect update \($op.id): no such defect"] else . end)
            | (if $op.status then .ids[$op.id] = $op.status else . end) | (if $op.severity then .sev[$op.id] = $op.severity else . end)
          elif $op.op == "dismiss" then
            (if ($op.raw | isin($raws)) | not then .errs += ["defect dismiss: \($op.raw) is not a raw defect of this round"] else . end)
            | .errs += (if ($op.reason | nonempty) then [] else ["defect dismiss \($op.raw): reason required"] end) | .placed += [$op.raw]
          else .errs += ["defect_ops: unknown op \($op.op)"] end)
        | . as $sim
        | $sim.errs
        + (($raws - $sim.placed) as $u | if ($u | length) > 0 then ["unassigned raw defects: \($u | join(", "))"] else [] end)
        + [ ($out.assign // {}) | to_entries[] | .key as $who
            | (if ($who | isin($vs)) | not then ["assign: \($who) is not a verifier"] else [] end)
            + [ .value[] | select((startswith("\($who)/")) or ((contains("/") | not) and ($sim.ids[.] == null)) or (contains("/") and ((split("/")[0] | isin($vs) | not) or (split("/")[1] | isin($ac) | not)))) | "assign: \($who) cannot take \(.)" ]
            | .[] ]
        + ( ($prev.rulings + ([($out.rulings // [])[] | select(.ruling != "same") | {key:.criterion, value:.}] | from_entries)) as $R
            | (if $out.verdict == null then
                 (if $r >= $max then ["verdict: required in the last round"] else [] end)
                 + (if ($out.close // false) then ["close: needs a verdict"] else [] end)
               else
                 ($out.verdict) as $v
                 | ([$C[] | select(.priority == "must") | .id]) as $must
                 | ([$must[] | select($R[.].ruling == "verified")]) as $mv
                 | ([$must[] | select($R[.].ruling == "failed")]) as $mf
                 | ([$must[] | select($R[.].ruling == "inconclusive")]) as $mi
                 | ([$sim.ids | to_entries[] | select(.value | isin(["open","agreed","disputed"])) | .key]) as $live
                 | ([$live[] | select($sim.sev[.] | isin(["critical","high"]))]) as $livehigh
                 | ($v | unknown("verdict"; ["decision","rationale","blocking"]))
                 + ($v | enum("verdict"; "decision"; ["pass","pass_with_issues","fail","inconclusive"]))
                 + (if ($v.rationale | nonempty) then [] else ["verdict.rationale: required"] end)
                 + (if $r < $max and (($out.close // false) | not) then ["verdict: only in the last round or with close"] else [] end)
                 + (if ($out.close // false) and $r == 1 and $max != 1 and (([$ac[] | select($R[.].ruling != "verified")] | length) > 0) then ["close: not allowed in round 1 unless max_rounds is 1 or every criterion is verified"] else [] end)
                 + [ ($v.blocking // [])[] | select(($R[.].ruling == "verified") or (($sim.ids[.] == null) and ((. | isin($ac)) | not))) | "verdict.blocking: \(.) cannot block" ]
                 + (if $v.decision == "pass" then
                      (if ($mv | length) != ($must | length) then ["verdict: pass needs every must criterion verified"] else [] end)
                      + (if ($livehigh | length) > 0 then ["verdict: pass with live critical/high defects \($livehigh | join(", "))"] else [] end)
                    elif $v.decision == "pass_with_issues" then
                      ([$must[] | select($R[.].ruling != "verified" and (($R[.].ruling == "not_applicable" and (. | isin($v.blocking // []))) | not))] | if length > 0 then ["verdict: pass_with_issues needs every must verified (not verified: \(join(", ")))"] else [] end)
                      + ([$C[] | select(.priority == "should" and $R[.id].ruling != "verified" and $R[.id].ruling != "not_applicable") | .id] + $live | map(select(isin($v.blocking // []) | not)) | if length > 0 then ["verdict.blocking: must list \(join(", "))"] else [] end)
                    elif $v.decision == "fail" then
                      (if ($mf | length) == 0 then ["verdict: fail needs a failed must criterion"] else [] end)
                      + ($mf | map(select(isin($v.blocking // []) | not)) | if length > 0 then ["verdict.blocking: must list every failed must criterion (\(join(", ")))"] else [] end)
                    elif $v.decision == "inconclusive" then
                      (if ($mi | length) == 0 or ($mf | length) > 0 then ["verdict: inconclusive needs an inconclusive must criterion and none failed"] else [] end)
                    else [] end)
               end)
            + (if $out.verdict != null then [$ac[] | select($R[.] == null) | "\(.) is not ruled"] else [] end) ))
    end | .[]' <<< "$j") || errs="validator failed on this file"
  if [ -n "$errs" ]; then correction judge "$file" "$errs"; return 1; fi
  echo "ok: $file accepted"
}

# ---------------------------------------------------------------- report
cmd_report() {
  local s='' ended=false
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --ended-by-user) ended=true; shift ;; *) die "report: unknown option $1" ;; esac; done
  s=$(sess "$s")
  cmd_state --session "$s" | jq -r --argjson sess "$(cat "$s/session.json")" --argjson m "$(cat "$s/target/manifest.json")" --argjson ended "$ended" --arg s "$s" "$COMMON_JQ"'
    . as $st
    | "# 検証結果\n\n\($m.label) · session \($sess.id) · judge \($sess.judge) · \($sess.verifiers | map("\(.id)/\(.strategy)") | join(", ")) · isolation \($sess.isolation)\(if $sess.isolation == "shared" then " (not enforced; re-runs off)" else "" end)\n\n"
    + "## 総合判定\n\n" + (if $st.verdict then "**\($st.verdict.decision)**\n\n\($st.verdict.rationale)\n" + (if (($st.verdict.blocking // []) | length) > 0 then "\nBlocking: \($st.verdict.blocking | join(", "))\n" else "" end)
                          elif $ended then "判定なし（ユーザーが終了）\n" else "判定なし（未完了）\n" end)
    + "\n## 受け入れ基準\n\n| id | priority | ruling | statement |\n|---|---|---|---|\n"
    + (($sess.criteria // []) | map("| \(.id) | \(.priority) | \($st.rulings[.id].ruling // "—") | \(.statement) |") | join("\n")) + "\n"
    + "\n### 判定理由\n\n" + (($sess.criteria // []) | map(. as $c | $st.rulings[$c.id] | select(. != null) | "- \($c.id) \(.ruling) (R\(.round)): \(.rationale // "")\(if ((.evidence // []) | length) > 0 then "\n  evidence: \(.evidence | map("\(.) → \($st.index[.].path // "not stored")\(if $st.reruns[.] then " (re-run \($st.reruns[.].outcome))" else "" end)") | join("; "))" else "" end)") | join("\n")) + "\n"
    + "\n## 欠陥\n\n" + ([$st.defects[] | select((.status // "open") | isin(["open","agreed","disputed"])) | "- \(.id) [\(.severity)] \(.claim)\(if .rationale then " — \(.rationale)" else "" end)\n  sources: \(.sources | join(", "))"] | if length == 0 then "（ありません）" else join("\n") end) + "\n"
    + "\n## 結果一覧\n\n" + ($st.results | map("- \(.verifier)/\(.criterion) R\(.round): \(.result)\(if .note then " — \(.note)" else "" end)") | if length == 0 then "（ありません）" else join("\n") end) + "\n"
    + "\n## 追試\n\n" + ($st.checks | map("- \(.verifier) R\(.round) on \(.subject): \(.outcome)\(if .note then " — \(.note)" else "" end)") | if length == 0 then "（ありません）" else join("\n") end) + "\n"
    + "\n## 再実行\n\n" + ($st.reruns | to_entries | map("- \(.key): \(.value.outcome) (reported \(.value.reported_exit), re-run \(.value.rerun_exit // "—"))\(if .value.why then " — \(.value.why)" else "" end)") | if length == 0 then "（ありません）" else join("\n") end)
    + "\n\nRe-runs ran in a separate command pane in each verifier'"'"'s worktree; a matched re-run means only that the exit status matched.\n"
    + "\n## 証跡\n\nStored under \($s)/evidence/ with SHA-256 (see evidence/r<N>/manifest.md).\n"
    + "\n## ラウンド記録\n\n" + ($st.summaries | map("- R\(.round): \(.summary)") | if length == 0 then "- R1: （中断）" else join("\n") end) + "\n"
  ' > "$s/report.md"
  echo "$s/report.md"
}

cmd_fix_task() {
  local s='' crit='' defs=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; --criteria) crit=$2; shift 2 ;; --defects) defs=$2; shift 2 ;; *) die "fix-task: unknown option $1" ;; esac; done
  s=$(sess "$s"); [ -n "$crit$defs" ] || die "fix-task needs --criteria and/or --defects"
  local n=1; while [ -e "$s/fix-$n.md" ]; do n=$((n + 1)); [ "$n" -le 999 ] || die "fix-999 reached"; done
  cmd_state --session "$s" | jq -r --argjson sess "$(cat "$s/session.json")" --argjson m "$(cat "$s/target/manifest.json")" \
    --arg crit "$crit" --arg defs "$defs" --arg s "$s" "$COMMON_JQ"'
    . as $st
    | ($crit | split(",") | map(select(length > 0))) as $cw | ($defs | split(",") | map(select(length > 0))) as $dw
    | [($sess.criteria // [])[] | select(.id | isin($cw))] as $cs | [$st.defects[] | select(.id | isin($dw))] as $ds
    | if ($cs | length) != ($cw | length) or ($ds | length) != ($dw | length) then error("unknown criterion or defect id") else . end
    | def tail($k): ($st.index[$k].path // null) as $p | if $p and $st.index[$k].kind == "command" then "  - \($k): `\($st.index[$k].cmd)` exit \($st.index[$k].exit), log \($s)/\($p) (read its last 80 lines)" else empty end;
    "# Fix request from verification \($sess.id)\n\nA panel of coding agents verified a change in this repository (\($m.label)) by running it against acceptance criteria, and a judge ruled on each one from recorded evidence. Fix the \($cs | length) failed criteri\(if ($cs | length) == 1 then "on" else "a" end) and \($ds | length) defect\(if ($ds | length) == 1 then "" else "s" end) below in this working tree.\n\n"
    + "## What was verified\n\n" + (if $m.merge_base then "- The change from \($m.base_ref) `\($m.base_sha[0:10])` (merge base `\($m.merge_base[0:10])`) to \(if $m.head_ref then "\($m.head_ref) `\($m.head_sha[0:10])`" else "the work tree (on `\($m.head_sha[0:10])`, with its uncommitted and untracked changes)" end).\n" else "- The tree as it was at \($m.head_ref // "the work tree on") `\($m.head_sha[0:10])`.\n" end)
    + "\n## How to work\n\n- Fix only what is listed here.\n- Reproduce each failure first with the cited command; check the current files before you edit.\n- Follow the repository'"'"'s own rules (AGENTS.md, CLAUDE.md, CONTRIBUTING) and run the checks that cover what you change.\n- Do not push, publish, or open pull requests.\n- End with a report: for each criterion and defect id, what you changed, or why you left it.\n\n"
    + (if $st.verdict then "## The judge'"'"'s verdict: \($st.verdict.decision)\n\n\($st.verdict.rationale)\n\n" else "" end)
    + "## Failed criteria\n\n" + ($cs | map(. as $c | "### \(.id) [\(.priority)] \(.statement)\n\n- How to check: \(.how)\n- Ruling: \($st.rulings[.id].ruling // "—"): \($st.rulings[.id].rationale // "")\n" + ([($st.rulings[.id].evidence // [])[] | tail(.)] | join("\n"))) | if length == 0 then "（ありません）" else join("\n\n") end)
    + "\n\n## Defects\n\n" + ($ds | map("### \(.id) [\(.severity)] \(.claim)\n\n" + (.sources | map(. as $k | $st.raw[$k] | select(. != null) | "- Repro (\($k)): \(.repro)") | join("\n"))) | if length == 0 then "（ありません）" else join("\n\n") end) + "\n"
  ' > "$s/fix-$n.md"
  echo "$s/fix-$n.md"
}

cmd_cleanup() {
  local s=''
  while [ $# -gt 0 ]; do case $1 in --session) s=$2; shift 2 ;; *) die "cleanup: unknown option $1" ;; esac; done
  s=$(sess "$s"); local repo; repo=$(sget "$s" .repo)
  local listing; listing=$(g -C "$repo" worktree list --porcelain)
  jq -r '.worktrees | to_entries[] | [.key, .value.path, .value.branch] | @tsv' "$s/session.json" | while IFS=$'\t' read -r v wt br; do
    if ! grep -qxF "worktree $wt" <<< "$listing"; then echo "$v: $wt is not a worktree any more (already removed)"; continue; fi
    if [ "$(g -C "$wt" rev-parse --abbrev-ref HEAD)" != HEAD ]; then echo "$v: kept $wt (not detached: someone switched it to a branch)"; continue; fi
    if g -C "$repo" worktree remove --force "$wt"; then echo "$v: removed $wt"; else echo "$v: kept $wt (git refused)"; continue; fi
    if [ -n "$br" ]; then
      if g -C "$repo" branch -d "$br" >/dev/null 2>&1; then echo "$v: deleted branch $br"; else echo "$v: kept branch $br (not merged)"; fi
    fi
  done
}

[ $# -gt 0 ] || { usage; exit 2; }
cmd=$1; shift
case $cmd in
  -h|--help|help) usage ;;
  init) cmd_init "$@" ;;
  brief) cmd_brief "$@" ;;
  validate-criteria) cmd_validate_criteria "$@" ;;
  freeze) cmd_freeze "$@" ;;
  prepare-worktree) cmd_prepare_worktree "$@" ;;
  reply-path) cmd_reply_path "$@" ;;
  ingest) cmd_ingest "$@" ;;
  rerun-script) cmd_rerun_script "$@" ;;
  rerun-collect) cmd_rerun_collect "$@" ;;
  assignments) cmd_assignments "$@" ;;
  validate-judge) cmd_validate_judge "$@" ;;
  state) cmd_state "$@" ;;
  report) cmd_report "$@" ;;
  fix-task) cmd_fix_task "$@" ;;
  cleanup) cmd_cleanup "$@" ;;
  *) usage >&2; exit 2 ;;
esac
