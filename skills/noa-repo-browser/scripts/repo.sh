#!/usr/bin/env bash
# Repository/worktree inspection from the shell, matching what the Noa Repo
# Browser widget shows. Read-only: never changes a worktree, index or ref.
set -euo pipefail

usage() {
  cat <<'USAGE'
usage: repo.sh <command> [options]

Commands (all read-only; --repo DIR defaults to the current directory):
  base       [--base REF]                    Comparison base: REF, else local main,
                                             master, then origin/HEAD. Prints "<ref>\t<sha>".
  worktrees  [--base REF]                    TSV: path, branch, head7, dirty files,
                                             ahead, behind (vs base), pane labels.
  changes    [--worktree P] [--mode unstaged|staged|base] [--base REF]
                                             TSV: added, deleted, path (untracked: ?\t?\tpath).
  diff       [--worktree P] [--mode …] [--base REF] [-- PATH…]
  commits    [--worktree P] [--base REF]     Up to 50 commits in the worktree not in base.
  show       [--worktree P] SHA              One commit with its patch.
  overlap    [--committed] [--base REF]      Files edited in two or more worktrees
                                             (同時編集). TSV: path, worktrees (comma).
  conflicts  [--base REF] [--pairs]          Predicted merge conflicts of each worktree's
                                             HEAD into base (git >= 2.38). --pairs also
                                             checks every pair of worktree HEADs.
                                             TSV: target, into, status, path.
  quote      --path F --lines A[-B] [--worktree P] [--mode …] [--base REF] [--no-lead]
                                             The widget's quote block for a review prompt.

Modes: unstaged = working tree vs index (plus untracked), staged = index vs HEAD,
base = merge-base(base, HEAD)...HEAD (committed changes; default for diff/quote).
USAGE
}

die() { printf 'repo.sh: %s\n' "$*" >&2; exit 1; }

repo=. worktree="" mode="" base_ref="" committed=0 pairs=0 path="" lines="" lead=1 rest=()
g() { git --no-optional-locks -c diff.autoRefreshIndex=false -C "$1" "${@:2}"; }

parse() {
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=${2:?}; shift 2 ;;
      --worktree) worktree=${2:?}; shift 2 ;;
      --mode) mode=${2:?}; shift 2 ;;
      --base) base_ref=${2:?}; shift 2 ;;
      --committed) committed=1; shift ;;
      --pairs) pairs=1; shift ;;
      --path) path=${2:?}; shift 2 ;;
      --lines) lines=${2:?}; shift 2 ;;
      --no-lead) lead=0; shift ;;
      --) shift; rest+=("$@"); break ;;
      -*) die "unknown option: $1" ;;
      *) rest+=("$1"); shift ;;
    esac
  done
  case $mode in ""|unstaged|staged|base) ;; *) die "--mode must be unstaged, staged or base" ;; esac
  g "$repo" rev-parse --git-dir >/dev/null 2>&1 || die "not a git repository: $repo"
  [ -n "$worktree" ] || worktree=$(g "$repo" rev-parse --show-toplevel)
}

# Prints "<ref>\t<sha>" of the comparison base.
resolve_base() {
  local dir=$1 ref sha
  if [ -n "$base_ref" ]; then
    sha=$(g "$dir" rev-parse --verify --quiet "$base_ref^{commit}") || die "unknown base: $base_ref"
    printf '%s\t%s\n' "$base_ref" "$sha"; return
  fi
  for ref in main master; do
    if sha=$(g "$dir" rev-parse --verify --quiet "refs/heads/$ref^{commit}"); then
      printf '%s\t%s\n' "$ref" "$sha"; return
    fi
  done
  if ref=$(g "$dir" symbolic-ref --quiet --short refs/remotes/origin/HEAD 2>/dev/null) &&
     sha=$(g "$dir" rev-parse --verify --quiet "$ref^{commit}"); then
    printf '%s\t%s\n' "$ref" "$sha"; return
  fi
  die "no comparison base (no main, master or origin/HEAD); pass --base REF"
}

# Worktree paths, one per line (NUL-safe enough for paths without newlines).
worktree_paths() {
  g "$repo" worktree list --porcelain | awk '/^worktree /{print substr($0,10)}'
}

branch_of() {
  local b
  if b=$(g "$1" symbolic-ref --quiet --short HEAD 2>/dev/null); then printf '%s\n' "$b"
  else printf '(detached)\n'; fi
}

pane_labels() {
  [ -n "${NOA_BIN:-}" ] || return 0
  "$NOA_BIN" +ctl ls 2>/dev/null | jq -r 'select(.cwd != null) | select((.label // "") | startswith("board:") | not) | [.cwd, ("pane " + .paneId + ":" + (.label // .name // .process // "?"))] | @tsv' 2>/dev/null || true
}

