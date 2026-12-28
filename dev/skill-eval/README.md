# Skill evaluation

Runs coding agents on the tasks in `tasks/` with different versions of `skills/`
and grades the outcome with automatic probes. The plan and its rules are in
[PLAN.md](PLAN.md); the results of the first use are in
[docs/reports/agent-skills-evaluation-2026-12-28.md](../../docs/reports/agent-skills-evaluation-2026-12-28.md).
Not part of `scripts/verify.sh`: every run calls a paid model.

Needs Linux, root (`unshare`), `claude` signed in for non-interactive use, `jq`,
`python3` and git 2.38 or later. Each run sees only its own workspace at
`/mnt/w`; `/home/user`, `/tmp` and root's `~/.claude` are hidden. An agent may run any
command inside it, so use a disposable machine.

```sh
mkdir -p cond && git archive 5a01a11 skills | tar -x -C cond && mv cond/skills cond/A   # the base
cp -r ../../skills cond/F                                                               # the candidate
export MODEL=... WORKFLOW_CONTROL=/path/to/workflow-control   # the latter: h1, h2, k1
ROUND=r1 ./drive.sh 1 "k1 k2 k3 k4 k5 k6" "A F C" "1 2 3"     # seed, tasks, conditions (C: no skill), repetitions
./grade_all.sh r1 && python3 summary.py r1                    # scores, medians, costs; the second argument names the base
./drive_sel.sh "$PWD/selection-2.jsonl" "A F" "1 2"           # which skill is called first: runs/sel-*/*/done
```

Use another `ROUND` for another model. `FORCE=1` names the skill in the prompt.

`h*` and `selection-1` were the held-out set of round 1, `k*` that of round 2 and
`selection-2` the last check of the descriptions; `d*` and `selection-dev` were for
development. All have been used: write new tasks before judging the next candidate.

All runs of the first use, one per line: `results-tasks.tsv` and `results-selection.tsv`.
