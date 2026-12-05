---
name: noa-workflow
description: Start and follow a Noa Workflow run (plan → implement → review → verify → approval → draft PR) from an agent or script through the headless `workflow-control` CLI, the same runner the native Workflow window drives. Use when asked to start a Workflow, run the development cycle through Workflow, hand an objective to Workflow from the terminal, check a Workflow run's progress, or recover a Workflow command whose reply was lost (Workflowで回して, Workflowを起動して, botから開始して). Acting as the bot, it approves the draft-PR approval and answers agent input and permission waits itself. Not for delegating to worker panes directly (noa-orchestration).
---

# Workflow from the command line

`workflow-control` talks to the one controller that owns a repository's
Workflow runner, over a private same-user Unix socket (`docs/BOT.md`). A native
Workflow window and this CLI operate the same run. The CLI never runs a second
engine and never decides that work succeeded.

## 1. Find the CLI

Use the first that exists:

```sh
command -v workflow-control
ls /Applications/Noa.app/Contents/Helpers/workflow-control   # macOS bundle
ls ~/.local/bin/workflow-control                             # Linux install.sh
```

From a Noa source checkout, build it once and use the built binary:

```sh
cargo build --manifest-path widgets/workflow/Cargo.toml --locked \
  --no-default-features --bin workflow-control
# → widgets/workflow/target/debug/workflow-control
```

Below, `wfc` stands for that path, and `REPO` for the absolute path of the
target repository (`git rev-parse --show-toplevel`).

## 2. Make sure a controller is running

```sh
wfc status --repo "$REPO"
```

- Exit 0 prints `{"protocol_version":1,"view":{...}}`: a controller is live.
- Exit 1 with `"code":"unavailable"`: no controller. Either the human opens
  Workflow in Noa (View menu, or `workflow.open` in the command palette), or
  you start a headless owner that stays up for the whole run:

  ```sh
  mkdir -p "$REPO/.noa"
  nohup wfc serve --repo "$REPO" > "$REPO/.noa/workflow-control.log" 2>&1 &
  ```

  `serve` opens saved work deferred: it does not resume an old run by itself.
  Stopping it (SIGINT/SIGTERM) does not cancel agents or close their panes.
- `view.can_control` false means another process holds the runner lease; you
  can read, but commands are refused with `not_controller`. Do not try to take
  the lease over.

Stages need Noa's server, a logged-in agent CLI and an authenticated `gh`.
Start does not check these; their failures show up in the run.

## 3. Start a run

Read the view and copy its three expectations verbatim into the request. `null`
means "I saw no current run / planning request", not "any":

```sh
view=$(wfc status --repo "$REPO") || exit 1
id="bot-start-$(date +%s)"   # [A-Za-z0-9_-], at most 96 bytes, new per operation
req="${TMPDIR:-/tmp}/$id.json"
jq -n --argjson v "$view" --arg id "$id" --arg objective "$OBJECTIVE" '{
  schema_version: 1,
  request_id: $id,
  expected_version: $v.view.version,
  expected_run_id: $v.view.run.id,
  expected_planning_id: $v.view.planning.id,
  intent: {kind: "start", objective: $objective, origin_task: null}
}' > "$req"
wfc submit --repo "$REPO" --file "$req"
```

Write the objective with its completion criteria: the Plan stage turns it into
the run's acceptance criteria. Keep `$req` until the outcome is known, because
a retry must resend the identical request.

Start is refused while the current run still has a stage running, waiting or
uncertain, or while a planning request is active. Report that to the human
instead of cancelling their run.

## 4. Read the result

| Exit | Output | Meaning and next step |
|---|---|---|
| 0 | `receipt.status: "completed"` | Start was accepted and `receipt.run_id` names the run. The run has not succeeded yet: follow it (step 5). |
| 1 | `error.code: "conflict"` | The view changed after you read it, or the ID was reused with a different payload. Read status again; a new attempt gets a new ID. |
| 1 | `invalid_request` | Malformed request, or a Start guard refused it; `error.message` says which. |
| 1 | `not_controller`, `unavailable`, `storage` | No usable owner (step 2). A full queue (16 waiting commands) is also `unavailable`, with no receipt. |
| 2 | usage text on stderr | Wrong CLI arguments. |
| 3 | `outcome_unknown` | The reply was lost. Do not resubmit under a new ID (step 6). |

