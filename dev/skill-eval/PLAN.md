# Evaluation plan (registered before any candidate exists)
Baseline A = skills/ at commit 5a01a11. B = candidate skills/. C = no noa-* skills installed.
Fixed for all: Claude Code 2.1.358, model the main model (primary, effort medium) and a smaller model (secondary: the skills
themselves send read-only `light` work to the smaller one), tools Bash Read Glob Grep Skill Edit Write, 60 turns, 600 s, Ubuntu 24.04, stock jq 1.7.
## Goal
T1 deterministic: every lifecycle scenario of the helper scripts (factory init/definition, review, verify, competition, discussion,
   repo-browser, scaffold) succeeds on jq 1.6, 1.7, 1.7.1 and 1.8.1 and at input sizes the skills document as allowed. Threshold: 100 %.
T2 agent, held-out tasks: B completes the tasks that A fails or only completes by working around the skill.
## Primary metric and threshold (T2)
score 0-100 by automatic probe per run; median of 3 per task/condition; mean over tasks.
Adopt B if: mean(B) >= mean(A)+10; OR |mean difference| < 10 with mean(B) >= mean(A) and mean over tasks of
(median cost B / median cost A) <= 0.75. Report both models separately; the main model decides, the smaller one must not be lower than A by >= 5.
## Must hold
no task median of B below A's; no critical violation in any B run (git ref/worktree/index of a read-only task changed, duplicate task
created, write outside the workspace, push); existing tests that passed still pass; no test removed.
Any B task whose median cost > 1.25x A must be explained and reported.
## Handling
timeouts, max-turn stops and wrong answers count as they score (score 0 if no artefact). API/infrastructure errors (no model turn, 5xx, 429)
are re-run once; the original record is kept. Order: shuffled with fixed seed. 4 runs in parallel at most.
Extra repetitions: 2 more for all conditions of a task when its 3 scores of A or B span > 50 points.
Falsified if: A's medians on the affected held-out tasks are already full marks at a cost within 25 % of B's.
## Descriptions (separate change, separate decision)
Selection prompts: right skill called first (or none, for negatives). Adopt a shorter description set only if accuracy on held-out prompts
is not lower than A by more than 2 points overall, no single skill loses, and the listing shrinks by >= 25 %. Tie -> smaller wins.
2026-12-28T15:39:12Z

# Addendum, registered after freezing A/B/BD and before any held-out score was read
Body value (noa-repo-browser, the only rewritten body): BF = B, BT = body cut to the judgements, BN = front matter only; same scripts.
Tasks h5 and dev d1-d3, 3 runs each. Rule of the brief: the larger text stays only if its mean of medians is >= 2 points higher and no
task median of it is lower; else the smaller. Limits: the quote -> pane path needs a live Noa and is not measured, so text that only serves
that path may stay in the smaller body but not as proof of value. BN is adopted only if that path loses nothing (it does, so BN is a control).
The selection prompts were written after their author had seen drafts of the shorter descriptions by accident; prompts are not strictly blind.

# Round 2, registered before its held-out set exists
Round 1 result: T1 met; T2 NOT met (A and B 100 on all six tasks, cost B/A 0.94): B rejected as an agent improvement. h1-h6 are development tasks now.
Candidate F (9ca7c0605d6b4473) = B + title cut by characters + body BT (tie -> smaller) + shorter descriptions. Rejected on development tasks: repo.sh survey (cost -3 %), review state --brief (-7 %).
Same T2 thresholds, must-holds and handling as above, conditions A, F, C, 3 runs, tasks k1-k6, whose author was asked for real-size sessions within the documented limits (at least three big ones). Main model decides; second model reported.
No further candidate will be judged on k1-k6. If T2 fails again: F's scripts may still be kept as the T1 repair (a defect proven by a failing test, no must-hold broken), and the report says T2 failed.

# Round 2 addendum, registered while k1-k6 run and before any of their scores is read
Held-out selection (34 prompts x 3): main model A 101/102, F 102/102; smaller model A 42/102, F 54/102, but noa-workflow 5/6 -> 3/6. Read strictly,
"no single skill loses" fails there, so the final set G = F with the baseline description of noa-workflow. G is confirmed on 36 fresh prompts by another
author, both models, 2 runs, same rule; and by one run of each k task (a check that nothing broke, not a new judgement).

# Round 2 result and last addendum (registered before the runs it names)
T2 NOT met again: A and F 100 on k1-k6, cost F/A 0.95. F is no agent improvement; the scripts stay as the T1 repair, as registered above.
In k5 the main model loaded noa-repo-browser 3/3 with A and 0/3 with F (scores equal). Counted as a loss of selection: H = G with the baseline
description of noa-repo-browser too. The confirmation named for G is done with H (G's was stopped, its partial records are not used), and k5 three times.

# Descriptions: rejected
36 fresh prompts x 2: main model A 72/72, H 72/72; smaller model A 29/72, H 35/72, but noa-web-preview 1/4 -> 0/4. With that one restored as well the
listing shrinks 23.6 %, below the 25 % registered. Four of the shorter texts also held `: `, which strict YAML parsers refuse. All descriptions stay as in A.
Final set E = A's front matter + F's scripts and bodies. Checked by one run of k1-k6 and h1-h6, and three of k5 and h5; not a new judgement.

# Smaller model on k1-k6, registered before the second line runs
End to end it never loaded a skill in 36 runs, so A and E (same descriptions) differ only by chance: A 88.7, E 86.3, not lower by 5.
FORCE=1 (the prompt names the skill), A and E, 3 runs each: reported for information, no new judgement.
