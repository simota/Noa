---
name: noa-repo-browser
description: Inspect a repository's worktrees, diffs and predicted conflicts from the shell. Use when asked what changed where, to look at a worker's diff, whether parallel worktrees collide or will conflict, or to hand specific lines to an agent (差分を見て, 何が変わった, 同時編集, 競合しそう, コンフリクト予測, この行を直させて). Read-only on git. Not for merging or cleaning up worker branches (noa-orchestration), multi-agent code review (noa-review) or acceptance verification (noa-verify). As the Noa Repo Browser widget does, it lists every worktree with its branch, uncommitted files, ahead/behind and the Noa pane working in it; changed files, diffs and commits not yet in the base; files edited in two worktrees at once; predicted merge conflicts; and quotes changed lines into a fix prompt for an agent pane.
---

# Repo Browser from the shell

Run `scripts/repo.sh` directly (path relative to this `SKILL.md`); do not read
its source, run `--help` instead. All worktrees: `worktrees` (state and Noa
panes), `overlap` (同時編集: files edited in two or more) and `conflicts`
(predicted, with the base and between worktrees). One worktree: `changes`,
`diff`, `commits`, `show`, `quote`. None changes a worktree, its index or a ref.

All but `commits` cover commits the base lacks **and** uncommitted and untracked
changes; `--help` lists the options that narrow them. Say so when a conflict
rests on changes that are not committed yet.

Run `worktrees` and every `+ctl` call outside your shell tool's sandbox from
the first one (codex `sandbox_permissions: "require_escalated"`, agy
`BypassSandbox: true`).
Only a worker's post, the command in a `[noa-timeline …]` line, runs inside the
sandbox without asking: Noa queues it there.

To hand lines to an agent, write one or more `quote` blocks (`--no-lead` from
the second on), the human's instruction and "Write your final report to the
file named by $NOA_RESULT." to a file. Send it to the pane `worktrees` lists
for that worktree with `"$NOA_BIN" +ctl send PANE --enter - < FILE`, after
reading the pane: never paste over a draft the human is typing. Or spawn a new
agent there, as noa-orchestration says.

Focusing a pane and opening an editor or shell tab are for the human to do.