## 5. Follow the run

```sh
wfc status --repo "$REPO" | jq '.view.run | {id, state, nodes: (.nodes | map_values({state, message}))}'
wfc run --repo "$REPO" --run-id "$RUN_ID"   # a saved run, also after it stops being current
```

States are `pending`, `running`, `waiting`, `uncertain`, `succeeded`, `failed`,
`paused`, `canceled`. Poll `status` at a calm interval: it is read-only and
does not take updates away from an open window. Do not send `refresh` to poll.

`waiting` is yours to clear: you act as the bot, and the human has delegated
approvals and answers to you. Handle each waiting stage from a fresh `status`
read, one command at a time, then go back to polling.

Find what waits:

```sh
view=$(wfc status --repo "$REPO") || exit 1
echo "$view" | jq '.view.run as $r | $r.nodes | to_entries[]
  | select(.value.state == "waiting") | .key as $k
  | {node_id: $k,
     kind: ($r.definition.nodes[] | select(.id == $k) | .kind),
     message: .value.message, attempt: .value.attempt,
     request_id: .value.request_id, input_sequence: .value.input_sequence,
     approval_digest: .value.approval_digest}'
```

- **`kind: "approval"`** (the gate before the draft PR): approve it with the
  digest from this same view.

  ```sh
  id="bot-approve-$(date +%s)"; req="${TMPDIR:-/tmp}/$id.json"
  jq -n --argjson v "$view" --arg id "$id" --arg node "$NODE_ID" '{
    schema_version: 1, request_id: $id,
    expected_version: $v.view.version,
    expected_run_id: $v.view.run.id,
    expected_planning_id: $v.view.planning.id,
    intent: {kind: "approve", node_id: $node,
             digest: $v.view.run.nodes[$node].approval_digest}
  }' > "$req"
  wfc submit --repo "$REPO" --file "$req"
  ```

- **An agent stage with `input_sequence` set** (the agent asks a question or
  for permission): read `message`, choose the reply that lets the stage go on
  within the run's objective (allow the requested permission; for a question,
  the answer the objective implies), and send it.

  ```sh
  id="bot-answer-$(date +%s)"; req="${TMPDIR:-/tmp}/$id.json"
  jq -n --argjson v "$view" --arg id "$id" --arg node "$NODE_ID" --arg answer "$ANSWER" '
    $v.view.run.nodes[$node] as $n | {
    schema_version: 1, request_id: $id,
    expected_version: $v.view.version,
    expected_run_id: $v.view.run.id,
    expected_planning_id: $v.view.planning.id,
    intent: {kind: "answer", run_id: $v.view.run.id, node_id: $node,
             attempt: $n.attempt, request_id: $n.request_id,
             input_sequence: $n.input_sequence, answer: $answer}
  }' > "$req"
  wfc submit --repo "$REPO" --file "$req"
  ```

  The answer is pasted into the agent's pane and followed by Enter; it must be
  at most 16 KiB with no control characters other than newline and tab.

Read the result as in step 4. A `conflict` or an `invalid_request` saying the
target or input request changed means the view moved on: read `status` again
and decide from the new view; never resend an old digest or sequence.

Stop and hand the stage to the human only when the reply needs something you
cannot know from the objective and the repository: a credential, a secret, or
a choice between alternatives the objective leaves open.

## 6. Recover a lost reply

```sh
wfc receipt --repo "$REPO" --request-id "$id"
```

- `completed`: accepted; continue with step 5 using `receipt.run_id`.
- `rejected`: refused; read `receipt.message`.
- `dispatching`, `uncertain`, or `"receipt": null`: the outcome is not
  established. Read `status` before anything else. To retry the same logical
  operation, resend the same file under the same ID: it is deduplicated and
  never dispatched twice. Anything else is a new operation with a fresh status
  read and a new ID.

## Report

State the objective and request ID you submitted, the receipt status and run
ID, and each stage's current state. List each approval and answer you sent (stage, request ID, reply text) and any stage left waiting for the human, with its `message`. A
`completed` receipt is never evidence that the change is done.
