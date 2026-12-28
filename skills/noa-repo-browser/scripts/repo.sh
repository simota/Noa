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
  changes    [--worktree P] [--mode all|unstaged|staged|base] [--base REF]
                                             TSV: added, deleted, path (untracked: ?\t?\tpath).
  diff       [--worktree P] [--mode …] [--base REF] [-- PATH…]
  commits    [--worktree P] [--base REF]     Up to 50 commits in the worktree not in base.
  show       [--worktree P] SHA              One commit with its patch.
  overlap    [--uncommitted] [--base REF]    Files edited in two or more worktrees
                                             (同時編集): commits not in the base and
                                             uncommitted edits. --uncommitted leaves
                                             the commits out, as the widget's tag does.
                                             TSV: path, worktrees (comma).
  conflicts  [--heads] [--base REF]          Predicted merge conflicts (git >= 2.38) of
                                             each worktree with the base and with every
                                             other worktree, uncommitted and untracked
                                             files included; such a side is marked
                                             "+uncommitted". --heads: commits only.
                                             TSV: target, into, status, path.
  quote      --path F --lines A[-B] [--worktree P] [--mode …] [--base REF] [--no-lead]
                                             The widget's quote block for a review prompt.

Modes: all (default) = everything the worktree has that the base has not: its
commits, staged, unstaged and untracked changes. unstaged = working tree vs index
(plus untracked), staged = index vs HEAD, base = merge-base(base, HEAD)...HEAD
(commits only, as the widget's branch view).
USAGE
}

die() { printf 'repo.sh: %s\n' "$*" >&2; exit 1; }

repo=. worktree="" mode="" base_ref="" committed=1 heads_only=0 path="" lines="" lead=1 rest=()
g() { git --no-optional-locks -c diff.autoRefreshIndex=false -c core.quotePath=false -C "$1" "${@:2}"; }

parse() {
  while [ $# -gt 0 ]; do
    case $1 in
      --repo) repo=${2:?}; shift 2 ;;
      --worktree) worktree=${2:?}; shift 2 ;;
      --mode) mode=${2:?}; shift 2 ;;
      --base) base_ref=${2:?}; shift 2 ;;
      --uncommitted) committed=0; shift ;;
      --heads) heads_only=1; shift ;;
      --committed | --pairs) shift ;;          # the default now; kept for older callers
      --path) path=${2:?}; shift 2 ;;
      --lines) lines=${2:?}; shift 2 ;;
      --no-lead) lead=0; shift ;;
      --) shift; rest+=("$@"); break ;;
      -*) die "unknown option: $1" ;;
      *) rest+=("$1"); shift ;;
    esac
  done
  case ${mode:=all} in all|unstaged|staged|base) ;; *) die "--mode must be all, unstaged, staged or base" ;; esac
  g "$repo" rev-parse --git-dir >/dev/null 2>&1 || die "not a git repository: $repo"
  worktree=$(g "${worktree:-$repo}" rev-parse --show-toplevel) || die "not a worktree: $worktree"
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

# Sets RANGE to the `git diff` arguments of the chosen mode.
RANGE=()
set_range() {
  local b mb
  RANGE=()
  case $mode in
    unstaged) ;;
    staged) RANGE=(--cached) ;;
    all|base)
      b=$(resolve_base "$worktree")
      mb=$(g "$worktree" merge-base "${b#*$'\t'}" HEAD) || die "no merge base with ${b%%$'\t'*}"
      RANGE=("$mb"); [ "$mode" = all ] || RANGE+=(HEAD) ;;
  esac
}

# NUL-separated untracked files, for the modes that include them.
untracked() {
  case $mode in
    all|unstaged) g "$worktree" --literal-pathspecs ls-files --others --exclude-standard -z --full-name -- "$@" ;;
  esac
}

cmd_changes() {
  local f
  set_range
  g "$worktree" --literal-pathspecs diff --no-ext-diff --no-textconv --no-color --numstat ${RANGE[@]+"${RANGE[@]}"}
  while IFS= read -r -d '' f; do printf '?\t?\t%s\n' "$f"; done < <(untracked)
}

