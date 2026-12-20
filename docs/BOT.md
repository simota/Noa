# Bot integration: shared Workflow controller

This is the first implementation slice of bot support. A trusted local client can
inspect and control the **same Workflow runner** as Noa's native Workflow window.
The runner remains the authority for saved runs, agent attempts, worktrees,
evidence, approval and draft PR publication. Bot clients do not implement a
second execution engine or infer success from terminal text.

The implementation adds a private Unix socket service, a typed Rust client, a
headless `workflow-control` binary and durable command receipts. Ember routing,
Tasks automation, recurring schedules, notifications and external chat adapters
are follow-up work; this change does not expose a public network endpoint.

## How this fits Noa

| Component | Responsibility |
| --- | --- |
| Workflow engine and store | Validate transitions, keep the immutable run definition, track the exact current target, persist state before dispatch, retain command receipts. |
| Workflow controller | Hold the existing per-repository runner lease and serialize GUI and bot commands through one queue. |
| Native Workflow window | Edit and inspect the graph, review evidence and send explicit decisions against the view the person actually saw. |
| `workflow-control` / `workflow::client::Client` | Read status, submit an identified command and look up its receipt after a lost reply or restart. The CLI can also inspect a saved run by ID without a running controller. |
| Existing Workflow adapters | Use Noa's guarded agent API, Git worktrees, structured reports and GitHub publication. Their existing checks still apply. |
| Tasks | Continue receiving Workflow's existing derived run/result references. No new Tasks write API is introduced here. |
| Ember and future bot frontends | Can build on this controller contract in a later change. They do not currently route requests to it automatically. |

The service owns neither a new database nor a new agent session model. See
[Workflow](WORKFLOW.md) for execution, evidence and publication contracts.

## Start a controller

Opening Workflow in Noa starts a controller if one is not already available.
Additional native windows connect to the existing controller and can operate on
its run. Closing a proxy window only disconnects that window. Closing the window
that owns the runner retains the existing behavior: accepted actions are drained
and autonomous work continues until a human wait, an unresolved result or a
terminal state allows the helper to exit.

The headless `workflow-control` CLI ships with Noa's macOS app bundle and Linux
release tarball. It uses the same controller as the native window:

| Installation | CLI location |
| --- | --- |
| macOS app in `/Applications` | `/Applications/Noa.app/Contents/Helpers/workflow-control` |
| Linux after the tarball's `install.sh` | `~/.local/bin/workflow-control`, or `PREFIX/bin/workflow-control` when installed with `--prefix PREFIX` |
| Unpacked Linux tarball | `bin/workflow-control` inside the extracted directory |

For a headless owner on macOS:

```sh
/Applications/Noa.app/Contents/Helpers/workflow-control serve --repo /absolute/project
```

On Linux with the default install prefix:

```sh
~/.local/bin/workflow-control serve --repo /absolute/project
```

From a Noa source checkout:

```sh
cargo run --manifest-path widgets/workflow/Cargo.toml --locked \
  --no-default-features --bin workflow-control -- serve --repo /absolute/project
```

`serve` stays in the foreground. It opens saved work **deferred**: starting the
service alone does not resume, retry, reconcile or advance an old run. Send an
explicit `resume` command when the existing run should be recovered and
scheduled. A new `start` command still has to pass the existing run and planning
guards. Noa's server, a supported authenticated agent and GitHub CLI remain
prerequisites for the stages that use them.

`SIGINT` or `SIGTERM` stops the headless controller. It does not issue Cancel to
the agents, delete their panes or prove that their work has stopped. A later
owner uses the persisted run and adapter receipts to reconcile the outcome.
There is no launch agent, system service installer or restart supervisor in this
slice. Installing the CLI does not start a controller automatically.

An older Workflow helper that owns the runner lease but does not expose this
service remains a read-only observer case. A new client must not steal its lease
or pretend that its control commands were accepted. An incompatible or
unresponsive live endpoint is an error, not permission to start another owner.

## CLI commands

