# Software factory: the four "Now" units

Status: design, not built. Four units turn Noa's Workflow runner into the
execution path of the software factory: U1 drives `noa-factory` through
`workflow-control`, U2 feeds labelled local tasks into it under a daily budget,
U3 keeps every run's evidence under one per-run directory, and U4 measures
runs from their saved events.

Every statement about existing code cites the line it was read from. Paths are
repository-relative. `R` below is Workflow's per-repository state root,
`<Noa data dir>/workflows/<sha256 of canonical repo path>/`
(`widgets/workflow/src/runner.rs:366-373`, `docs/WORKFLOW.md:197`).

## Ground truth the design rests on

| Fact | Source |
| --- | --- |
| `workflow-control` has five operations: `serve`, `status`, `submit`, `receipt`, `run`. | `widgets/workflow/src/bin/workflow-control.rs:41-49`, `:109-119` |
| `serve` opens the runner deferred; saved work is not resumed until a `resume` command. While deferred, only Save, SavePreset, Start, Generate, planning intents, Resume and Refresh are accepted. | `widgets/workflow/src/bin/workflow-control.rs:183-205`, `widgets/workflow/src/runner.rs:145-152`, `:1045-1066` |
| A Start uses the **saved editor definition**; it cannot name another definition. `Intent::Start` carries only `objective` and `origin_task`. | `widgets/workflow/src/runner.rs:59-62`, `:1100-1103` |
| A Start is refused while the current run has a running, waiting or uncertain stage: one active run per repository. | `widgets/workflow/src/runner.rs:1080-1086` |
| The run's base is the repository checkout's `HEAD` at start. | `widgets/workflow/src/runner.rs:1097-1098` |
| A refused Start returns an error before any receipt is saved; an accepted Start commits run and receipt together. | `widgets/workflow/src/runner.rs:671-692` |
| A repeated `request_id` with the same digest replays its saved receipt before any live guard; the same ID with another payload is `conflict`. | `widgets/workflow/src/runner.rs:655-667`, `docs/BOT.md:192-197` |
| A graph without a PR stage is valid and finishes without publishing; approval of such a graph carries a null publication. | `widgets/workflow/src/model.rs:551-579`, `docs/WORKFLOW.md:115`, `widgets/workflow/src/engine.rs:332-341`, test graph at `widgets/workflow/src/engine.rs:2591` |
| Each committed run state is projected to `R/runs/<run-id>/run.json`, readable by ID without a controller. | `widgets/workflow/src/runner.rs:566-581`, `:403-424` |
| Run events are `{seq, at, node_id, kind, message}`, bounded to 20,000 per run. | `widgets/workflow/src/model.rs:770-778`, `widgets/workflow/src/engine.rs:9`, `:266-276` |
| Stage agents are spawned through `noa-ipc`, not `+ctl`; the adapter sets `NOA_RESULT` itself to the attempt's `result.json`. | `widgets/workflow/src/adapters/ipc.rs:226-247`, `widgets/workflow/src/adapters/mod.rs:540-554` |
| That report path is `<stage worktree>/.noa/workflow/<node>-<attempt>/result.json`; the stage worktree is `R/runs/<run>/implementation` (Implement, PR) or `R/runs/<run>/<node>-<attempt>` (others). | `widgets/workflow/src/adapters/mod.rs:410-420`, `docs/WORKFLOW.md:211-214` |
| `request.md`, local input copies and every evidence file the agent names sit beside `result.json`; evidence paths must be relative to that directory. | `widgets/workflow/src/adapters/mod.rs:505-512`, `:1128-1144`, `:1238-1266` |
| The adapter receipt is `R/runs/<run>/jobs/<node>-<attempt>/receipt.json`; the captured diff is `changes.patch` beside it. | `widgets/workflow/src/adapters/mod.rs:225-246`, `:1091-1126` |
| Artifacts record absolute worktree paths and SHA-256 hashes; approval re-reads and re-hashes those worktree files. | `widgets/workflow/src/adapters/mod.rs:1206-1236`, `:1262-1265`, `docs/WORKFLOW.md:185` |
| Worktrees are not pruned by Workflow; cleanup is a manual Git operation. | `docs/WORKFLOW.md:325` |
| `+ctl spawn` defaults `NOA_RESULT` to `<cwd>/.noa/result-LABEL.md` only when the caller's env lacks it; `close --prune` moves reports to the main worktree's `.noa/`. | `crates/noa-app/src/ctl.rs:2402-2418`, `crates/noa-app/src/ctl/result.rs:1-8`, `docs/AGENT_WORKFLOW.md:293-295`, `:305` |
| The `noa-workflow` helper starts `serve` with its log at `$REPO/.noa/workflow-control.log`. | `skills/noa-workflow/scripts/wfc-helper.sh:77-78`, `:88`, `skills/noa-workflow/SKILL.md:36` |
| Today's `noa-factory` runs its own design → implement → review → verify loop through `+ctl` worker panes and keeps copied reports in a temp directory. | `skills/noa-factory/SKILL.md:13-15`, `:33`, `:46-79` |
| The Tasks → Workflow handoff is a private immutable JSON file `{schema_version, repo, task, task_key, title, objective}` in `<tasks root>/<repo key>/workflow-handoffs/`; Workflow turns it into a validated `TaskOrigin` and publishes `workflow-results/<run-id>.json` back. | `widgets/tasks/src/workflow_links.rs:23-31`, `:67-108`, `widgets/workflow/src/tasks.rs:43-70`, `:84-107`, `:143-197`, `docs/TASKS.md:68-81` |
| Readiness is `TaskGraph::is_ready`: Backlog/Todo, `runs::may_start`, no unsatisfied prerequisite; a prerequisite whose source is not loaded stays unsatisfied. Prerequisites (`blocked_by`) live in `workspace.json`, not in the task file. | `widgets/tasks/src/readiness.rs:166-170`, `:195-213`, `widgets/tasks/src/workspace.rs:23`, `:172` |
| Local task files are `<repo>/.noa/tasks/t-*.md` with `title`, `state`, comma-separated `labels`. | `widgets/tasks/src/local.rs:1-18`, `:93-101` |
| `workflow_links::scan` reads at most the 500 newest result references. | `widgets/tasks/src/workflow_links.rs:21`, `:155-183` |
| The workflow crate has no Tasks dependency and no date library; `libc` is a dependency of both crates. | `widgets/workflow/Cargo.toml:24-35`, `widgets/tasks/Cargo.toml:10-22` |
| Linux CLI tests isolate the data directory through `XDG_DATA_HOME`; on macOS the data dir cannot be redirected, so cross-platform tests call library functions with an explicit root. | `widgets/workflow/tests/control_cli.rs:41-44`, `:112-118` |

