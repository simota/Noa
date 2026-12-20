---
name: noa-tasks
description: Read, create, edit, close, reopen and run a repository's tasks for coding agents, as the Noa Tasks widget does: local tasks in <repo>/.noa/tasks/*.md and the repository's GitHub issues, listed together; start an agent on a task in its own worktree (the widget's 実行), hand a task to Workflow (Workflow で進める), feed factory tasks through tasks-intake, and break a goal into several tasks. Use when asked what tasks there are, to add, edit, close or reopen a local task, to record a follow-up for later (タスクに積んで, あとでやることを残して), to run an agent on a task (このタスクを実行して), to hand a task to Workflow, or when started on a task file (.noa/tasks/runs/<run>/task.md) that says to report to $NOA_RESULT. Not for writing to GitHub issues, and not for general fan-out of other work (noa-orchestration does that).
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

# Reopen (state: open, header only, same atomicity as close)
"$tasks_sh" reopen --main t-1700000000100

# Edit title, labels and/or body; unknown header keys and line endings are kept,
# and the body bytes are kept unless --body-file is given (--labels "" drops them)
"$tasks_sh" edit --main t-1700000000100 --title "New title" --labels "bug" --body-file new-body.md

# List local tasks (TSV: id, state|error, labels, title|reason; reports malformed files)
"$tasks_sh" list --main
```

Also list GitHub issues (read-only) and tracked code markers when asked for all
tasks. The widget lists the 200 newest open issues and the 30 most recently
updated closed ones (so a just-closed issue shows as done):

```sh
gh issue list --state open --limit 200 --json number,title,state,labels,updatedAt,url
gh issue list --state closed --limit 30 --search sort:updated-desc --json number,title,state,labels,closedAt,url
git grep -n -I -E '(^|[^A-Za-z0-9_`])#?(TODO|FIXME)(\([^)]*\))?:' -- . \
  ':(exclude,glob)**/vendor/**' ':(exclude,glob)**/third_party/**' \
  ':(exclude,glob)**/third-party/**' ':(exclude,glob)**/node_modules/**'
```

If `gh` is unauthenticated or there is no GitHub remote, say so and continue
with local tasks; never run `gh auth login`. Read one issue with
`gh issue view N --json title,body,comments`; `gh issue view N --web` opens it
for the human (the widget's `O`). Present local tasks (`local t-…`),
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

## Run an agent on a task (the widget's 実行)

`start` (needs `python3`; run it in a Noa pane) does what the widget's 実行
does, and the widget shows the run as its own (実行中 → 確認待ち):

```sh
"$tasks_sh" start --main t-1700000000100 --agent claude --tier standard   # or '#42' for an issue
```

1. Refuses a task file that does not parse, a task the Tasks workspace marks
   done or canceled, and a task whose last run is still live (its pane
   `task:<run-id>` is open and its agent neither finished nor in error, or it
   started under 90 s ago). Workspace prerequisites are only warned about:
   check them (`props`) before going on. Code markers are not taken: create a
   local task from the marker and start that.
2. Creates the worktree `git worktree add -b task-<run-id> <main>-wt/task-<run-id> HEAD`
   (`--here` works in the checkout instead), with `GIT_*` variables unset;
   makes and verifies the `.noa/tasks/` gitignore; writes the widget's brief
   to `<workdir>/.noa/tasks/runs/<run-id>/task.md`; logs `RunStarted` to the
   widget's `runs.jsonl` and the start commit (`ChangeBase`) to its
   `links.jsonl`, under the widget's own locks.
3. Spawns the agent as your worker: `+ctl spawn --cwd <workdir> --label task:<run-id>
   --env NOA_RESULT=<…/result.md> --env NOA_TASKS_PROMPT=<prompt> --task <prompt>
   --timeout 1 [--tier T] -- <agent>`: Noa types the prompt only once the agent
   shows its input box, and the script returns without waiting for the turn.
   `RunClosed` is logged only when no pane was made. Prints one JSON line: `run`,
   `workdir`, `branch`, `base`, `task_file`, `result`, `label`, `paneId`, `sent`
   (and `screen` when nothing was typed: a trust or login prompt for the human,
   or an agent that did not get ready; once resolved, deliver `prompt` with
   `noa send PANE --new-run --enter`). A pane is always reported, never dropped.
4. Follow it as any worker (noa-orchestration): `noa wait PANE --settle 10
   --stall 300 --timeout 100`, then `noa result PANE`. Never close the task
   yourself; tell the human the report is ready. The worktree stays for review:
   `git log -p HEAD..task-<run-id>`. Once you have read the report and no other
   worker of yours is open, `noa close --children` closes the pane and the board.

`--no-spawn` does steps 1–2 and prints the `spawn` argv instead, for a run
outside Noa or with a different launcher. The run is still logged, so start
the agent promptly. Unlike the widget, the pane sits on your board, not the
widget's; the widget finds it by its label.

To review or verify what a run produced (the widget's この版をレビュー /
この版を検証), use the noa-review or noa-verify skill with base = the run's
`base` commit and revision = the head of its branch.

## Hand a task to Workflow (Workflow で進める)

```sh
h=$("$tasks_sh" handoff --main t-1700000000100)     # or '#42'; --out FILE to choose the path
"$wfc" start --repo "$REPO" --request "$d/req-start.json" --task-origin "$h"
```

`handoff` writes the widget's handoff JSON (mode 0600, never overwritten) to
`<data>/noa/tasks/<repo-key>/workflow-handoffs/`: `{schema_version: 1, repo,
task: "t-…"|"#N", task_key: "{\"local\":\"t-…\"}"|"{\"github\":{…}}", title,
objective: "# <title>\n\n<body>"}` (title ≤ 4 KiB, objective ≤ 64 KiB).
`$wfc`, a live controller (`ensure-serve`) and `$d` come from the noa-workflow
skill. Unlike the widget's button, `workflow-control start` starts the run at
once: follow it with that skill. Rerun the same command with the same
`--request` file after a lost reply. Workflow links its results back to the
task (the widget's 関連成果).

## Factory intake (`tasks-intake`)

`tasks-intake` starts ready local tasks labelled exactly `factory` as Workflow
runs, at most one per call and `N` per local day. It is not in the app bundle:

```sh
cargo build --manifest-path widgets/tasks/Cargo.toml --bin tasks-intake
intake=widgets/tasks/target/debug/tasks-intake
"$intake" run --repo "$REPO" --workflow-control "$wfc" --max-per-day 3 [--max-effort high]
"$intake" list --repo "$REPO"
```

`run` prints one JSON object: `queue`, `recovered`, `started` (an entry or
null), `budget` (`day`, `used`, `max`) and `reason`/`detail` when nothing
started; `list` prints `{"entries": […]}`. Exit 0 success, 1 failure, 2 bad
arguments. Rerun `run` after a lost reply: it settles the recorded request
first. Details: `docs/TASKS.md` (Start factory tasks without the window).

## Break a goal into tasks (Noaに計画を依頼)

Draft 1–64 steps yourself (read README/AGENTS and the open tasks first), then
create one local task per step with `create`, in dependency order, each with a
body that says what done means and a `Blocked by: t-…` line naming the steps it
waits for. Report the IDs. The widget's personal properties (work state,
priority, project, due date, prerequisites, comments) live in its
`workspace.json`, which only the widget writes; read a task's entry, and its
runs, with:

```sh
"$tasks_sh" props --main t-1700000000100      # {"task":…, "meta": {workflow, priority, blocked_by, …}|null, "runs": […]}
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
- Edit a local task's title, labels or body unless the human asked for that
  edit, and never edit one another agent may be working from (a live run on it,
  or your own task file): add a new task instead.
- Write the widget's `workspace.json`, or any of its files beyond what
  `start` and `handoff` append.
- Delete a task file; close it instead.
