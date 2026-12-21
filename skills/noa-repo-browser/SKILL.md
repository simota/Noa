---
name: noa-repo-browser
description: Inspect a repository's worktrees the way the Noa Repo Browser widget does, from the shell — every worktree with its branch, uncommitted files, ahead/behind against the comparison base and the Noa pane working in it; changed files (unstaged, staged or against the base), diffs, commits not yet in the base, files edited in two worktrees at once (同時編集), predicted merge conflicts, and quoting changed lines into a fix prompt that is sent to an agent pane. Use when asked what changed where, to look at a worker's diff, whether parallel worktrees collide or will conflict, or to hand specific lines to an agent (差分を見て, 何が変わった, 同時編集, 競合しそう, コンフリクト予測, この行を直させて). Read-only on git. Not for merging or cleaning up worker branches (noa-orchestration), multi-agent code review (noa-review) or acceptance verification (noa-verify).
---

# Repo Browser from the shell

`docs/REPO_BROWSER.md` describes the widget. This skill gives the same facts
as text. Nothing here changes a worktree, the index or a ref: conflict
prediction uses `git merge-tree --write-tree`, which writes no ref.

## Helper script

Run `scripts/repo.sh` directly (path relative to this `SKILL.md`); do not read
its source, run `--help` instead. `--repo DIR` defaults to the current
directory; `--worktree P` picks one worktree (default: the current one).

```sh
r="<skill-dir>/scripts/repo.sh"
"$r" base                                  # comparison base: main, master, then origin/HEAD (--base REF overrides)
"$r" worktrees                             # path, branch, head, dirty, ahead, behind, panes
"$r" changes --worktree "$wt"              # unstaged + untracked (numstat); --mode staged|base
"$r" diff --worktree "$wt" -- src/x.rs     # default mode: base (merge-base...HEAD, committed only)
"$r" commits --worktree "$wt"              # up to 50 commits not in the base
"$r" show --worktree "$wt" <sha>
"$r" overlap                               # 同時編集: files with uncommitted edits in ≥2 worktrees
"$r" overlap --committed                   # …also counting commits not yet in the base
"$r" conflicts                             # each worktree HEAD merged into the base (git ≥ 2.38)
"$r" conflicts --pairs                     # …and every pair of worktree HEADs
"$r" quote --worktree "$wt" --path src/x.rs --lines 11-12
```

- `overlap` without `--committed` matches the widget's 同時編集 tag
  (uncommitted files only). Worktrees are named `branch@path`.
- `conflicts` statuses: `clean`, `conflict` (one line per conflicted path) or
  `unknown` (git could not tell). It predicts; it never merges or resolves.
- `worktrees` fills `panes` only inside Noa (`NOA_BIN` set and `+ctl ls`
  reachable); empty otherwise. Run it and every `+ctl` call outside your shell
  tool's sandbox from the first one (codex
  `sandbox_permissions: "require_escalated"`, agy `BypassSandbox: true`).

## Quote lines into a fix prompt

`quote` prints the widget's quote block: the lead line
`以下の箇所を修正してください:`, a header
`[<branch> / <path> L11-L12 · 比較元 <ref> <sha7>]` and the diff lines of
that range in a ```` ```diff ```` fence (the `比較元` part only in base mode).
Unchanged lines are quoted from the file in a plain fence. `--no-lead` drops
the lead line, for appending further quotes to one prompt.

Add the human's instruction after the quotes, then deliver it:

```sh
noa() { "$NOA_BIN" +ctl "$@"; }
d=$(mktemp -d)
{ "$r" quote --worktree "$wt" --path src/x.rs --lines 11-12
  "$r" quote --worktree "$wt" --path src/y.rs --lines 40 --no-lead
  printf '%s\n' "<what to change>" "Write your final report to the file named by \$NOA_RESULT."
} > "$d/fix.txt"
# To the agent already working in that worktree (pane from `worktrees`):
noa send "$pane" --enter - < "$d/fix.txt"          # add --any-pane only for a pane the human named
# Or a new agent in that worktree:
noa spawn --cwd "$wt" --label fix --tier standard --task-file "$d/fix.txt" \
  --settle 10 --stall 300 --timeout 80 -- claude
```

Follow noa-orchestration for `send` refusals, waits, approvals and cleanup.
Read the target pane (`noa read PANE`) before sending: never paste over a
draft the human is typing.

## Not available from the shell

Focusing a pane, opening an editor or shell tab (⌘E/⌘T) and the three-column
navigation are GUI-only: tell the human which pane or file to open instead.