All commands accept `--repo PATH`; it defaults to the current directory. Both
`--repo PATH` and `--repo=PATH` are accepted. Canonical Git repository discovery
selects the owner. `status`, `submit` and `receipt` connect to an existing service
and never start an execution as a side effect. The examples below assume
`workflow-control` is on `PATH`; otherwise use its installation path above.

```sh
workflow-control status --repo /absolute/project

workflow-control submit \
  --repo /absolute/project --file request.json

workflow-control start --repo /absolute/project \
  --request /absolute/factory/unit.start.1.json \
  --objective-file objective.md [--definition definition.json] [--max-effort high]
workflow-control start --repo /absolute/project \
  --request /absolute/factory/task.start.1.json --task-origin handoff.json

workflow-control receipt \
  --repo /absolute/project --request-id bot-start-001

workflow-control wait --repo /absolute/project --run-id run-123-4 \
  [--timeout-secs 300] [--handled-waits KEY[,KEY...]]

workflow-control run \
  --repo /absolute/project --run-id run-123-4

workflow-control paths --repo /absolute/project --run-id run-123-4

workflow-control evidence \
  --repo /absolute/project --run-id run-123-4

workflow-control metrics --repo /absolute/project --json

workflow-control enqueue --repo /absolute/project \
  --branch factory/unit --run-id run-123-4 [--run-repo /absolute/worktree]
workflow-control integrate --repo /absolute/project \
  --branch factory/unit [--check-timeout-secs 3600] -- cargo test --locked
workflow-control queue --repo /absolute/project --branch factory/unit

workflow-control close-boards --repo /absolute/project
```

Each subcommand accepts `--help`. A value beginning with `-` must use the
`--option=value` form, except the `--file -` stdin sentinel.

`--file -` reads one request from stdin. Request files are bounded to 8 MiB and
are parsed as typed JSON; they are not shell commands. Successful queries and
command errors are JSON objects on stdout. Invalid CLI arguments use stderr and
exit code 2. Other exit codes are 0 for success, 1 for refusal/unavailability and
3 when a mutation's outcome cannot be confirmed. A successful receipt query can
return `"receipt": null` when that ID is not known to the live controller.

### Start once with a durable request file

`start --request FILE` sends one logical Start that survives a lost reply or a
restart. Exactly one of `--objective-file FILE` or `--task-origin HANDOFF.json`
is required.

- If `FILE` exists it must hold a `start` CommandRequest (8 MiB bound, read like
  `submit --file`). It is submitted unchanged: `status` and the other options
  are not read again and the request ID is the saved one.
- Otherwise `start` reads `status` and composes the request: `request_id`
  `start-<unix-ms>-<pid>`, the observed version, run and planning IDs, the
  objective, `origin_task` and `definition`. It writes the request to a new
  hidden temporary file beside `FILE` (`O_CREAT|O_EXCL|O_NOFOLLOW`, mode 0600),
  syncs it, publishes it whole by hard-linking it to `FILE`, removes the
  temporary name, syncs the directory, and only then submits it. A failed
  write leaves no `FILE`, and a reader never sees a partial one. If `FILE`
  appeared meanwhile, the link fails and that file is replayed.
- `--task-origin` reads a Tasks handoff and uses its objective and task origin;
  a handoff for another repository is refused.
- `--definition FILE` runs that graph instead of the saved editor draft, which
  keeps its content and revision.
- `--max-effort EFFORT` refuses the start with `invalid_request` before `FILE` is
  written when any agent stage of the graph to run has provider `auto`, no
  effort, or an effort ranked above `EFFORT` in that provider's ladder.

Output and exit codes are those of `submit`, plus `"request_file"` (also on
errors) and `"replayed"` (`true` when an existing file was submitted). After exit
3, rerun the same command: the replay returns the original receipt.

### Follow a live run without polling

`wait --run-id ID` reads `status` twice a second and returns when the run
needs its follower:

| `reason` | Meaning |
|---|---|
| `waiting` | An approval or an agent's question is open; `waiting` lists each with `node_id`, `key`, `attempt`, `kind` (`approval` or `input`), `input_sequence` and `message`. |
| `ended` | The run succeeded, failed or was canceled, and none of its stages is running, waiting or uncertain. A run is `failed` from the moment one check fails; while a sibling stage still works it is not reported, because the runner repairs the run or ends it only after that stage stops. |
| `stalled` | The run is paused, uncertain or held by a limit, or the controller holds it deferred (`deferred` is `true`). A deferred controller refuses approvals and answers, so a run with open waits is `stalled` too until a `resume` is accepted. |
| `replaced` | The controller's current run is not `ID`. |
| `timeout` | None of the above within `--timeout-secs` (default 300). |

Every reason exits 0. The output is
`{"protocol_version":1,"reason":...,"run_id":...,"version":...,"deferred":...,"state":...,"nodes":{"<node>":"<state>"},"open_waits":...,"waiting":[...]}`;
it leaves out the view, which `status` returns. `open_waits` lists the key of
every open wait, the same `key` each `waiting` item carries. A stage stays
`waiting` after its answer was sent until the agent consumes it, so pass the
keys of the waits you answered, comma-separated, as `--handled-waits` on the
next call: those are not reported again, a wait you did not name still is,
and a `timeout` with a named key still in `open_waits` means that answer did
not take. A controller that cannot be reached
is exit 1 with `unavailable`.

Controllers are per checkout: each worktree of a repository has its own state
root, runner lease and socket, so `serve --repo` in two worktrees keeps two
runs active at the same time. Their `noa-workflow/<run-id>` branches share the
repository's refs.

### Inspect a saved run

`run --run-id ID` returns `{"protocol_version":1,"run":...}` from the saved
run snapshot. Use the `run_id` from a command receipt to inspect an older
execution after another run has become current. This command also works while
the controller is stopped: it neither connects to the service nor acquires the
runner lease, resumes work, reconciles results or creates workflow state.

The repository and run ID must match the saved data. Invalid identifiers,
missing or malformed snapshots, symlinks and files larger than 32 MiB are
refused with a JSON error and exit code 1. An invalid identifier has error code
`invalid_request`; an unavailable or unreadable snapshot has `unavailable`.
This is the last saved run projection, so use `status` for the current live
view. A missing snapshot is not evidence that a submitted command never ran.

### Locate state and evidence

`paths [--run-id ID]` returns
`{"protocol_version":1,"state_root":...,"run_dir":...}`: the repository's
Workflow state root and, only with `--run-id`, that run's directory under
`runs/`. It creates nothing and needs no controller.

`evidence --run-id ID` returns
`{"protocol_version":1,"run_dir":...,"bundles":[...]}`, one entry per finished
attempt's `bundle.json` under `runs/<run-id>/evidence/`, with every file path
made absolute. Each listed file has been re-read and matches its recorded
SHA-256. Like `run`, it neither connects to a controller nor creates state.
The run must have a saved snapshot. A symlinked file, a path leaving its bundle
(other than an implementation's `changes.patch` under the run's `jobs/`), a
file over 8 MiB or a changed file is refused with `unavailable` and exit code 1.

### Measure saved runs

`metrics [--json] [--compare BEFORE.json]` reads every saved
`runs/<run-id>/run.json` with the same bounds and checks as `run`, and measures
each run from its events. Without `--json` it prints an aligned table, one row
per run, then the summary. With
`--json` it returns
`{"protocol_version":1,"runs":[...],"tasks":[...],"summary":{...},"skipped":[...]}`.
Like `run`, it neither connects to a controller nor creates state. A
snapshot that is missing, malformed, symlinked, over 32 MiB or for another
repository is listed in `skipped` as `{"path","reason"}` and does not hide
the others.

| Run field | Meaning |
| --- | --- |
| `lead_time_ms` | Last event's time minus `started_at` when the run is `succeeded`, `failed` or `canceled`; otherwise `null`. A failed run can still be retried; its `state` says which snapshot was measured. |
| `rework_count` | `repair`, `retry` and `retry_scheduled` events, plus each `retry_target` not immediately followed by a `retry` of the same stage. |
| `first_pass_yield` | `null` without a Review or Verify stage. With every Review and Verify stage succeeded, `true` when `rework_count` is 0. Otherwise `false` for a finished run, `null` for one still open. |
| `approval_waits` | `approval_waiting` paired with the stage's next `approved` or `approval_invalidated`: `node_id`, `waiting_at`, `decided_at`, `decision`, `wait_ms`. |
| `approval_pending` | A wait ended by `invalidated` or `canceled`, or not ended yet: `node_id`, `since`. |

