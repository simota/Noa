# Evaluate a harness change

1. Fix the task list, starting revisions and acceptance checks before changing
   the harness. Include tasks that used to pass easily to catch regressions.
   Split the list into a development set for iteration and a held-out set used
   only to decide adoption.
2. Use a dedicated evaluation worktree for each harness version and task set.
   Each worktree has its own Workflow state root. Confirm it with
   `workflow-control paths --repo /absolute/eval-worktree` and keep unrelated
   runs out so the metrics contain only the intended evaluation runs. Use a
   fresh evaluation worktree for another iteration so old runs do not carry over.
3. Run the same development tasks with the baseline and candidate harnesses.
   Change one skill, prompt or definition at a time. Keep the task inputs,
   model, effort, checks and retry policy fixed. Freeze the candidate before
   running both harnesses on the held-out set.
4. Save and compare the reports for each task set.

   ```sh
   workflow-control metrics --repo /absolute/baseline --json > BEFORE.json
   workflow-control metrics --repo /absolute/candidate --compare BEFORE.json
   workflow-control metrics --repo /absolute/candidate --compare BEFORE.json --json > comparison.json
   ```

5. Confirm the intended tasks ran on both sides and inspect skipped or missing
   measurements. Decide on the held-out results by quality first: prefer
   higher first-pass yield and less rework. Then consider median lead time
   and approval wait. Inspect per-task results for regressions masked by the
   summary.
6. Record the decision and retain the reports. For each rejected candidate,
   capture the change, the reason for rejection and the premise behind the
   decision (task mix, model and acceptance criteria). Re-evaluate it when
   that premise changes.
