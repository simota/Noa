---
name: noa-scaffold
description: Check a repository's development setup the way the Noa Scaffold widget does, from the shell — the six setup areas (導入手順, 作業ルール, 依存の定義, 実行環境の指定, 検証の入口, CI の設定) found, missing or unreadable with file:line evidence; register the detected assets and record lifecycle decisions (trial, evaluating, adopted, reviewing, retired) in dev/scaffold/registry.json; run Noa's widget-registration checker; and file one local task to fill the gaps. Use when asked how ready a repo is for a newcomer or an agent, what setup is missing, or to record a decision about a runbook or checker (足場, セットアップ状況, 開発環境が整っているか, 何が足りない, 資産を登録, 採用を記録). Static: runs no project command. Not for listing or running tasks (noa-tasks), verifying behaviour (noa-verify) or reviewing code (noa-review).
---

# Scaffold from the shell

`docs/SCAFFOLD.md` describes the widget. The helper reproduces its overview
from the same recognised filenames, without following symlinks; it reads
files and never runs a build, test or installer.

## Helper script

Run `scripts/scaffold.sh` directly (path relative to this `SKILL.md`); do not
read its source, run `--help` instead. It needs `python3`. `--repo DIR`
defaults to the current git top level.

```sh
s="<skill-dir>/scripts/scaffold.sh"
"$s" overview                   # human-readable; --json for the structured result
"$s" registration               # Noa widget-registration checker (JSON), Noa-style repos only
"$s" register                   # preview unregistered assets; --yes writes them as candidate
"$s" decide --id ID --to trial --reason "…"                       # lifecycle decision
"$s" decide --id ID --to adopted --reason "…" --evidence review:rev-1790000000000
"$s" task-exists                # exit 0 + path if an open setup task already exists
"$s" task-body                  # body for the setup task
```

## Reading the overview

| State | Meaning |
|---|---|
| `found` (見つかりました) | A readable file or recognised entry point exists |
| `missing` (これから整える) | None of the checked paths exist; `next:` suggests a step |
| `unknown` (確認できません) | A relevant file is a symlink, empty, over 1 MiB, not UTF-8 or malformed JSON (`!` lines give the reason) |

Found means present, not installed, valid or passing. A custom script or a
documented standard command may already meet the need: read the project's
instructions before proposing a new convention. The counts describe an
inventory, not a quality score. Report the evidence paths with the state.

## Registry and decisions (only when the human asks)

- `register` adds every detected, unregistered asset as 候補 (candidate);
  show the preview to the human and pass `--yes` only after they agree.
- `decide` enforces the widget's transitions: candidate→trial|retired,
  trial→evaluating|retired, evaluating→adopted|trial|retired,
  adopted→reviewing|retired, reviewing→adopted|evaluating|retired. A reason is
  required; adopted needs at least one `--evidence KIND:REF` (KIND: verify,
  review, task, path, commit). Use a Verify/Review session id (`ver-…`,
  `rev-…`) or a commit sha the human points to; never invent evidence.
- Writes refuse a registry changed since it was read (re-run), never follow
  a symlink, and keep the canonical format, so the widget reads the result.
  The registry is a tracked file: leave committing it to the human's request.
- Linking sessions to assets (`observations.jsonl`) is widget-only; record
  the session as decision evidence instead.

## Widget registration check

`registration` runs `scripts/check-widget-registration.py --json` from the
repo when it declares widgets (Noa itself). Exit 0 = consistent, 1 =
findings (`findings[]` with widget, target, rule and evidence), 2 = could not
tell. Each finding's done condition is that the checker no longer reports it.

## Setup task

When areas are missing or unknown and the human wants a task for it:

```sh
"$s" task-exists && echo "already filed"            # do not create a duplicate
t="<noa-tasks-skill-dir>/scripts/noa-tasks.sh"        # sibling skill noa-tasks
"$s" task-body | "$t" create --title "[足場] 開発環境の導入を整える" \
  --labels "scaffold, setup" --body-file -
```

The task lands in `.noa/tasks/` (gitignored) and shows in the Tasks widget;
run it with noa-tasks. Use `--main` on `create` from a linked worktree.

## GUI-only

Tabs, filters, the 整合 score, opening the created task in Tasks and the
30-second rescan. Re-run `overview` instead of watching.