`tasks` groups runs by `origin_task.task_key` (`null` for runs without an
origin): `run_ids`, `lead_time_ms` from the first run's start to the last run's
final event when the last run is finished, summed `rework_count`, the first
run's `first_pass_yield` and summed decided `approval_wait_ms`. `summary` has
`run_count`, `first_pass_yield_rate` (`true / (true + false)`),
`median_lead_time_ms`, total `rework_count` and `median_approval_wait_ms`.

Save a baseline with `workflow-control metrics --repo /absolute/before --json > BEFORE.json`.
Then run `workflow-control metrics --repo /absolute/after --compare BEFORE.json`.
The comparison table follows the regular output and shows current, baseline
and current-minus-baseline values for all five summary fields. In the table,
first-pass yield deltas are percentage points and a missing value is `-`.
With `--json`, the current values are in `summary` and the additional
`compare` object contains `baseline` and `deltas`. JSON yield deltas subtract
the fractional rates directly, so an increase from 0.5 to 0.75 gives a delta
of 0.25. A `null` on either side gives a `null` delta.

The baseline must be a regular, non-symlinked file of at most 32 MiB saved
with `metrics --json`, with `protocol_version` 1. Unreadable files, unknown
fields and malformed reports return a JSON `invalid_request` error and exit 1.

### Integrate approved runs one at a time

`enqueue`, `integrate` and `queue` keep one queue of approved runs per local
integration branch and add them to it one at a time. The branch only ever moves
to a merge commit that the check command passed unchanged. None of the three
connects to or starts a controller.

The queue serves one trusted OS user, like the rest of `workflow-control`. The
check command is trusted code, and nothing stops it from running Git against
the shared repository. A person or tool that runs Git on BRANCH, or replaces
the queue's worktree path, at the same moment as `integrate` is outside these
guarantees.

`--branch BRANCH` is required by all three. It must pass
`git check-ref-format --branch`, and `main`, `master` and the branch that the
local `refs/remotes/origin/HEAD` points to are refused with `invalid_request`.
The default branch is the locally known one: no remote is contacted, and a
missing `origin/HEAD` refuses only `main` and `master`. `enqueue` and
`integrate` also require the branch to exist; `queue` lists an empty queue for
a valid name that has none.

The queue directory is `<state_root>/integration/<sha256 of BRANCH>/`. It
holds `queue.json` (`schema_version` 1, unknown fields refused, written
atomically and never larger than 16 MiB), the check logs, `integrate.lock`, and
the queue's own worktree. A queue file that fails to parse, or names another
repository or branch, is refused with `unavailable` and is never overwritten.
`enqueue` is refused with `storage` when the queue would grow past 8 MiB, which
keeps room for the entries already in it to finish.

| Entry field | Meaning |
| --- | --- |
| `seq`, `run_id`, `enqueued_at` | Order, saved run and enqueue time in Unix milliseconds. |
| `source_branch` | `noa-workflow/<run-id>`. |
| `tip_sha`, `base_sha`, `dirty_digest` | The run's target `head_sha`, `base_sha` and `dirty_digest` at enqueue. |
| `state` | `waiting`, `checking`, `merged` or `returned`. |
| `head_before` | BRANCH's commit when `integrate` took the entry. |
| `candidate` | The merge commit built for this attempt. |
| `attempt` | Number of candidates checked so far; it names each check log. |
| `merge_commit`, `already_merged` | The published candidate, or `null` with `already_merged: true` when the tip was already in BRANCH. |
| `reason`, `source_tip`, `conflicts` | Why it was returned; the branch tip found for `tip_changed`; the unmerged paths for `conflict` (bytes that are not UTF-8 are shown as U+FFFD). |
| `check` | `candidate` (the commit it judged), `argv`, `exit_code` (`null` after a signal, timeout or interruption), `log`, `duration_ms` and `passed` of the last check. A queue whose passed check has a non-zero `exit_code` or names another commit than the entry's `candidate` is refused with `unavailable`. |
| `finished_at` | When it became `merged` or `returned`. |