cmd_worktrees() {
  local b base_sha panes wt head dirty ab ahead behind labels
  b=$(resolve_base "$repo"); base_sha=${b#*$'\t'}
  panes=$(pane_labels)
  printf 'path\tbranch\thead\tdirty\tahead\tbehind\tpanes\n'
  while IFS= read -r wt; do
    [ -d "$wt" ] || { printf '%s\t(missing)\t-\t-\t-\t-\t\n' "$wt"; continue; }
    head=$(g "$wt" rev-parse --short HEAD 2>/dev/null || echo -)
    dirty=$(g "$wt" status --porcelain=v1 -z --untracked-files=all | tr -cd '\0' | wc -c | tr -d ' ')
    ab=$(g "$wt" rev-list --left-right --count "$base_sha...HEAD" 2>/dev/null || printf '0\t0')
    behind=${ab%%[[:space:]]*}; ahead=${ab##*[[:space:]]}
    labels=$(printf '%s\n' "$panes" | awk -F'\t' -v d="$wt" '$1 == d || index($1, d "/") == 1 {print $2}' | paste -sd, -)
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$wt" "$(branch_of "$wt")" "$head" "$dirty" "$ahead" "$behind" "$labels"
  done < <(worktree_paths)
}

# Sets RANGE to the `git diff` arguments of the chosen mode (default: $1).
RANGE=()
set_range() {
  local m=${mode:-$1} b mb
  RANGE=()
  case $m in
    unstaged) ;;
    staged) RANGE=(--cached) ;;
    base)
      b=$(resolve_base "$worktree")
      mb=$(g "$worktree" merge-base "${b#*$'\t'}" HEAD) || die "no merge base with ${b%%$'\t'*}"
      RANGE=("$mb" HEAD) ;;
  esac
}

cmd_changes() {
  set_range unstaged
  g "$worktree" --literal-pathspecs diff --no-ext-diff --no-textconv --no-color --numstat ${RANGE[@]+"${RANGE[@]}"}
  if [ "${mode:-unstaged}" = unstaged ]; then
    g "$worktree" ls-files --others --exclude-standard | awk '{print "?\t?\t" $0}'
  fi
}

cmd_diff() {
  set_range base
  g "$worktree" --literal-pathspecs diff --no-ext-diff --no-textconv --no-color ${RANGE[@]+"${RANGE[@]}"} -- ${rest[@]+"${rest[@]}"}
}

cmd_commits() {
  local b
  b=$(resolve_base "$worktree")
  g "$worktree" -c log.showSignature=false log --no-ext-diff --no-textconv --no-color -n 50 \
    --format='%h %ad %an  %s' --date=short "${b#*$'\t'}..HEAD" --
}

cmd_show() {
  [ "${#rest[@]}" -eq 1 ] || die "show needs one SHA"
  g "$worktree" show --format=fuller --patch --src-prefix=a/ --dst-prefix=b/ --no-ext-diff --no-textconv --no-color "${rest[0]}" --
}

# Changed paths of one worktree, one per line.
edited_paths() {
  local wt=$1 mb
  {
    g "$wt" status --porcelain=v1 -z --untracked-files=all | tr '\0' '\n' |
      awk 'length($0) > 3 && substr($0,3,1) == " " {print substr($0,4); next} {print}' |
      grep -v '^$' || true
    if [ "$committed" = 1 ] && mb=$(g "$wt" merge-base "$base_sha" HEAD 2>/dev/null); then
      g "$wt" diff --name-only "$mb" HEAD
    fi
  } | sort -u
}

cmd_overlap() {
  local b wt name
  b=$(resolve_base "$repo"); base_sha=${b#*$'\t'}
  printf 'path\tworktrees\n'
  while IFS= read -r wt; do
    [ -d "$wt" ] || continue
    name="$(branch_of "$wt")@$wt"
    edited_paths "$wt" | NOA_REPO_WT=$name awk '{print $0 "\t" ENVIRON["NOA_REPO_WT"]}'
  done < <(worktree_paths) |
    sort -t$'\t' -k1,1 |
    awk -F'\t' '{ if ($1 == p) { list = list "," $2; c++ } else { if (c > 1) print p "\t" list; p = $1; list = $2; c = 1 } }
                END { if (c > 1) print p "\t" list }'
}

git_has_merge_tree() {
  local v major minor
  v=$(git --version | awk '{print $3}'); major=${v%%.*}; minor=${v#*.}; minor=${minor%%.*}
  [ "$major" -gt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -ge 38 ]; }
}

# merge_check LABEL_A SHA_A LABEL_B SHA_B: merge B into A.
merge_check() {
  local out rc
  set +e; out=$(g "$repo" merge-tree --write-tree --name-only --no-messages -z "$2" "$4" | tr '\0' '\n'); rc=$?; set -e
  case $rc in
    0) printf '%s\t%s\tclean\t\n' "$3" "$1" ;;
    1) printf '%s\n' "$out" | tail -n +2 | grep -v '^$' | sort -u |
         while IFS= read -r p; do printf '%s\t%s\tconflict\t%s\n' "$3" "$1" "$p"; done ;;
    *) printf '%s\t%s\tunknown\t\n' "$3" "$1" ;;
  esac
}