### Correction to the U3 premise

Workflow stage agents do **not** receive `<cwd>/.noa/result-LABEL.md`. That is
the `+ctl spawn` default for orchestrator workers. Workflow sets `NOA_RESULT`
itself (`adapters/ipc.rs:230`) to a path inside the stage worktree, and every
stage worktree is already under `R/runs/<run-id>/`. The files a Workflow-based
factory writes into the repository checkout's `.noa/` today are:

1. `.noa/workflow-control.log`, written by `wfc-helper.sh ensure-serve`
   (`skills/noa-workflow/scripts/wfc-helper.sh:77-78`);
2. `.noa/result-*.md` of `noa-factory`'s `+ctl` workers, which U1 removes by
   replacing those workers with Workflow stages.

What is missing is a durable, indexed copy: reports and evidence live inside
worktrees that a manual `git worktree remove` deletes, and nothing lists a
run's evidence by run ID. U3 addresses both.

## Shared decisions

- **One active run per repository stays.** The factory runs its units as
  consecutive Workflow runs. Parallel units are excluded (see Open questions).
- **No new dependency, no new process boundary inside a crate.** Tasks talks to
  Workflow only through the `workflow-control` binary and files, as Tasks
  already does through the Workflow helper (`widgets/tasks/src/live.rs:1120-1128`).
- **Durable start requests.** U1 adds `workflow-control start --request FILE`:
  the request file is written before submission and replayed unchanged
  afterwards, so a restart can never submit a second logical Start. U2 and the
  factory both use it.
- **Library-first tests.** Each new behaviour is a function taking explicit
  roots; CLI subprocess tests repeat the data-dir cases on Linux only, as
  `control_cli.rs` does.

## U3 — Per-run evidence bundle

### Design

After an attempt's report has been accepted or failed and its hashes revalidated
(`adapters/mod.rs:839`), `finish_job` copies the attempt's evidence into

```text
R/runs/<run-id>/evidence/<node-id>-<attempt>/
  bundle.json          index, written last (atomic)
  result.json          the accepted report bytes (sha256 = report_sha256)
  request.md           the request the agent received
  files/<relative>     each report file and check log, by its reported relative path
```

`bundle.json`:

```json
{
  "schema_version": 1,
  "run_id": "run-…", "node_id": "verify", "attempt": 1, "kind": "verify",
  "passed": true, "report_sha256": "…",
  "files": [
    {"path": "result.json", "sha256": "…", "bytes": 812, "source": "structured_agent_report"},
    {"path": "files/logs/test.txt", "sha256": "…", "bytes": 4096, "source": "agent_report",
     "criterion": "…", "argv": ["cargo", "test"], "exit_code": 0},
    {"path": "../../jobs/implement-1/changes.patch", "sha256": "…", "bytes": 2048,
     "source": "captured_git_diff"}
  ]
}
```

- Copies are made from the files whose hashes `validate_saved_evidence` has just
  checked; each copy is re-hashed and must equal the recorded hash.
- The captured diff is referenced, not copied: it is already under the run
  directory (`adapters/mod.rs:1106`). The path is relative to the bundle
  directory and is the only entry allowed to leave it, and only into
  `R/runs/<run-id>/jobs/`.
- Idempotent: an existing `bundle.json` with the same `report_sha256` is kept
  as is, so reopening a `Finishing` job (`adapters/mod.rs:641-655`) does not
  rewrite it.
- A bundle that cannot be written blocks finishing exactly like a failed diff
  capture: `finish_blocked` is set and the attempt stays Uncertain until
  reconciled (`adapters/mod.rs:863-877`). No success is reported without its
  bundle.
- Artifacts keep pointing at worktree files; approval revalidation is unchanged.
- New module `widgets/workflow/src/bundle.rs`: layout, `write_bundle`,
  `read_bundles(root, run_id)` (refuses symlinks, `..` outside the rule above,
  files over 8 MiB, mismatched hashes).
- `workflow-control paths [--repo PATH] [--run-id ID]` prints
  `{"protocol_version":1,"state_root":R,"run_dir":R/runs/ID}` (`run_dir` only
  with `--run-id`). It creates nothing and needs no controller.
- `workflow-control evidence [--repo PATH] --run-id ID` prints
  `{"protocol_version":1,"run_dir":…,"bundles":[…bundle.json contents with absolute paths…]}`
  without a controller, like `run` (`workflow-control.rs:215-229`).
- `wfc-helper.sh ensure-serve` writes its log to
  `<state_root>/workflow-control.log`, taking `state_root` from `paths`; it no
  longer creates `$REPO/.noa`.

### Files

- `widgets/workflow/src/bundle.rs` (new)
- `widgets/workflow/src/adapters/mod.rs` (`finish_job` and its tests)
- `widgets/workflow/src/lib.rs` (`pub mod bundle;`)
- `widgets/workflow/src/bin/workflow-control.rs` (`paths`, `evidence`)
- `widgets/workflow/tests/control_cli.rs` (Linux cases)
- `skills/noa-workflow/scripts/wfc-helper.sh`, `skills/noa-workflow/SKILL.md` (log location, line 36)
- `docs/WORKFLOW.md` (persistence table at `:199-214`), `docs/BOT.md` (CLI commands)

### Acceptance criteria

Run in `widgets/workflow` unless stated: `cargo test --manifest-path widgets/workflow/Cargo.toml --locked --no-default-features <name>`.

- **U3-1** An accepted passing Verify report is bundled with `result.json`,
  `request.md` and every check log, each hash equal to the artifact's.
  Check: `adapters::tests::accepted_report_is_bundled_under_the_run_directory`.
- **U3-2** A failed report is bundled the same way before the attempt becomes Failed.
  Check: `adapters::tests::failed_report_is_bundled_before_the_failure_is_saved`.
- **U3-3** An Implement bundle indexes `changes.patch` with source `captured_git_diff` and its recorded hash.
  Check: `adapters::tests::implementation_bundle_indexes_the_captured_patch`.
- **U3-4** Finishing the same job twice (restart in `Finishing`) leaves one identical bundle.
  Check: `adapters::tests::bundling_is_idempotent_across_restart`.
- **U3-5** After the stage worktree is deleted, `bundle::read_bundles` still returns every file with a matching hash.
  Check: `bundle::tests::a_bundle_survives_removal_of_the_stage_worktree`.
- **U3-6** A bundle write failure leaves the attempt Uncertain with `finish_blocked`, never Complete.
  Check: `adapters::tests::an_unwritable_bundle_blocks_completion`.
- **U3-7** `read_bundles` refuses a symlinked file, a path escaping the bundle (other than into `jobs/`), and a changed file.
  Check: `bundle::tests::bundle_listing_refuses_links_traversal_and_changed_files`.
- **U3-8** Every agent stage's report path is under `R/runs/<run-id>/` for every node kind.
  Check: `adapters::tests::report_paths_stay_under_the_run_directory`.