`enqueue --branch BRANCH --run-id ID` appends the saved run and returns
`{"protocol_version":1,"entry":{...},"replayed":false,"position":N}`.
`position` counts the unfinished entries up to this one, so 1 is next; a
finished entry has 0. The run must be `succeeded` and every Approval stage of
its definition `succeeded` with an approval for the run's current target
digest. A run that is not, a definition without an Approval stage and an
unknown run ID are refused with `invalid_request`, and the queue is unchanged.
A run already in the queue, in any state, returns its existing entry with
`"replayed": true` and is never added twice.

`--run-repo PATH` reads the saved run from the state root of another worktree
of the same repository, the one whose controller ran it. A path in another
repository is refused with `invalid_request`. The queue, its worktree and the
branch stay those of `--repo`, so runs from several worktrees are merged
through one queue in enqueue order.

#### The queue's worktree

`integrate` never builds or checks a merge in your checkout; the only change
it makes there is the fast-forward that publishes a checked candidate (step 5).
The first call creates a detached
worktree at `<queue dir>/worktree` (`git worktree add --detach`) and later calls
reuse it, so ignored build output stays warm. The first check therefore pays a
full checkout on disk and a cold build. Before each use it is forced back to a
known state: `git reset --hard`, `git checkout --force --detach` at BRANCH's
commit, and `git clean -fd`, which keeps ignored files. A path there that is
not one of this repository's worktrees is refused with `conflict` and left as
it is. To reclaim the space, run `git worktree remove --force <queue dir>/worktree`;
the next `integrate` creates it again.

#### One entry per call

`integrate --branch BRANCH [--check-timeout-secs N] -- CMD [ARG...]` handles
exactly one entry: the one left `checking` by an interrupted call, else the
oldest `waiting` one. Everything after `--` is the check's argv; the default
timeout is 3600 seconds. With no entry to handle the outcome is `idle` and
nothing is created.

1. `head_before` is BRANCH's current commit. The entry is returned without a
   merge as `tip_changed` when `noa-workflow/<run-id>` is missing or not at
   `tip_sha`, as `empty` when `tip_sha` equals `base_sha`, and as
   `uncommitted` when the run's target had uncommitted changes. A tip already
   in BRANCH marks it `merged` with `already_merged: true`.
2. The entry is saved as `checking`. In the queue's worktree at `head_before`,
   `git merge --no-ff --no-overwrite-ignore -m "Merge branch
   'noa-workflow/<run-id>' into BRANCH" <tip_sha>` commits the candidate.
   Unmerged paths are recorded, the merge is aborted there, and the entry is
   returned as `conflict` without running the check. A merge that fails
   otherwise puts the entry back to `waiting` and is refused with `conflict`
   and Git's message. The candidate's parents must be exactly `head_before`
   and `tip_sha`; it is saved with the next `attempt` number.
3. The check runs with the worktree root as its working directory, without a
   shell, with stdin closed and with every `GIT_*` variable removed from its
   environment. It runs in its own process group, which is killed as a whole
   at the timeout. Its stdout and stderr go, as they are written, to a new
   file `<queue dir>/<seq>-<run-id>.check.<attempt>.log`, created with mode
   0600 and never reused. A command that cannot be started puts the entry back
   to `waiting` and is refused with `invalid_request`.
4. A non-zero exit or a signal returns the entry as `check_failed`, and the
   timeout as `check_timeout`. An exit 0 that left the worktree off the
   candidate, with a tracked change or a moved `HEAD`, returns it as
   `check_changed_tree`. Untracked and ignored files the check writes are
   allowed.