cmd_conflicts() {
  git_has_merge_tree || die "conflict prediction needs git >= 2.38 ($(git --version))"
  local b base_name base_sha wt heads=() names=() i j h
  b=$(resolve_base "$repo"); base_name=${b%%$'\t'*}; base_sha=${b#*$'\t'}
  while IFS= read -r wt; do
    [ -d "$wt" ] || continue
    h=$(g "$wt" rev-parse HEAD 2>/dev/null) || continue
    heads+=("$h"); names+=("$(branch_of "$wt")@$wt")
  done < <(worktree_paths)
  printf 'target\tinto\tstatus\tpath\n'
  [ "${#heads[@]}" -gt 0 ] || return 0
  for i in "${!heads[@]}"; do
    [ "${heads[$i]}" = "$base_sha" ] && continue
    merge_check "$base_name" "$base_sha" "${names[$i]}" "${heads[$i]}"
  done
  if [ "$pairs" = 1 ]; then
    for i in "${!heads[@]}"; do
      for ((j = i + 1; j < ${#heads[@]}; j++)); do
        [ "${heads[$i]}" = "${heads[$j]}" ] && continue
        { [ "${heads[$i]}" = "$base_sha" ] || [ "${heads[$j]}" = "$base_sha" ]; } && continue
        merge_check "${names[$i]}" "${heads[$i]}" "${names[$j]}" "${heads[$j]}"
      done
    done
  fi
}

cmd_quote() {
  [ -n "$path" ] && [ -n "$lines" ] || die "quote needs --path and --lines"
  local from=${lines%-*} to=${lines#*-} m=${mode:-base} b="" snippet range header fence='```diff'
  case "$from$to" in *[!0-9]*|"") die "--lines must be A or A-B" ;; esac
  [ "$from" -le "$to" ] || die "--lines: start after end"
  set_range base
  if [ "$m" = base ]; then b=$(resolve_base "$worktree"); fi
  # Diff lines whose new-side line number lies in the range; deletions just
  # before such a line count too.
  snippet=$(g "$worktree" --literal-pathspecs diff --no-ext-diff --no-textconv --no-color ${RANGE[@]+"${RANGE[@]}"} -- "$path" |
    awk -v a="$from" -v z="$to" '
      /^@@ / { split($3, s, ","); n = substr(s[1], 2) + 0; inh = 1; next }
      !inh { next }
      /^\\/ { next }
      /^-/ { if (n >= a && n <= z + 1) print; next }
      /^\+/ { if (n >= a && n <= z) print; n++; next }
      { if (n >= a && n <= z) print; n++ }')
  if ! grep -q '^[-+]' <<<"$snippet"; then
    # Unchanged lines: quote the file itself, as the widget does for a
    # preview, under a plain fence.
    snippet=$(sed -n "${from},${to}p" "$worktree/$path") || die "cannot read $worktree/$path"
    [ -n "$snippet" ] || die "no lines $lines in $path"
    fence='```'; b=""
  fi
  if [ "$from" = "$to" ]; then range=" L$from"; else range=" L$from-L$to"; fi
  header="[$(branch_of "$worktree") / $path$range"
  if [ -n "$b" ]; then header="$header · 比較元 ${b%%$'\t'*} $(printf '%.7s' "${b#*$'\t'}")"; fi
  header="$header]"
  [ "$lead" = 1 ] && printf '%s\n' '以下の箇所を修正してください:'
  printf '%s\n%s\n%s\n```\n' "$header" "$fence" "$snippet"
}

[ $# -gt 0 ] || { usage >&2; exit 2; }
cmd=$1; shift
case $cmd in -h|--help|help) usage; exit 0 ;; esac
parse "$@"
base_sha=""
case $cmd in
  base) resolve_base "$worktree" ;;
  worktrees) cmd_worktrees ;;
  changes) cmd_changes ;;
  diff) cmd_diff ;;
  commits) cmd_commits ;;
  show) cmd_show ;;
  overlap) cmd_overlap ;;
  conflicts) cmd_conflicts ;;
  quote) cmd_quote ;;
  *) usage >&2; exit 2 ;;
esac