cmd_diff() {
  local f
  set_range
  g "$worktree" --literal-pathspecs diff --no-ext-diff --no-textconv --no-color ${RANGE[@]+"${RANGE[@]}"} -- ${rest[@]+"${rest[@]}"}
  while IFS= read -r -d '' f; do
    g "$worktree" diff --no-ext-diff --no-textconv --no-color --no-index -- /dev/null "$f" || [ $? -eq 1 ]
  done < <(untracked ${rest[@]+"${rest[@]}"})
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

# Changed paths of one worktree, one per line; a rename counts for both names.
edited_paths() {
  local wt=$1 mb
  {
    g "$wt" status --porcelain=v1 -z --untracked-files=all | tr '\0' '\n'
    if [ "$committed" = 1 ] && mb=$(g "$wt" merge-base "$base_sha" HEAD 2>/dev/null); then
      # The same records as status prints, so that one reader takes both.
      g "$wt" diff -z --no-renames --name-only "$mb" HEAD | tr '\0' '\n' | sed 's/^/M  /'
    fi
  } | awk 'from { print; from = 0; next } { print substr($0, 4); from = /^[RC]|^.[RC]/ }' | sort -u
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

# snapshot WT: a commit of the worktree as it is now, uncommitted and untracked
# files included, or HEAD when it is clean. Its objects go to the temporary store
# that cmd_conflicts exports; the worktree, its index and every ref stay as they are.
snapshot() {
  local wt=$1 head index
  head=$(g "$wt" rev-parse HEAD) || return 1
  if [ "$heads_only" = 1 ] || [ -z "$(g "$wt" status --porcelain | head -c 1)" ]; then printf '%s\n' "$head"; return; fi
  index=$(g "$wt" rev-parse --path-format=absolute --git-path index)
  (
    export GIT_INDEX_FILE="$store/index"
    rm -f "$GIT_INDEX_FILE"
    [ ! -f "$index" ] || cp "$index" "$GIT_INDEX_FILE"
    g "$wt" add -A -- ":/" 2>/dev/null || exit 1
    tree=$(g "$wt" write-tree) || exit 1
    GIT_AUTHOR_NAME=noa GIT_AUTHOR_EMAIL=noa GIT_COMMITTER_NAME=noa GIT_COMMITTER_EMAIL=noa \
      g "$wt" commit-tree -p "$head" -m snapshot "$tree"
  )
}

cmd_conflicts() {
  git_has_merge_tree || die "conflict prediction needs git >= 2.38 ($(git --version))"
  local b base_name wt shas=() names=() i j h name objects
  b=$(resolve_base "$repo"); base_name=${b%%$'\t'*}; base_sha=${b#*$'\t'}
  objects=$(g "$repo" rev-parse --path-format=absolute --git-path objects)
  store=$(mktemp -d); trap 'rm -rf "$store"' EXIT
  export GIT_OBJECT_DIRECTORY="$store" GIT_ALTERNATE_OBJECT_DIRECTORIES="$objects"
  while IFS= read -r wt; do
    [ -d "$wt" ] || continue
    name="$(branch_of "$wt")@$wt"
    g "$wt" rev-parse --verify --quiet HEAD >/dev/null || continue
    if ! h=$(snapshot "$wt"); then
      echo "repo.sh: the uncommitted changes of $wt could not be read; only its commits are compared" >&2
      h=$(g "$wt" rev-parse HEAD)
    fi
    [ "$h" != "$base_sha" ] || continue
    [ "$h" = "$(g "$wt" rev-parse HEAD)" ] || name="$name+uncommitted"
    shas+=("$h"); names+=("$name")
  done < <(worktree_paths)
  printf 'target\tinto\tstatus\tpath\n'
  [ "${#shas[@]}" -gt 0 ] || return 0
  for i in "${!shas[@]}"; do
    merge_check "$base_name" "$base_sha" "${names[$i]}" "${shas[$i]}"
  done
  for i in "${!shas[@]}"; do
    for ((j = i + 1; j < ${#shas[@]}; j++)); do
      [ "${shas[$i]}" = "${shas[$j]}" ] || merge_check "${names[$i]}" "${shas[$i]}" "${names[$j]}" "${shas[$j]}"
    done
  done
}

cmd_quote() {
  [ -n "$path" ] && [ -n "$lines" ] || die "quote needs --path and --lines"
  local from=${lines%-*} to=${lines#*-} b="" snippet range header fence='```diff'
  case "$from$to" in *[!0-9]*|"") die "--lines must be A or A-B" ;; esac
  [ "$from" -le "$to" ] || die "--lines: start after end"
  set_range
  case $mode in all|base) b=$(resolve_base "$worktree") ;; esac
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
base_sha="" store=""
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