5. On a pass the check record is saved with `passed: true` before anything is
   published. Just before publishing, a SIGINT or SIGTERM received so far
   stops the call: the entry stays `checking` with its passed candidate, the
   call exits 1 with `unavailable`, and the next call publishes. The candidate
   must still exist with exactly the parents `head_before` and `tip_sha`;
   otherwise the passed record is dropped and the entry is built and checked
   again. Where BRANCH is checked out decides how it moves:
   - Checked out in your checkout or another worktree: it must still be at
     `head_before`, and `git merge --ff-only --no-autostash --no-squash
     --no-overwrite-ignore <candidate>` runs there with `merge.autoStash` and
     `branch.<BRANCH>.mergeOptions` overridden. Local edits it would
     overwrite, or an untracked or ignored file in the way, refuse the call
     with `conflict`; nothing in that checkout changes, nothing is stashed,
     the entry stays `checking` with its passed candidate, and the next call
     only publishes.
   - Checked out nowhere: `git update-ref refs/heads/BRANCH <candidate>
     <head_before>`, a compare-and-swap with the reflog message
     `workflow-control integrate <run-id>`.
   - BRANCH moved away from `head_before` in either case: the candidate is
     discarded, the entry goes back to `waiting`, and the call is refused with
     `conflict`; the next call builds on the new commit.
6. The entry becomes `merged` with `merge_commit` set to the candidate.

The output is
`{"protocol_version":1,"outcome":"merged"|"returned"|"idle","entry":{...},"waiting":N}`
with `entry` `null` for `idle` and `waiting` the number of entries still
`waiting`. All three outcomes exit 0: a returned change is a decision, not a
CLI failure. Refusals print the usual error object and exit 1; invalid
arguments, including an argument that is not UTF-8, exit 2. Git hooks do not
run for the merge or the fast-forward.

#### Interruptions and recovery

Recovery is rerunning the same `integrate`. A `checking` entry is resumed from
its saved fields and BRANCH's commit only:

- A passed `candidate` that BRANCH points to or descends from: marked
  `merged` with `merge_commit` set to that candidate, without running the
  check or making another commit.
- A passed `candidate` and BRANCH still at `head_before`: published as in
  step 5, without running the check again.
- Anything else, including a candidate whose check never finished, a passed
  candidate that no longer exists (for example collected after the worktree
  was removed), or a BRANCH that moved to a commit that does not contain the
  candidate: built and checked again from step 1. A commit that merely has
  the same two parents is never taken for the checked candidate; if it
  already contains the run's tip, step 1 records it as `already_merged`.

The check holds the queue's `integrate.lock` for as long as any process in its
group runs: the check inherits that lock's descriptor. When `integrate` is
killed but its check keeps running, another `integrate` on the same branch is
refused with `conflict`; when `<queue dir>/check.pgid` exists, the message
names the process group recorded there. SIGINT or SIGTERM during the check kills its process
group, leaves the entry `checking`, and exits 1 with `unavailable`.

`queue --branch BRANCH` returns
`{"protocol_version":1,"branch":...,"queue_dir":...,"entries":[...]}`. An
absent queue is an empty list, and nothing is created.

### Submit a command against an observed view

Read `status` first. Copy its `view.version`, current `view.run.id` (or `null`)
and current `view.planning.id` (or `null`) into the request. For example, **only
if status reports version 1 with no current run or planning request**:

```json
{
  "schema_version": 1,
  "request_id": "bot-start-001",
  "expected_version": 1,
  "expected_run_id": null,
  "expected_planning_id": null,
  "intent": {
    "kind": "start",
    "objective": "Implement the reviewed change and produce a draft pull request.",
    "origin_task": null
  }
}
```

Do not copy the illustrative revision into a live request without checking it.
`null` means the client observed **no** current run or planning request; it is
not a wildcard. Both identity fields must be present, even when their value is
`null`; omitting one is an invalid request. The runner checks all three
expectations immediately before
applying the command in its ordered queue. It does not refresh or retarget a
stale decision on behalf of the client. Native windows freeze these expectations
from the displayed view, not from a newer background snapshot.

`request_id` is a stable, caller-generated ID for one logical operation. Keep it
and the exact typed request until its outcome is resolved. A different operation
needs a different ID. Unknown fields, unsupported schema versions and invalid
identifiers are rejected.

The `intent.kind` values mirror the runner's existing operations:

