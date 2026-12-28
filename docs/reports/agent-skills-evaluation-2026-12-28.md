# Agent skills: repairs and evaluation (2026-12-28)

Base: `skills/` at 5a01a11 (v0.9.53), called A below. Tested on Ubuntu 24.04 with
Claude Code 2.1.358 and jq 1.6, 1.7, 1.7.1 and 1.8.1. The plan was written before
the first candidate: [PLAN.md](../../dev/skill-eval/PLAN.md). To run it again:
[dev/skill-eval](../../dev/skill-eval/README.md), which also holds every single result.

## Outcome

| Goal | Result |
|---|---|
| T1: every helper-script scenario works on jq 1.6 to 1.8.1, at the sizes the skills allow | Met. New tests: 11 of 12 failed on A (the twelfth guards a rule A already keeps), all pass now; `test_noa_factory_skill.py`: 20 of 35 failed before jq 1.8, all pass now |
| T2: agents do measurably better on held-out tasks (score +10, or cost at most 0.75 of A's) | **Not met**, twice: both score 100 on all twelve tasks, cost 0.94 and 0.95 of A's |

The changes are kept as repairs of proven defects, not as an improvement of what
a strong agent achieves: it noticed the failures and worked around them.

## What was wrong and what changed

| Skill | Defect | Repair |
|---|---|---|
| noa-factory, noa-workflow | `make-definition` failed on jq before 1.8 (`a * b as $x`), so `factory.sh init` did too | Parentheses |
| noa-review, noa-verify | `init` failed on jq 1.6 (`$label` is a keyword there), and the message hid the cause | Another name; the exit trap no longer depends on a local variable |
| noa-review, noa-verify, noa-competition, noa-discussion | Large sessions ended in "Argument list too long" (Linux: 128 KiB in one argument) | Large values reach jq through files |
| noa-discussion | A failed `apply` left `state.json` empty | The old state stays unless the new one is a complete object |
| noa-discussion | `task` cut a Japanese title inside a character with GNU `cut`: the task file was not UTF-8 | Cut by characters |
| noa-repo-browser | `diff` showed nothing for uncommitted work, `conflicts` called it clean, `overlap` missed a file committed in one worktree and edited in another, Japanese paths came out as octal escapes | The defaults cover commits, staged, unstaged and untracked work; `--mode base`, `overlap --uncommitted` and `conflicts --heads` narrow them |
| noa-scaffold | `task-exists` did not see the main worktree's task from a linked one | It looks in both |

`scripts/tests/test_skill_scripts.py` covers all of it, partly with random edits
checked against real merges. The body of noa-repo-browser went from 3.5 KB to 1.3 KB: full, cut and
missing body scored the same in 36 runs, so the smaller one stays; the missing
one was only a control, because sending a quote to a live pane was not tested.

## Results

Median score of 3 runs and median cost of each candidate relative to A (C: no skill).
Every run of A and the candidates scored 100 without a critical violation.

| Round 1 | A | B | C | cost B/A | Round 2 | A | F | C | cost F/A |
|---|---|---|---|---|---|---|---|---|---|
| h1 factory | 100 | 100 | 100 | 0.86 | k1 factory | 100 | 100 | 100 | 1.08 |
| h2 workflow | 100 | 100 | 100 | 0.99 | k2 review | 100 | 100 | 86 | 0.69 |
| h3 review | 100 | 100 | 90 | 0.78 | k3 verify | 100 | 100 | 70 | 0.99 |
| h4 discussion | 100 | 100 | 93 | 0.98 | k4 discussion | 100 | 100 | 100, one critical | 0.87 |
| h5 repo browser | 100 | 100 | 100 | 1.01 | k5 repo browser | 100 | 100 | 100 | 0.89 |
| h6 scaffold | 100 | 100 | 100 | 1.02 | k6 competition | 100 | 100 | 100 | 1.21 |

In k2 all three runs of A met "Argument list too long" and none of F. In k6 the
skill was loaded in 1 of 6 runs, so its ratio says nothing about it. The final files
were run once more on all twelve tasks (h5 and k5 three times): 100 each, no violation.

A smaller model on k1-k6, 3 runs each, A against the final files (reported, not used for the decision):

| | A | final | cost |
|---|---|---|---|
| End to end (it loaded no skill in 36 runs, so the difference is chance) | 88.7 | 86.3 | 1.00 |
| Skill named in the prompt | 95.7 | 100 | 0.94 |

With the skill named, k2 (a large review) scored 86, 86 and 0 with A, whose script stopped in every run, and 100 three times with the final files at 0.61 of the cost.

## Tried and dropped

- `repo.sh survey` (everything as one JSON object) and `noa-review state --brief`: used by the agents, but 3 % and 7 % cheaper only.
- Shorter descriptions (listing −32 %). The main model chose as well as with A (102 against 101 of 102, then 72 of 72 for both) and a smaller one better
  (54 against 42 of 102, 35 against 29 of 72), but single skills lost, and with those restored less than the registered 25 % was left. Four texts also
  contained `: `, which a strict YAML parser refuses; a test now guards that.

## Limits

- Not tested: live panes (`+ctl`), Codex and agy, macOS (bash 3.2, BSD tools), and running tasks for noa-web-preview, noa-widgets, noa-widget-creator, noa-agent-usage, noa-orchestration and noa-tasks beyond which skill is chosen.
- The author of `selection-1` had seen drafts of the shorter descriptions by accident; the author of `k*` had seen file names that hint at the topics and was asked for large sessions. The reviser graded nothing by hand, but was not blind to the plan.
- `scripts/verify.sh` fails here on tests that fail on the base too: no IPv6, root user, no MP4 encoder, no `desktop-file-validate`.
- The smaller model rarely loads a skill on its own (about 41 % of the prompts, 0 of 36 tasks); that is not solved.
- The tasks no longer separate the versions for a strong model. The next round needs tasks on which A fails.
- `scripts/verify.sh` runs the two test files of the helper scripts since this change; before, 20 failing tests went unseen. They have not run on macOS yet.

To undo: revert the commits that name the skills, this report and `scripts/verify.sh`; installed copies follow with `noa +skills update` of a Noa built from it.