- **U3-9** (Linux) `paths` and `evidence` work without a controller and create no state.
  Check: `cargo test --manifest-path widgets/workflow/Cargo.toml --locked --no-default-features --test control_cli saved_runs::paths_and_evidence_work_without_a_controller`.
- **U3-10** Parser accepts `paths [--run-id]` and `evidence --run-id`, refuses `evidence` without `--run-id`.
  Check: `tests::parser_accepts_paths_and_evidence` (in `bin/workflow-control.rs`).
- **U3-11** The helper no longer writes into the repository: `! grep -n '\$repo/\.noa' skills/noa-workflow/scripts/wfc-helper.sh` exits 0, and `sh -n skills/noa-workflow/scripts/wfc-helper.sh` exits 0.

## U1 — `noa-factory` runs through Workflow

### Design

**Missing capability 1: start a run with a given definition without replacing
the saved draft.** `Intent::Start` gains

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
definition: Option<WorkflowDefinition>,
```

`prepare_start` (`runner.rs:1068-1116`) uses it in place of
`self.stored.definition` after requiring `definition.validate()` to be empty;
`freeze_assignments` still applies. The saved definition and store revision of
the editor are untouched by such a Start. Because `None` is not serialized, the
digest of every existing Start request is unchanged and saved receipts keep
replaying (`runner.rs:655-667`). Every existing `Intent::Start { .. }`
constructor gains `definition: None`.

**Missing capability 2: a durable, replayable Start from the CLI.**

```text
workflow-control start [--repo PATH] --request FILE
    (--objective-file FILE | --task-origin HANDOFF.json)
    [--definition FILE] [--max-effort EFFORT]