| Intent | Additional fields / existing guard |
| --- | --- |
| `start` | `objective`, optional `origin_task`, optional `definition` (run this graph instead of the saved draft; omitted when absent, so older request digests are unchanged); cannot replace active or unresolved work. |
| `save` | `definition`, `expected_version`; the inner revision must equal the outer expected revision. |
| `generate` | `objective`, `definition`, `expected_version`; the same revision rule applies. |
| `pause`, `resume`, `cancel`, `repair` | The existing engine and deferred-run rules apply. |
| `approve` | `node_id`, exact approval `digest`; changed targets or evidence invalidate it. |
| `retry`, `reconcile`, `focus` | `node_id`; operate only on the expected run and valid stage state. |
| `answer` | `run_id`, `node_id`, `attempt`, agent `request_id`, `input_sequence`, `answer`; all existing input-target guards still apply. |
| `cancel_planning`, `focus_planning`, `reconcile_planning` | Operate against the expected planning request. |
| `save_preset` | Fields of the existing `AgentPreset` alongside `kind`. |
| `refresh` | Explicit runner refresh; use `status` for routine read-only polling. |

The outer command `request_id` and an `answer` intent's agent `request_id` have
different purposes. The first identifies this client operation; the second
identifies the particular agent attempt that is waiting for input.

Approval through this endpoint is an explicit operation by the trusted OS user.
The endpoint does not authenticate a human separately from that user's local
programs. A later external bot gateway must implement its own capability and
human-approval policy before it exposes these methods. Agent reports do not
automatically generate approval commands.

## Receipts and failure recovery

The workflow snapshot retains a digest and receipt for each accepted command.
Repeating an ID with the same typed payload returns the saved outcome without
dispatching the intent again, even when a newer run is current. Reusing the ID
with a different payload is a conflict. Replay checks precede live revision
checks because the originally observed revision will normally be stale after a
successful operation.

| Receipt status | Meaning |
| --- | --- |
| `dispatching` | Acceptance was persisted; final command outcome is not yet recorded. It may also remain after interruption. |
| `completed` | The command transition/operation was durably accepted or applied. This does **not** mean its Workflow run succeeded. |
| `rejected` | A recorded refusal that can be returned without another dispatch. |
| `uncertain` | The controller cannot establish the final outcome. Inspect and reconcile; do not automatically repeat the external effect. |

A receipt includes the original request ID and digest, associated run/planning
IDs, timestamps and the store revision that committed it. Its revision is a
historical acknowledgement, not a substitute for a new status query.

For `start`, the initial run transition and its completed command receipt are
committed in one atomic workflow snapshot **before** adapter effects. A lost
reply therefore does not authorize a second run. Failures launching or observing
an agent belong to the saved run state, even if Start itself was accepted.
Native owner windows and socket clients both use a valid receipt matching the
original request ID and digest to resolve a delayed command response. A saved
`completed` receipt confirms acceptance even if the runner is still waiting for
an adapter; an unrelated receipt cannot confirm the operation.

Other commands can involve the separate planning or preset store, or guarded
agent input. The controller persists a dispatch receipt before invoking them,
then persists their result. Interruption between these steps is deliberately
uncertain; the client does not silently retry it. This is not an exactly-once
guarantee for arbitrary external effects.

After a lost mutation response:

1. Keep the original request ID and payload. Do not submit the operation with a
   new ID.
2. Query `receipt` and inspect `status`. Receipt lookup does not trigger an
   execution or reconciliation.
3. A `completed` receipt establishes command acceptance. Inspect its run ID and
   the current/saved run to find the actual execution outcome. Use
   `workflow-control run --repo PATH --run-id ID` for a saved run, including one
   that is no longer current.
4. For `dispatching`, `uncertain`, a missing receipt or an unavailable service,
   resolve the current controller and saved state before deciding on another
   operation. A missing receipt while a request is still queued does not prove
   that it was never received.
5. A deliberate later operation uses a fresh status view and a new request ID.
   Any retry of the original logical request must preserve its original payload
   so that deduplication remains meaningful.

Status reads use a non-consuming snapshot cache, so polling cannot steal the
GUI's next update. Commands remain ordered with runner polling and window
detach. A continuous stream of commands must not starve scheduling or run-limit
checks. Network work runs outside the native UI event loop.

