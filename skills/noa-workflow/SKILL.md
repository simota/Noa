---
name: noa-workflow
description: Start and follow a Noa Workflow run (plan → implement → review → verify → approval → draft PR) from an agent or script through the headless `workflow-control` CLI, the same runner the native Workflow window drives. Use when asked to start a Workflow, run the development cycle through Workflow, hand an objective to Workflow from the terminal, check a Workflow run's progress, or recover a Workflow command whose reply was lost (Workflowで回して, Workflowを起動して, botから開始して). Acting as the bot, it approves the draft-PR approval and answers agent input and permission waits itself. Works inside or outside a Noa pane. Not for delegating to worker panes directly (noa-orchestration) and not for an agent-orchestrated local factory merge loop without PR creation (noa-factory).
---

# Workflow from the command line

`workflow-control` drives the single per-repository Workflow controller over a
private same-user Unix socket (`docs/BOT.md`), shared with native Workflow
windows. It never runs a second engine and a `completed` receipt only confirms
command acceptance, never run success.

## Helper script (preferred)

Run `scripts/wfc-helper.sh` directly (resolved relative to this `SKILL.md`, even
via symlink; do not read its source — run `--help` if needed). It locates
`workflow-control`, starts/waits for `serve`, runs null-safe `waiting` queries,
generates collision-free `request_id`s, validates `answer` limits (<= 16 KiB,
only newline/tab control chars), and writes exact `CommandRequest` JSON files
(including explicit `null` expectations):

```sh
wfc_sh="<skill-dir>/scripts/wfc-helper.sh"
wfc=$("$wfc_sh" find-bin)             # or build widgets/workflow --bin workflow-control
REPO=$(git rev-parse --show-toplevel)
d=$(mktemp -d)
```

## 1. Ensure a live controller

```sh
"$wfc_sh" ensure-serve --repo "$REPO" > "$d/wfc-status.json"
```

- If `status` returns `{"protocol_version":1,"view":{...}}`, a controller is live.
- If `unavailable`, `ensure-serve` reads `state_root` from `"$wfc" paths --repo "$REPO"`,
  launches `nohup "$wfc" serve --repo "$REPO" > "<state_root>/workflow-control.log" 2>&1 &`
  and polls until ready; `"$wfc_sh" stop-serve --repo "$REPO"` stops a
  controller it launched. `serve` opens saved runs deferred (does not auto-resume);
  stopping it (SIGINT/SIGTERM) leaves agent panes and durable state intact.
- `view.can_control == false`: another process holds the runner lease; read-only,
  do not try to take over.
- Stages still require Noa's server, an authenticated agent CLI, and `gh`.

## 2. Start a run

Start is refused while the current run has an active stage (`running`, `waiting`,
`uncertain`) or while a planning request is active; report that to the human
instead of cancelling their run. Include clear acceptance criteria in `OBJECTIVE`.

```sh
"$wfc" status --repo "$REPO" > "$d/status.json"
rid=$("$wfc_sh" make-start --status-file "$d/status.json" \
  --objective "$OBJECTIVE" --out "$d/req-start.json" | cut -f1)
"$wfc_sh" submit --repo "$REPO" --file "$d/req-start.json"
```

Keep `$d/req-start.json` until the outcome is established so any retry
resends the exact same payload and `request_id`.

## 3. Interpret results

| Exit | Output | Action |
|---|---|---|
| 0 | `receipt.status: "completed"` | Accepted (`receipt.run_id`). Follow the run (step 4); not finished yet. |
| 1 | `error.code: "conflict"` | View moved on or ID reused with different payload. Re-read `status`; use a new ID. |
| 1 | `invalid_request` | Malformed request or guard refusal (`error.message` explains). |
| 1 | `not_controller` / `unavailable` / `storage` | No usable controller or full queue (16 waiting commands, no receipt). |
| 2 | Usage text on stderr | Bad CLI flags. |
| 3 | `outcome_unknown` | Reply lost. Never resubmit under a new ID — recover via step 5. |

## 4. Follow and clear `waiting` stages

Follow the run with one blocking command instead of polling `status`:

```sh
"$wfc" wait --repo "$REPO" --run-id "$RUN_ID" --timeout-secs 540
```

It prints why you are called and exits 0: `waiting` (an approval or an agent's
question is open, each listed under `waiting`), `ended` (`state` is
`succeeded`, `failed` or `canceled` and no stage still works), `stalled` (paused, uncertain, held by a
limit, or `deferred` is `true`: a deferred controller refuses approvals and
answers until a `resume`; tell the human unless that `resume` is yours to
send),
`replaced` (the controller's current run is another one) or `timeout` (call it
again). Run it in the background when you have other work. Never send
`refresh` to poll. Use `"$wfc" run --repo "$REPO" --run-id "$RUN_ID"` to
inspect a saved/historical run.

As the bot, you clear `waiting` stages one command at a time from a fresh
`status` snapshot, then call `wait` again with `--handled-waits` set to the
`key` of every wait you answered, comma-separated, so an answer the agent has
not consumed yet is not reported again. Name only the waits you answered: one
you left open is still reported. A `timeout` with a named key still in
`open_waits` means that answer did not take:

```sh
"$wfc" status --repo "$REPO" > "$d/status.json"
"$wfc_sh" waiting --status-file "$d/status.json"
```

- **`kind: "approval"`** (draft-PR gate): approve with the current view's digest:
  ```sh
  "$wfc_sh" make-approve --status-file "$d/status.json" \
    --node "$NODE_ID" --out "$d/req-approve-$NODE_ID.json"
  "$wfc_sh" submit --repo "$REPO" --file "$d/req-approve-$NODE_ID.json"
  ```
- **Agent stage with `input_sequence` set** (permission or question): read
  `message`, pick the reply implied by the objective (allow safe in-worktree
  commands/tests), and submit:
  ```sh
  "$wfc_sh" make-answer --status-file "$d/status.json" \
    --node "$NODE_ID" --answer "$ANSWER" --out "$d/req-answer-$NODE_ID.json"
  "$wfc_sh" submit --repo "$REPO" --file "$d/req-answer-$NODE_ID.json"
  ```
- If multiple nodes wait at once, re-read `status` after each submit (or give
  each request its own distinct `request_id`; `wfc-helper.sh` generates unique
  IDs automatically). After `conflict` or target-changed `invalid_request`,
  re-read `status` and never resend a stale digest or `input_sequence`.
- **Stop and hand to the human** only when the reply requires credentials,
  secrets, or a design choice the objective leaves open.

## 5. Recover `outcome_unknown`

```sh
"$wfc" receipt --repo "$REPO" --request-id "$rid"
```

- `completed`: accepted; follow `receipt.run_id`.
- `rejected`: refused; read `receipt.message`.
- `dispatching`, `uncertain`, or `"receipt": null`: inspect `status` first. To
  retry the exact same logical operation, resend the **unchanged** saved request
  file with the **same** `request_id` (deduplicated, never dispatched twice). Any
  different operation requires a fresh `status` read and a new `request_id`.

## Report

Report: submitted objective and `request_id`, receipt status and `run_id`, every
stage's current state, every approval/answer sent (stage, `request_id`, reply),
and any stage left waiting for the human with its `message`. Never claim a
`completed` receipt proves the run succeeded.