```

- `FILE` exists: it is read as a `CommandRequest` (8 MiB bound, same reader as
  `submit`, `workflow-control.rs:129-157`), must hold a `start` intent, and is
  submitted unchanged. The other options are not re-read. Output adds
  `"replayed": true`.
- `FILE` absent: read `status`, compose the request
  (`request_id = start-<unix-ms>-<pid>`, the observed version/run/planning
  expectations, objective, `origin_task`, `definition`), create `FILE` with
  `O_CREAT|O_EXCL|O_NOFOLLOW`, mode 0600, fsync file and directory, then
  submit. `EEXIST` falls back to the replay path.
- `--task-origin` reads the existing Tasks handoff through
  `workflow::tasks::read_handoff` (`widgets/workflow/src/tasks.rs:84-107`) and
  uses its objective and `TaskOrigin`; it excludes `--objective-file`.
- `--max-effort E` refuses (exit 1, `invalid_request`, no file written) when any
  agent stage of the definition to be used has provider `auto`, no effort, or an
  effort ranked above `E` in `AgentChoice::efforts(provider)`
  (`widgets/workflow/src/model.rs:47-52`). `E` must exist in that provider's
  ladder.
- Output and exit codes are those of `submit` plus `"request_file"`.
- New module `widgets/workflow/src/start.rs` holds composition, file creation,
  replay and the effort check as functions taking a `View` and a submit
  closure, so they are testable without a socket.

**The skill.** `skills/noa-factory/SKILL.md` is rewritten to delegate every
design/implement/review/verify step to Workflow runs and drops its own worker
procedure (`skills/noa-factory/SKILL.md:36-79`):

1. Setup as today (goal, criteria, `factory/<slug>` checked out, check command,
   baseline run by the orchestrator itself, loop limit). The factory directory
   is `<state_root>/factory/<slug>/` from `workflow-control paths` (U3).
2. Controller: `wfc-helper.sh ensure-serve`. Waits, answers and approvals follow
   `noa-workflow` (`skills/noa-workflow/SKILL.md:70-103`).
3. Definition: `definition.json` in the factory directory = the standard graph
   without the PR stage and its edge, agent assignments chosen per unit.
4. Spec run: one Workflow run whose objective is "write and commit
   `docs/specs/<slug>.md` with units, files, acceptance criteria"; started with
   `start --request <dir>/spec.start.1.json --objective-file … --definition …`.
5. Unit runs, one at a time: `start --request <dir>/<unit>.start.<n>.json`.
   At the approval wait, the orchestrator reads `workflow-control evidence
   --run-id` (U3), approves only when Review and Verify passed on the current
   target, then merges `noa-workflow/<run-id>` into `factory/<slug>` and runs the
   check command. A red check aborts the merge and starts attempt `n+1` with the
   failing log in the objective. Same failure twice → a re-sliced objective;
   three attempts → leave unmerged and record blockers.
6. Restart recovery: `ensure-serve`; for every request file in order, rerun the
   same `start --request` (replay) to get the `run_id`; `run --run-id` gives its
   state; a non-terminal current run on a deferred controller gets one `resume`
   command; a succeeded run whose branch is not an ancestor of `factory/<slug>`
   (`git merge-base --is-ancestor`) goes to the merge step. No other state file
   is kept.
7. Hard limits and finishing report keep their current content
   (`skills/noa-factory/SKILL.md:81-97`), minus worker-pane cleanup.

The description's "delegating every step to worker panes through the
noa-orchestration skill" becomes "through Workflow runs driven by
`workflow-control`". `docs/SKILLS.md:73` and `docs/AGENT_WORKFLOW.md:483`
change the same way.

### Files

- `widgets/workflow/src/runner.rs` (`Intent::Start`, `prepare_start`, its tests' constructors)
- `widgets/workflow/src/start.rs` (new), `widgets/workflow/src/lib.rs` (`pub mod start;`)
- `widgets/workflow/src/bin/workflow-control.rs` (`start`)
- `widgets/workflow/src/ui/mod.rs` (constructor at `:2465`)
- `widgets/workflow/tests/controller.rs` (constructors at `:289`, `:380`; socket test)
- `widgets/workflow/tests/control_cli.rs` (parser/help cases)
- `skills/noa-factory/SKILL.md`, `docs/SKILLS.md`, `docs/AGENT_WORKFLOW.md`, `docs/BOT.md` (CLI and intent table at `:165-178`)

### Acceptance criteria

`cargo test --manifest-path widgets/workflow/Cargo.toml --locked --no-default-features <name>` unless stated.

- **U1-1** A Start with a definition runs that definition; the saved definition and its revision are unchanged.
  Check: `runner::tests::start_with_definition_keeps_the_saved_draft`.
- **U1-2** A Start with an invalid definition is refused with no run and no receipt.
  Check: `runner::tests::start_with_invalid_definition_is_refused_before_a_run_exists`.
- **U1-3** A Start request without `definition` has the same digest as on the base commit (fixture bytes and digest recorded before the change).
  Check: `command::tests::start_request_without_definition_keeps_its_digest`.
- **U1-4** An existing request file is submitted byte-for-byte; no status read, no new ID.
  Check: `start::tests::existing_request_file_is_replayed_unchanged`.
- **U1-5** A new request file exists, fsynced, before the submit closure is called; a failed submit leaves the file.
  Check: `start::tests::request_file_is_written_before_submission`.
- **U1-6** `--task-origin` produces `origin_task` and objective identical to `read_handoff`, and refuses a handoff for another repository.
  Check: `start::tests::task_origin_handoff_fills_origin_and_objective`.
- **U1-7** `--max-effort` refuses `auto`, a missing effort, or a higher effort, and accepts equal or lower.
  Check: `start::tests::max_effort_caps_every_agent_stage`.
- **U1-8** Through a live socket, replaying the same request file after a lost reply yields one run and one receipt.
  Check: `cargo test --manifest-path widgets/workflow/Cargo.toml --locked --no-default-features --test controller start_replay_after_lost_reply_starts_one_run` (needs Unix socket binding).
- **U1-9** Parser: `start` requires `--request` and exactly one of `--objective-file`/`--task-origin`.
  Check: `tests::parser_requires_request_and_one_objective_source`.
- **U1-10** The skill no longer carries its own worker loop: `! grep -nE 'spawn --worktree|close --prune|noa retry' skills/noa-factory/SKILL.md` exits 0 and `grep -c 'workflow-control' skills/noa-factory/SKILL.md` prints a number ≥ 3.
- **U1-11** Skill packaging still passes: `python3 -I -B scripts/test_install_agent_skill.py`.
- **U1-12** Existing suites stay green: `cargo test --manifest-path widgets/workflow/Cargo.toml --locked` (native) and `--no-default-features`.

## U2 — Tasks → Workflow intake with a budget

### Design

A headless binary in the Tasks crate, `tasks-intake`, so readiness is the
existing `TaskGraph` and identity is the existing handoff:

```text
tasks-intake run  --repo PATH --workflow-control PATH --max-per-day N [--max-effort E]
tasks-intake list --repo PATH
```

State: `<tasks root>/<repo key>/factory-intake/` (`store::default_root`,
`store::repo_key`, `widgets/tasks/src/store.rs:25-40`):

- `ledger.json`: entries keyed by `task_key` (the serialized `TaskRef`, as in the
  handoff) with `task`, `title`, `queued_at`, `state`
  (`queued | submitted | started | withdrawn`), `handoff`, `request`, `run_id`,
  `started_day` (`YYYY-MM-DD`, local), `attempts`.
- `requests/<n>.json`: request files owned by `workflow-control start`.
- Guarded by an exclusive lock taken the way `runs::lock` does
  (`widgets/tasks/src/runs.rs:64`); written atomically.

`run`, in order:

1. Load local tasks (`local::Scan`, `widgets/tasks/src/local.rs:400-440`), the
   cached GitHub listing (`store::gh_cache`), `workspace.json` and the run log
   (`store::runs_log`, `runs::replay`); build `TaskGraph`. Pane facts are not
   available headless, so a task whose last Tasks run has `closed == None` is
   not a candidate (`widgets/tasks/src/model/types.rs:244`).
2. Candidates: local tasks with label `factory` (exact match) and
   `is_ready`. Code markers are not loaded, so a prerequisite on one stays
   unsatisfied and the task waits (`readiness.rs:195-213`).
3. Enqueue each candidate whose `task_key` is in neither the ledger nor any
   `workflow_links::scan` result (`workflow_links.rs:155-183`). Order: `queued_at`, then task id.
4. Recover `submitted` entries first: rerun `workflow-control start --request
   <saved path> --task-origin <saved handoff>`. `completed` → `started`
   (`run_id`, `started_day` = today); a refusal (`conflict`, `invalid_request`,
   `rejected` receipt) → file renamed to `<n>.refused.json`, entry back to
   `queued`; `outcome_unknown`/`unavailable` → stays `submitted` and this
   invocation starts nothing else.
5. Budget: count `started` entries with `started_day` == today. At `N`, stop.
6. Busy check: `workflow-control status`; a current run with an active stage
   means no start this time.
7. Head of queue: re-check readiness and label (else `withdrawn`); write the
   handoff with `workflow_links::handoff` (`workflow_links.rs:67-108`); save the
   entry as `submitted` with the next request path **before** calling
   `workflow-control start --request … --task-origin … [--max-effort E]`; apply
   step 4's outcome rules. At most one start per invocation.
8. Print one JSON object: queue, started entry, budget `{day, used, max}`,
   reason when nothing started.

Never started twice: a `task_key` leaves `queued` only through a recorded
request file whose outcome is resolved by replay (step 4); `started` and
`withdrawn` entries are never re-queued; a task with any Workflow result
reference is never queued, which also covers runs started from the Workflow
window. The local day uses `localtime_r` through `libc`, injected as a function
so tests fix the clock (the same call as `widgets/tasks/src/ui/dates.rs:20-28`,
which lives in the binary crate and is not reachable from the library).

### Files

- `widgets/tasks/src/intake.rs` (new), `widgets/tasks/src/bin/tasks-intake.rs` (new)
- `widgets/tasks/src/lib.rs` (`pub mod intake;`)
- `widgets/tasks/tests/intake_cli.rs` (new)
- `docs/TASKS.md` (a section on intake)

No workflow-crate file: U2 uses U1's `start --request --task-origin --max-effort`.

### Acceptance criteria

`cargo test --manifest-path widgets/tasks/Cargo.toml --locked <name>`.

- **U2-1** Only local tasks labelled `factory` that are ready are queued; Done/Canceled, unlabelled, GitHub and code tasks are not.
  Check: `intake::tests::only_ready_local_factory_tasks_are_queued`.
- **U2-2** An unresolved or unloaded prerequisite keeps a task out of the queue until it resolves.
  Check: `intake::tests::unresolved_prerequisite_keeps_a_task_out`.
- **U2-3** With `--max-per-day 1`, the second ready task waits; on the next local day it starts.
  Check: `intake::tests::budget_caps_starts_per_local_day`.
- **U2-4** A `submitted` entry is resolved by replaying its saved request file; the fake controller sees the same file twice and one start.
  Check: `intake::tests::submitted_entry_is_replayed_after_restart`.
- **U2-5** A refused start returns the task to the queue with a new request file; the refused file is kept.
  Check: `intake::tests::refused_start_requeues_with_a_new_request`.
- **U2-6** A task with a Workflow result reference is never queued.
  Check: `intake::tests::a_task_with_a_workflow_result_is_never_queued`.
- **U2-7** `outcome_unknown` keeps the entry `submitted` and blocks every other start.
  Check: `intake::tests::outcome_unknown_blocks_new_starts`.
- **U2-8** The handoff passed to Workflow is the one `workflow_links::handoff` writes (same `task`, `task_key`, objective).
  Check: `intake::tests::handoff_reuses_the_tasks_workflow_identity`.
- **U2-9** A task with an open Tasks agent run is not started.
  Check: `intake::tests::a_task_with_an_open_tasks_run_is_not_started`.
- **U2-10** Two concurrent intakes start at most one run for one task.
  Check: `intake::tests::concurrent_intakes_serialize_on_the_ledger_lock`.
- **U2-11** (Linux) Across three process invocations with a fake `workflow-control` script, the same task is started once.
  Check: `cargo test --manifest-path widgets/tasks/Cargo.toml --locked --test intake_cli restart_never_starts_a_task_twice`.
- **U2-12** Existing Tasks suite stays green: `cargo test --manifest-path widgets/tasks/Cargo.toml --locked`.

## U4 — KPI baseline

### Design

New module `widgets/workflow/src/metrics.rs`: `load(root) -> (Vec<Run>,
Vec<Skipped>)` reads every `R/runs/*/run.json` with the same bounds and
validation as `read_run` (`runner.rs:403-424`); unreadable runs are listed in
`skipped`, not fatal. `compute(&[Run]) -> Report` is pure.

Per run, from `run.events` (kinds emitted at `engine.rs:226`, `:386`, `:449`,
`:475`, `:489`, `:608`, `:639`, `:741`, `:872`, `:879`, `:915`, `:976`, `:1041`, `:1258`):

| Metric | Definition |
| --- | --- |
| `lead_time_ms` | When `run.state` is `succeeded`, `failed` or `canceled`: `at` of the last event − `run.started_at` (`engine.rs:216`). Otherwise `null`. |
| `rework_count` | Events of kind `repair`, `retry`, `retry_scheduled`, plus `retry_target` events not immediately followed (`seq + 1`) by a `retry` for the same node (`engine.rs:872-884` emits the pair; `:915` stands alone). |
| `first_pass_yield` | `null` when the definition has no Review or no Verify stage. When every Review and Verify node is `succeeded`: `rework_count == 0`. Otherwise `false` if the run is in a terminal state above, else `null`. |
| `approval_waits` | For each `approval_waiting` event of node N, the next event of N with kind `approved` or `approval_invalidated` closes it: `wait_ms = closing.at − waiting.at`. An `invalidated` or `canceled` event of N, or no later event, leaves it undecided: counted in `approval_pending` (with `since`), not in waits. |

Per task (grouped by `origin_task.task_key`): run IDs, lead time from the first
run's `started_at` to the last run's terminal event when the last run is
terminal, summed rework, first-pass yield of the first run, summed decided
approval wait. Runs without an origin are grouped under `null`.

Summary: run count, FPY rate (`true / (true + false)`), median lead time,
total rework, median decided approval wait.

CLI: `workflow-control metrics [--repo PATH] [--json]`. Without `--json`, an
aligned text table (one row per run, then the summary); with `--json`,
`{"protocol_version":1,"runs":[…],"tasks":[…],"summary":{…},"skipped":[…]}`.
No controller, no writes.

### Files

- `widgets/workflow/src/metrics.rs` (new), `widgets/workflow/src/lib.rs` (`pub mod metrics;`)
- `widgets/workflow/src/bin/workflow-control.rs` (`metrics`)
- `widgets/workflow/tests/control_cli.rs` (Linux case)
- `docs/BOT.md` (CLI commands)

### Acceptance criteria

Fixture runs are produced by driving `Engine::handle` with real inputs (as the
engine tests do, e.g. `engine.rs:2049`), not hand-written event lists, so the
event kinds are the engine's own.
`cargo test --manifest-path widgets/workflow/Cargo.toml --locked --no-default-features <name>`.

- **U4-1** A run that succeeds with no retry: lead time = last event − start, rework 0, FPY true.
  Check: `metrics::tests::clean_run_has_lead_time_and_first_pass_yield`.
- **U4-2** A run with an automatic repair after a failed Verify: rework 1, FPY false.
  Check: `metrics::tests::repair_counts_as_rework_and_breaks_first_pass_yield`.
- **U4-3** A manual retry that adopts the target (`retry_target` + `retry`) counts 1; a changed-target retry (`retry_target` alone) counts 1.
  Check: `metrics::tests::retry_target_pairs_count_once`.
- **U4-4** A transient failure with `retry_scheduled` counts 1.
  Check: `metrics::tests::scheduled_retry_counts_as_rework`.
- **U4-5** Approval wait = `approved.at − approval_waiting.at`; an invalidated approval yields two waits; an open wait is pending only.
  Check: `metrics::tests::approval_wait_pairs_waiting_with_the_decision`.
- **U4-6** A run still running has `lead_time_ms: null` and `first_pass_yield: null`.
  Check: `metrics::tests::an_unfinished_run_has_no_lead_time`.
- **U4-7** Runs group by `origin_task.task_key`; task lead time spans first start to last terminal event.
  Check: `metrics::tests::runs_group_by_origin_task`.
- **U4-8** A corrupt or linked `run.json` is listed in `skipped` and does not hide valid runs.
  Check: `metrics::tests::unreadable_runs_are_skipped_not_fatal`.
- **U4-9** (Linux) `metrics --json` over saved runs exits 0, prints the documented shape, and creates no state.
  Check: `cargo test --manifest-path widgets/workflow/Cargo.toml --locked --no-default-features --test control_cli saved_runs::metrics_reads_saved_runs_without_a_controller`.
- **U4-10** Parser accepts `metrics [--json]`, refuses `--run-id`/`--file` with it.
  Check: `tests::parser_accepts_metrics`.

## File overlaps and order

| File | Units |
| --- | --- |
| `widgets/workflow/src/bin/workflow-control.rs` | U3, U1, U4 |
| `widgets/workflow/src/lib.rs` | U3, U1, U4 |
| `widgets/workflow/tests/control_cli.rs` | U3, U1, U4 |
| `docs/BOT.md` | U3, U1, U4 |
| `skills/noa-workflow/*` | U3 only |
| `widgets/tasks/*`, `docs/TASKS.md` | U2 only |

Merge order: **U3 → U1 → U2**, with **U4** merged after U3 at any point.

- U1 needs U3: the skill uses `paths` (factory directory) and `evidence`
  (approval decision).
- U2 needs U1: it calls `start --request --task-origin --max-effort`.
- U4 depends on nothing; it shares only the CLI dispatch, module list, CLI
  tests and `docs/BOT.md` with U3/U1. Each later unit rebases onto the merged
  earlier ones; the overlaps are additive (new match arms, new `mod` lines, new
  test functions, new doc rows).

All four can be implemented in parallel; only merging follows the order.

## Excluded

- Running several Workflow runs of one repository at once.
- A scheduler, launch agent or loop that invokes `tasks-intake` periodically;
  the factory, a person or an external timer calls it.
- Bundling `tasks-intake` into `Noa.app` or the Linux tarball
  (`scripts/bundle-macos.sh`, `scripts/package-linux.sh` touch release signing).
- Capturing agent pane transcripts; "logs" are the check logs and report files
  agents write, plus the controller log.
- Moving approval revalidation from worktree files to bundle copies.
- Changing `+ctl spawn`'s `NOA_RESULT` default for non-Workflow workers.
- Persisting the budget; it is given on each `tasks-intake run`.
- Any GUI change beyond the `definition: None` constructor.

## This design is wrong if

- A Workflow stage agent writes its report anywhere other than
  `job.report` under `R/runs/<run-id>/`. Cheap check before U3: U3-8.
- A refused Start can leave a receipt that a later replay returns as
  `completed`. Cheap check: U1-2 asserts no receipt after refusal, matching
  `runner.rs:676-678`.
- Agents in stage worktrees cannot read the definition-less request at
  `request.md` after U1 (no change intended; U1-12 runs the existing suites).

## Open questions

1. **Sequential units.** One active run per repository
   (`runner.rs:1080-1086`) makes factory units consecutive; today's factory
   builds up to three at once (`skills/noa-factory/SKILL.md:52`). Default:
   accept sequential runs. The alternative, a Workflow state root per factory
   worktree, changes the controller's repository identity and needs its own spec.
2. **Failed counts as terminal for lead time.** A Failed run can still be
   retried. Default: `failed` is terminal for U4 as of the snapshot read, and the
   reported `state` says so.
3. **Who approves in the factory.** U1 has the orchestrator approve after
   reading the evidence bundle. A human-only approval would stop unattended
   operation. Default: orchestrator approves; the finishing report lists every
   approval with its run ID and digest.
4. **Tier meaning.** "Optionally the agent tier" is implemented as a cap
   (`--max-effort`) on the efforts of the definition being started; it does not
   rewrite assignments, and it refuses `auto` providers. Default: cap. A setter
   that rewrites efforts per tier would need the `+ctl` tier table
   (`crates/noa-app/src/ctl/worktree.rs:60-70`), which the workflow crate cannot
   depend on without a `Cargo.lock` change.
5. **Label spelling.** Exact, case-sensitive `factory`. Default: exact.
6. **`tasks-intake` distribution.** Built from source only; shipping it needs
   changes to the bundle scripts that sign the app. Default: not shipped.