The runner admits at most 16 waiting commands. It validates the command schema,
identifiers and 8 MiB payload limit before queueing. When the queue is full, new
commands receive `unavailable` before acceptance and have no new receipt; they
are not retained for later execution. Previously queued commands keep their
order, including when the owning window closes. Status and receipt queries do
not enter this execution queue and remain subject to the transport's connection
and message limits. A timeout after successful queueing still means an unknown
outcome, not cancellation.

### Persistence and compatibility

Receipts live in the existing atomic, checksummed `workflow.json` snapshot, not
in a second independently committed ledger. Loading an existing snapshot with
no receipt field preserves its checksum. Once nonempty command receipts have
been written, older binaries reject that new field; downgrading requires an
explicit migration or backup decision. Do not delete receipts to force an older
binary to accept the state.

The initial implementation retains at most 4,096 command receipts per
repository. At that limit it refuses new commands while preserving lookups and
replays. It does not silently evict the IDs that prevent duplicate execution.
The existing 32 MiB workflow snapshot limit also applies. Archival/retention
with safe deduplication is follow-up work required for long-running deployments.

## Transport and trust boundary

The discovery key is the canonical repository path. The socket uses a short
hash-based name in a private directory for the current OS user, with a private
socket mode and a same-user peer check on both ends. The transport is local to
Linux/macOS and does not add a TCP listener or a Noa server scope.

The wire protocol uses version 1. One connection carries one JSON request;
the sender shuts down its write side to delimit the request. The server writes
one response and closes. Methods are `status`, `submit` and `receipt`:

```json
{"method":"status","protocol_version":1}
```

`submit` adds `command` containing the request shown above. `receipt` adds
`request_id`. Responses contain `protocol_version` and a `view`, `receipt` or
typed `error`. Clients refuse unsupported versions rather than reinterpret a
mutation. Clients validate receipt schemas, persisted revisions, identifiers and
the submitted request digest, including receipts attached to errors. Only a
valid matching `completed` receipt confirms submission; `dispatching` and
`uncertain` remain `outcome_unknown`, and `rejected` remains a refusal. Receipt
queries return the validated receipt in any of these states so callers can
inspect it. A malformed or mismatched mutation reply cannot establish success
and is reported as `outcome_unknown` without resending.

Request/response sizes, read/write deadlines and simultaneous
connections are bounded. A socket timeout after writing a mutation reports
`outcome_unknown`; it never causes an automatic resend.

The existing runner lease still decides who can execute. The endpoint has its
own lease, refuses to replace a live service or a non-socket file, and removes
only its own socket on orderly shutdown. A stale socket can be removed only
after the endpoint lease and type/owner/liveness checks succeed.

Every program running as the same OS user is inside this trust boundary. The
socket does not sandbox agents, isolate secrets from that user or provide
authorization for a remote chat participant.

## Verification and next slices

Run the headless contracts without building the native GUI:

```sh
cargo test --manifest-path widgets/workflow/Cargo.toml --locked --no-default-features
```

The tests cover receipt/checksum compatibility, atomic Start acceptance,
duplicate requests across restart, old run/planning/revision guards, uncertain
input replay, concurrent clients, lost socket replies, protocol errors, receipt
validation, bounded queue admission and draining, local receipt recovery, and
endpoint file preservation. CLI subprocess tests cover help and
argument errors; Linux tests also isolate the saved data directory to verify
historical-run lookup, unchanged controller state and refusal of corrupt or
linked snapshots. Socket integration tests require an environment
that permits Unix socket binding; they are not skipped in restricted runners.

Run `scripts/verify.sh` for affected checks and `scripts/verify.sh --full` before
a PR. Native rendering, macOS lifecycle and live Noa/agent/GitHub execution also
need the corresponding runtime environments.

The next slices can add typed Tasks operations, explicit Ember-to-Workflow
routing, read-only Review/Verify navigation, and scheduled work with timezone,
deduplication and budget policies. External adapters and approvals need a
separate capability boundary. Each should call this controller and preserve
the existing evidence and publication semantics.
