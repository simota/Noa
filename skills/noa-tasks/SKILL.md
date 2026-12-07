---
name: noa-tasks
description: Read, create, take and report on a repository's tasks for coding agents: local tasks in <repo>/.noa/tasks/*.md and the repository's GitHub issues, listed together, the way the Noa Tasks widget shows them. Use when asked what tasks there are, to add or close a local task, to record a follow-up for later (タスクに積んで, あとでやることを残して), or when started on a task file (.noa/tasks/runs/<run>/task.md) that says to report to $NOA_RESULT. Not for writing to GitHub issues, and not for orchestrating workers (noa-orchestration does that).
---

# Tasks: local tasks and GitHub issues

A repository's tasks come from three sources shown together by the Noa Tasks
widget (`docs/specs/task-widget.md`) and readable without it:

| Source | Where | You may |
|---|---|---|
| Local task | `<repo>/.noa/tasks/t-<millis>.md`, one file per task | read, create, edit, close |
| GitHub issue | `origin` on GitHub via `gh` | read only |
| Code marker | `TODO:` / `FIXME:` / `#TODO(agent):` in tracked files | read only; remove when done |

`<repo>` is `git rev-parse --show-toplevel` of your checkout. In a linked
worktree, pass `--main` to store tasks in the main worktree so they outlive
the branch (`git worktree list --porcelain | awk '/^worktree /{print substr($0,10); exit}'`).
`<repo>/.noa/` is gitignored; never commit local tasks or move them into tracked files.

## Helper script (preferred for local tasks)

Run `scripts/noa-tasks.sh` directly (resolved relative to this `SKILL.md`, even
via symlink; do not read its source — run `--help` if needed). It enforces the
exact header parser, 1 MiB limit, atomic creation/close, CRLF handling, implicit
`state: open` insertion, body preservation, and error reporting for malformed
files:

```sh
tasks_sh="<skill-dir>/scripts/noa-tasks.sh"

# Create atomically (add --main from a linked worktree to write to the main checkout)
"$tasks_sh" create --main --title "Reflow loses cursor row" --labels "bug, grid" \
  --body "Details and done condition."

# Close atomically (inserts or updates state: closed in header only; keeps extra keys and body)
"$tasks_sh" close --main t-1700000000100

# List local tasks (TSV: id, state|error, labels, title|reason; reports malformed files)
"$tasks_sh" list --main
```

Also list open GitHub issues (read-only) and tracked code markers when asked for all tasks:

```sh
gh issue list --state open --limit 200 --json number,title,labels,url
git grep -n -I -E '(^|[^A-Za-z0-9_`])#?(TODO|FIXME)(\([^)]*\))?:' -- . \
  ':(exclude,glob)**/vendor/**' ':(exclude,glob)**/third_party/**' \
  ':(exclude,glob)**/third-party/**' ':(exclude,glob)**/node_modules/**'
```

If `gh` is unauthenticated or there is no GitHub remote, say so and continue
with local tasks; never run `gh auth login`. Read one issue with
`gh issue view N --json title,body,comments`. Present local tasks (`local t-…`),
issues (`#N`), and any malformed local task errors together; do not guess which
tasks the widget currently has an agent running on.

## Local task file format (manual fallback)

```text
---
title: Reflow loses the cursor row on a narrow resize
state: open
labels: bug, grid
---
Free Markdown body: what is wrong, where to look, what done means.
```

- Header is `key: value` lines between two `---` lines (not YAML: no quotes,
  lists, or nesting). `title` is required; `state` is `open` (default when
  absent) or `closed`; `labels` is comma-separated. Keep unknown header keys.
- File size limit is 1 MiB. Close only a task the human asked to close or one
  your task file names as done by you. When closing manually, update or insert
  `state: closed` inside the `---` header only (never touch the body, and do not
  assume `state: open` already exists) via temp file + `mv`.
- Manual atomic creation (temp file + `ln` to avoid clobbering same-second tasks
  or symlinks):

```sh
repo=$(git rev-parse --show-toplevel)
dir="$repo/.noa/tasks"
mkdir -p "$dir"
[ -f "$repo/.noa/.gitignore" ] || printf '*\n' > "$repo/.noa/.gitignore"
base="t-$(date +%s)000"   # milliseconds; date +%s%3N on GNU date
tmp="$dir/.$base.$$.tmp"
cat > "$tmp" <<'EOF'
---
title: …
state: open
labels: …
---
…
EOF
id=$base n=1
until ln "$tmp" "$dir/$id.md" 2>/dev/null; do
  [ -e "$dir/$id.md" ] || [ -L "$dir/$id.md" ] || { echo "cannot create $dir/$id.md" >&2; break; }
  n=$((n + 1)) id="$base-$n"
done
rm -f "$tmp"
```

## Started on a task by the widget

When launched with `<workdir>/.noa/tasks/runs/<run-id>/task.md` and `NOA_RESULT`:

1. Read the task file for the target (local ID or issue URL), instructions, and workdir.
2. Complete the work there; commit on that branch if instructed; never push, switch branches, or merge.
3. Write your report to `$NOA_RESULT` before finishing (changes, commits, checks run and outcomes, what remains). Use `Fixes #N` only when the issue is fully fixed.
4. Do not close the task (local or GitHub): moving it to 完了 is the human's decision after reading the report.
5. Record out-of-scope findings as new local tasks and cite their IDs in the report.

## Never

- Write to GitHub (`gh issue create/edit/close/comment`, labels, Projects).
- Edit a local task file another agent may be working from beyond `state`; add a new task instead.
- Delete a task file; close it instead.
