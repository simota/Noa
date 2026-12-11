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

workflow-control run \
  --repo /absolute/project --run-id run-123-4

workflow-control paths --repo /absolute/project --run-id run-123-4

workflow-control evidence \
  --repo /absolute/project --run-id run-123-4

workflow-control metrics --repo /absolute/project --json

workflow-control enqueue --repo /absolute/project \
  --branch factory/unit --run-id run-123-4
workflow-control integrate --repo /absolute/project \
  --branch factory/unit [--check-timeout-secs 3600] -- cargo test --locked
workflow-control queue --repo /absolute/project --branch factory/unit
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

`metrics [--json]` reads every saved `runs/<run-id>/run.json` with the same
bounds and checks as `run`, and measures each run from its events. Without
`--json` it prints an aligned table, one row per run, then the summary. With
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

### Integrate approved runs one at a time

`enqueue`, `integrate` and `queue` keep one queue of approved runs per local
integration branch and merge them onto it one at a time. A merge stays on the
branch only when the check command exited 0 on it. None of the three connects
to or starts a controller.

`--branch BRANCH` is required by all three. It must pass
`git check-ref-format --branch`, and `main`, `master` and the branch
`refs/remotes/origin/HEAD` points to are refused with `invalid_request`: the
queue is for a local integration branch, never the default branch. `enqueue`
and `integrate` also require the branch to exist.

The queue is one file, `<state_root>/integration/<sha256 of BRANCH>/queue.json`
(`schema_version` 1, unknown fields refused), written atomically. Entries keep
their order and an increasing `seq`. A queue file that fails to parse, or names
another repository or branch, is refused with `unavailable` and is never
overwritten.

| Entry field | Meaning |
| --- | --- |
| `seq`, `run_id`, `enqueued_at` | Order, saved run and enqueue time in Unix milliseconds. |
| `source_branch` | `noa-workflow/<run-id>`. |
| `tip_sha`, `base_sha`, `dirty_digest` | The run's target `head_sha`, `base_sha` and `dirty_digest` at enqueue. |
| `state` | `waiting`, `checking`, `merged` or `returned`. |
| `head_before` | BRANCH's commit when `integrate` took the entry. |
| `merge_commit`, `already_merged` | The merge commit, or `null` with `already_merged: true` when the tip was already in BRANCH. |
| `reason`, `source_tip`, `conflicts` | Why it was returned; the branch tip found for `tip_changed`; the unmerged paths for `conflict`. |
| `check` | `argv`, `exit_code` (`null` after a signal or timeout), `log` and `duration_ms` of the last check. |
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

`integrate --branch BRANCH [--check-timeout-secs N] -- CMD [ARG...]` handles
exactly one entry: the one left `checking` by an interrupted call, else the
oldest `waiting` one. Everything after `--` is the check's argv, run without a
shell in the repository root; the default timeout is 3600 seconds. A second
`integrate` on the same branch while one runs is refused with `conflict`.

1. With no entry to handle the outcome is `idle`; nothing is touched.
2. BRANCH must be checked out in the repository, else `conflict`.
3. A fresh entry is refused with `conflict` while `MERGE_HEAD` exists or
   tracked files have uncommitted changes; untracked files are allowed. It is
   then decided without merging, in this order: `noa-workflow/<run-id>` missing
   or not at `tip_sha` returns it as `tip_changed`; `tip_sha` equal to
   `base_sha` returns it as `empty`; a target with uncommitted changes returns
   it as `uncommitted`; a tip already in BRANCH marks it `merged` with
   `already_merged: true` and no new commit.
4. Otherwise the entry is saved as `checking` with `head_before`, and then
   `git merge --no-ff --no-commit <tip_sha>` runs. Unmerged paths are recorded,
   the merge is aborted and the entry returned as `conflict`; the check does
   not run. A merge that fails without `MERGE_HEAD`, and a check command that
   cannot be started, put the entry back to `waiting` and are refused with
   Git's or the system's message.
5. The check runs with stdin closed, stdout and stderr written as they come to
   `<queue dir>/<seq>-<run-id>.check.log` (mode 0600), in its own process
   group. The whole group is killed at the timeout.
6. Exit 0: when BRANCH, `HEAD` (`head_before`) and `MERGE_HEAD` (`tip_sha`) are
   unchanged, `git commit --no-edit` records the merge and the entry becomes
   `merged`. Any other exit, a signal or the timeout aborts the merge and
   returns the entry as `check_failed` or `check_timeout`.
7. When the abort or the commit fails, or the checkout is not back at
   `head_before` without changes after an abort, the entry stays `checking`
   and the call exits 1 with the message for a person to resolve.

The output is
`{"protocol_version":1,"outcome":"merged"|"returned"|"idle","entry":{...},"waiting":N}`
with `entry` `null` for `idle` and `waiting` the number of entries still
`waiting`. All three outcomes exit 0: a returned change is a decision, not a
CLI failure. Refusals print the usual error object and exit 1; invalid
arguments exit 2.

BRANCH moves only to a merge commit whose check exited 0, or not at all. After
`returned` the checkout is clean, has no `MERGE_HEAD`, and `HEAD` is
`head_before`. Git hooks do not run for the merge or the commit.

Recovery is rerunning the same `integrate`. For a `checking` entry it reads the
checkout first:

- `MERGE_HEAD` is `tip_sha`, no unmerged paths and `HEAD` is `head_before`: the
  check reruns on the merge in progress; nothing is merged again.
- No `MERGE_HEAD` and `HEAD` is a merge commit with parents `head_before` and
  `tip_sha`: the commit landed before the queue was saved, so the entry is
  marked `merged` without running the check.
- No `MERGE_HEAD` and `HEAD` is `head_before`: the entry is handled as fresh.
- Anything else, such as another `MERGE_HEAD` or a moved `HEAD`, is refused
  with `conflict` and the queue is unchanged.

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
