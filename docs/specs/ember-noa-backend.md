# Ember on Noa orchestration: Design memo

| | |
|---|---|
| slug | ember-noa-backend |
| status | draft (design only, 2026-11-29). No code yet. No owner sign-off |
| owner | simota |
| as-of | 2026-11-29 (HEAD 78807fe9, branch `main`) |
| crates | `widgets/ember` (its own Cargo workspace); reads `crates/noa-ipc`, `crates/noa-config` |
| request | 「Emberウィジェットのモデルの設定があるがこれはclaude, codex, agyから選べるようにする。裏側の仕組みはNoaのペインで+ctlやorchestration機能などを利用する前提。dotsのようなフロントエンドでbackendはNoaのオーケストレーションという形。」 plus 「Emberのアイコンは実際のEmberの画像を利用する」 (use `site/assets/ember.webp`). |

Statements about today's code were read at HEAD 78807fe9. Statements this memo could not check are marked **[unverified]** and are listed as probes (P1 … P5) that must run before the code they gate. CLI flags were read from `--help` of `claude` 2.1.332, `codex-cli` 0.172.0 and `agy` 1.5.19 on this machine (2026-11-29).

## Agreed with the requester (2026-11-29)

| # | Agreement |
|---|---|
| A1 | The OpenAI Responses API backend is **removed**. Every response comes from an agent CLI running in a Noa pane. No API key, no `curl` transport. |
| A2 | Conversation: **one long-lived pane per scope**. Document and research requests: **one disposable pane per request**. |
| A3 | **Ember owns the context** (history, memories, scope isolation) and builds every brief. The agent is an executor; its own session memory is never relied on. |
| A4 | Results come back through a **reply file** (the Discussion pattern), never by reading the screen. |
| A5 | Permissions are **operated by Ember (the orchestrator) according to the task tier**. No per-request user confirmation. |
| A6 | Agent panes live as floats on a dedicated **board tab**, so the user can look in. |
| A7 | Stop maps to interrupting or closing the pane. The existing `uncertain` state is kept for outcomes Ember cannot confirm. |
| A8 | The avatar is the real Ember (the white ghost), from `site/assets/ember.webp` (130×132). No higher-resolution source exists. |

## L0: Vision

- Problem: Ember's settings take a free-text OpenAI model name (`widgets/ember/src/model.rs:195-207`, default `gpt-5-mini`) and need an OpenAI API key, while every other agent surface in Noa runs claude / codex / agy in panes with the user's existing CLI logins. Ember is also tool-less (`tools: []`, `docs/EMBER.md` "What the model can access"), so it cannot look at the project it is asked about.
- Job to be done: the user talks to Ember as today (dots-like conversation, Activity, Memory). In Settings they pick **claude, codex or agy**. Ember turns each request into work for that agent in a Noa pane, sized to the task, and shows the result in the conversation or Activity.
- Success definition: with Noa's control server enabled and claude logged in, pick `claude` in Settings, ask a question in a project scope → a float appears on the Ember board, the answer appears in the conversation, and the run in Activity records agent `claude`, its model, its effort and its tier. Asking for a document produces a Markdown artifact from a second, disposable float that closes when the run completes.

## Today's seams (read at HEAD)

- `Backend` trait (`widgets/ember/src/backend.rs:46-52`): `complete(&CompletionRequest, &AtomicBool) -> Result<Completion, BackendError>`, with `Canceled / Failed / Uncertain`. The service calls it on a thread per run (`widgets/ember/src/service.rs:357-402`) and commits the result in `complete` (`:404-496`). Lanes: 1 foreground + 2 background (`docs/EMBER.md`, Limits).
- `OpenAiBackend::available()` is the "connected" signal (`service.rs:577-589`, `:662`) shown as `View.backend_available`.
- `context::build` turns scoped history + memories + frozen sources into the JSON input; `context::instructions` (`widgets/ember/src/context.rs:152-165`) tells the model it "cannot execute commands, access undisclosed files, browse".
- Store: `SCHEMA_VERSION = 1` (`model.rs:3`); `Settings`, `Run` and the manifest are `deny_unknown_fields`, and a version mismatch is a visible error, never a silent reset (`store.rs:262`, `model.rs:270`).
- Precedent for the new backend: `widgets/discussion/src/live/` opens a board tab, spawns claude/codex/agy as interactive floats through the login shell, pastes briefs, watches reply files, and maps `Panel.agent.state` (`running / permission / input / finished / error`, plus `blocked`) to engine states (`runner.rs:278-335`, `:1103-1135`, `:1446-1497`). Its `Noa` trait (`live/ipc.rs:96-124`) hides `noa_ipc::Client`, so the runner is tested against a fake Noa. `noa +ctl` uses the same `noa_ipc::Client` (`crates/noa-app/src/ctl.rs:26`).
- Agent choice: `AgentKind` / `AgentSetup` / `AgentKind::flags` (`widgets/discussion/src/model/types.rs:93-235`).
- Per-tab auto approval: `SpawnParams.auto_approve` is accepted on `noa.newTab` only (board tabs included), refused on splits and floats (`crates/noa-ipc/src/protocol.rs:877-883`, `server.rs:1858-1865`). Noa answers edit/read dialogs only; Bash dialogs and dialogs offering `No` first stay with the user (`docs/specs/auto-approve-mode.md`, 2026-11-18 revision).
- Control server defaults: `server_enable = false`, `server_scopes = "read"` (`crates/noa-config/src/lib.rs:1341-1345`). Discussion needs `read,control,input` and says so (`live/ipc.rs:164-183`).

## Decisions

| # | Decision | Why |
|---|---|---|
| D1 | Keep the `Backend` trait as the service seam and replace `OpenAiBackend` with **`NoaAgentBackend`**. Delete `curl`, credential and Keychain code (`backend.rs` transport, `docs/EMBER.md` "Open and connect"). | The service's lanes, receipts, cancel and uncertain handling already work against the trait and are tested with `FakeBackend` (`service.rs:744-790`). Swapping the implementation keeps those guarantees and their tests. |
| D2 | `CompletionRequest` gains `kind: RunKind`, `scope: Scope`, `run_id`, and the resolved **`Plan { agent, setup, tier }`**; `model: String` goes. `Completion` drops token counts and gains `agent`, `setup`, `pane_id: Option<u64>`. | The backend must know the scope (which pane, which cwd), the run (reply path) and the tier (permissions). Token counts are not observable from an interactive CLI. |
| D3 | `Settings` becomes `{ agent: AgentKind, notifications: bool }`. Model and effort are **not** user settings; Ember picks them per tier (D4). | A1/A5: the user picks the agent; sizing to the task is the orchestrator's job, as in `noa-orchestration` ("each on a model tier sized to its task"). An override can be added later as optional fields without a schema bump (open question Q1). |
| D4 | **Task tiers**, resolved by the service, never by the agent: <br>• **T0 Converse** (`RunKind::Conversation`): read-only, light model. <br>• **T1 Produce** (`Research`, `Document`): read-only, standard model. <br>• **T2 Change** (new `RunKind::Change`): writes in a dedicated git worktree, strong model, auto approval on. <br>The tier → (model, effort) table is a constant per `AgentKind`, chosen from `AgentKind::models()` / `efforts()`. | A5. Tiers make the permission a function of the run kind, so a brief cannot raise its own permissions. A constant table is reviewable and testable; the exact names are fixed in the build after P5. |
| D5 | T2 runs are created two ways: the user's explicit 「変更を依頼」 entry, or a **delegation** the T0 agent returns in its reply (D7 `delegate`). The service validates a delegation (project scope with a Git repository, objective ≤ `MAX_TEXT_BYTES`, at most one pending T2 per scope) and starts it **without asking** (A5). Each started T2 posts an Activity card stating that Ember started a change, and in which worktree. | A5 says Ember operates permissions by tier without a confirmation step. Showing the decision keeps it visible and stoppable. Limiting it to one pending T2 per scope bounds what a misbehaving conversation can trigger. |
| D6 | **Pane topology**: one **read board** per service (`noa.newTab` `board: true`, `autoApprove: false`) holding T0 and T1 floats, and one **change board** opened on the first T2 with `autoApprove: true`. Floats are labeled `ember:<scope-short>:<kind>`. A T0 pane lives until its scope's context generation changes, its idle timeout runs out (Q2), or the service stops. T1 and T2 panes close when their run completes or fails. The board limit (20 floats, `BOARD_CAPACITY`) is checked through `max_children`. | Auto approval is per tab (protocol.rs:877-883), so tiers with different approval needs must live on different tabs. Restarting the T0 pane when memories are edited or deleted keeps the guarantee that deleted information leaves future context (`docs/EMBER.md`, Memory). The CLI's own session would otherwise still hold it. |
| D7 | **Reply contract.** For each turn, the service writes `runs/<run-id>/brief.json` (the existing `context::build` input plus objective and tier rules) and pastes one line: read the brief at PATH, then write the reply at `runs/<run-id>/reply.json`. The reply is `{"schema":1,"text":"<markdown>","delegate":null \| {"objective":"…"}}` with `deny_unknown_fields`. It is taken in when it parses **and** the pane reports `input` or `finished`, or when its bytes stay unchanged for Discussion's settle time. The service then validates it and commits it through the existing `complete` path. | A4. A JSON envelope makes "complete" decidable and carries `delegate` (D5). A malformed or oversized reply is `Failed`, never a truncated success (`docs/EMBER.md`: no pretending). Briefs are files, so the paste is one short line and never hits `MAX_SEND_TEXT_BYTES`. |
| D8 | **Permissions per CLI and tier** (to be confirmed by P1–P3): <br>• claude T0/T1: `--permission-mode dontAsk` with `--allowed-tools` limited to read tools plus `Write` on `runs/<id>/`, `--add-dir <run dir>`. T2: `--permission-mode auto`. <br>• codex T0/T1: `-C <run dir> -s workspace-write -a never` (the sandbox can read the project but write only the run dir). T2: `-C <worktree> -s workspace-write -a never --add-dir <run dir>`. <br>• agy T0/T1: `--mode plan`; T2: `--mode auto`. **[unverified: what plan mode allows]** <br>A prompt that still reaches the user (`blocked` / `permission`) puts the run in 要確認, and its card opens the pane. Ember never types answers into dialogs other than the folder-trust answer of claude and agy, in any scope (the owner's decision, 2026-12-06). | A5 is met by choosing modes at launch. The tab's auto approval only covers what Noa already recognizes. Typing into arbitrary dialogs would be a new, unreviewed approval engine, so it is ruled out. |
| D9 | **T2 isolation**: `git worktree add --detach <Ember data dir>/worktrees/<repo key>/<run-id>` from `HEAD` (moved out of the user's checkout after the T2 review; originally `<repo>/.noa/ember/<run-id>`), the way Verify makes one per verifier (`widgets/verify/src/worktree.rs`). The worktree is kept after the run, and its Activity card offers 「差分を開く」 and 「Workflow に引き継ぐ」 (the existing handoff). Ember never merges, commits to the user's branch or pushes. | "Writes allowed" stays reviewable: the user's working tree is never touched, and the existing Workflow handoff remains the path to a PR. |
| D10 | **Connection and readiness** replace `OpenAiBackend::available()`. `RefreshBackend` (re)connects to the control server as Discussion does (config bind/port + token, scopes `read,control,input`, `supports_board_tab`) and probes the installed agents through the login shell, the way Tasks' `installed.rs` does. `View` reports `{ noa: Ready \| ServerOff \| ScopesMissing \| Unreachable, agents: [installed kinds] }`. Settings shows the exact config lines to add (`server-enable = true`, `server-scopes = read,control,input`) instead of the API key text. | The server is off by default, so this is the new first-run step. It must be explained where the API key used to be. |
| D11 | **Cancel / uncertain**: cancel on a queued run unchanged; on a running T1/T2, send Ctrl-C, then close the pane after a grace period; on T0, send Ctrl-C and keep the pane. The run is `Canceled` only once the pane reports `input`/`finished` or is gone; otherwise it stays `CancelRequested`. A lost control connection or a vanished pane before a valid reply makes the run `Uncertain`. A service restart re-lists the board: a run whose pane is gone becomes `Uncertain` (unchanged rule: never replayed automatically). | A7 and the existing recovery contract (`docs/EMBER.md`, Service and recovery). |
| D12 | **IPC adapter**: Ember gets its own `src/agent/ipc.rs` (a `Noa` trait + `IpcNoa`), adapted from `widgets/discussion/src/live/ipc.rs`, with `noa-ipc` and `noa-config` as path dependencies, as in `widgets/discussion/Cargo.toml`. `AgentKind`/`AgentSetup` are copied into `src/agent/kind.rs`. **No shared crate, and no byte-identical copy.** | The five existing `live/ipc.rs` files already differ from each other (209–500 diff lines from Discussion's). Each widget adapts the adapter, and `docs/specs/auto-assign.md` D3 records the no-shared-crate rule. |
| D13 | **Avatar**: copy `site/assets/ember.webp` to `widgets/ember/assets/ember.webp`, `include_bytes!` it, decode it with `image-webp = "0.2"` (already used by `widgets/verify` and `widgets/widget-host`) into straight-alpha RGBA, upload it once as an `ImageId`, and draw it with `noa_gpui_core::widgets::Image` at the current 44 pt (`ui/style.rs:70-81` replaced). The source is 130×132, which covers 88 px at 2×. A decode failure falls back to an accessible label, never a panic. | A8. The current avatar is a hand-drawn orange flame SVG, not Ember. The decoder is already vetted elsewhere in the repo. |
| D14 | **Schema v2** with an explicit v1→v2 migration on load: `Settings.model` → `agent = claude`; `Run.model` (string) kept as `legacy_model` for display; new `Run` fields `agent`, `setup`, `tier`, `pane_id`, `worktree` are `#[serde(default)]`. The v1 manifest is kept as `state.v1.json` until the first v2 commit succeeds. | The store refuses unknown versions by design, so an upgrade with no migration would show existing users an error. |

## L1: Flow

```
UI ──Command──▶ service ──enqueue──▶ lane thread
                   │                     │ NoaAgentBackend::complete
                   │                     ├─ plan = tier(kind) → agent, setup, flags
                   │                     ├─ write runs/<id>/brief.json
                   │                     ├─ ensure board (read | change) and pane
                   │                     │     T0: reuse scope pane / T1,T2: spawn float
                   │                     ├─ paste "read brief → write reply" + Enter
                   │                     ├─ wait: reply.json valid ∧ agent idle
                   │                     │        | cancel | pane gone | timeout
                   │                     └─ Completion{text, delegate?, agent, setup, pane}
                   ◀──────── Finished ────┘
   commit (existing path) ─▶ delegate? ─▶ enqueue RunKind::Change (D5)
```

The lane thread keeps one control connection per service (Discussion's reconnect-with-backoff), shared by the lanes behind a mutex. Pane state comes from the `StateChanged` subscription, as in Discussion's runner.

Timeouts: T0 10 min, T1 30 min, T2 60 min of no reply (they replace the 180 s network bound). A timeout makes the run `Uncertain`, and the pane is left open for inspection.

## Code change map

| File | Change |
|---|---|
| `widgets/ember/src/backend.rs` | Keep the trait, `BackendError` and the types (D2). Delete the OpenAI transport, credential and curl code and their tests. |
| `widgets/ember/src/agent/{mod,ipc,kind,plan,pane,reply}.rs` (new) | `NoaAgentBackend`, the `Noa` trait + IPC adapter (D12), `AgentKind`/`AgentSetup` (D3), tier table + flags (D4, D8), board/pane manager (D6, D11), reply parse/validate (D7). |
| `widgets/ember/src/model.rs` | `SCHEMA_VERSION = 2`, `Settings`, `Run` fields, `RunKind::Change`, `View` readiness (D10, D14). |
| `widgets/ember/src/store.rs` | v1→v2 migration (D14). |
| `widgets/ember/src/service.rs` | Readiness instead of `OpenAiBackend::available()`, delegation handling (D5), restart re-listing (D11). |
| `widgets/ember/src/context.rs` | New `instructions` per tier: no longer "cannot execute commands"; states the brief/reply protocol and the tier's limits. |
| `widgets/ember/src/handoff.rs` | Allow handoff from a T2 run's worktree (D9). |
| `widgets/ember/src/ui/{views,style,thread}.rs` | Agent picker (3 choices, installed ones enabled), setup guidance (D10), 「変更を依頼」 entry, T2 card (worktree, 差分, 引き継ぎ), 要確認 card that opens the pane, avatar (D13). |
| `widgets/ember/Cargo.toml`, `Cargo.lock` | `noa-ipc`, `noa-config` (path), `image-webp = "0.2"`. |
| `widgets/ember/assets/ember.webp` (new) | Copy of `site/assets/ember.webp`. |
| `docs/EMBER.md` | Rewrite "Open and connect", "What the model can access", the limits table, and the screenshots note. |
| `docs/FEATURES.md` | Ember entry: agents via Noa panes. |

## Probes (run before the code they gate)

| # | Question | How | Gates |
|---|---|---|---|
| P1 | Does claude `--permission-mode dontAsk` with `--allowed-tools Read Glob Grep "Write(<run dir>/**)"` let an interactive session read the project and write only the reply, with no prompt? | Interactive claude in a Noa float on a scratch repo: ask it to write the reply and also to edit a project file and run `ls`. | D8 claude T0/T1 |
| P2 | Does codex `-C <run dir> -s workspace-write -a never` read files outside cwd and refuse writes outside it, interactively? Do user `config.toml` rules (`approval_policy`, `.rules`) override it, as auto-assign found for `codex exec`? | Same harness; repeat with a permissive `config.toml`. | D8 codex |
| P3 | What does agy `--mode plan` allow (writes? shell?), and can it write the reply file? Does `--mode auto` still prompt? | Same harness. If plan mode cannot write the reply, agy T0/T1 needs another way. | D8 agy |
| P4 | Does a long-lived claude/codex/agy pane accept a second pasted brief after it reports `input`, without leftover dialogs? | Paste 3 briefs in a row into one float, using Discussion's paste-readiness check. | D6 T0 reuse |
| P5 | Which model/effort pairs from `AgentKind::models()` work for each tier on this machine's logins? | Start each pair once. | D4 table |

### Probe results (2026-11-29, claude 2.1.332 / codex-cli 0.172.0 / agy 1.5.19)

D8 as first written did not hold. Findings, run as interactive Noa floats on a throwaway repo:

| CLI | T0/T1 form that held | Finding |
|---|---|---|
| claude | `--restricted --permission-mode dontAsk --allowed-tools Read Glob Grep "Edit(//<abs run dir>/**)" --add-dir <run dir>` | `Write(<run dir>/**)` does not grant Write (file-write rules are `Edit(//abs/**)`). Without `--restricted`, a user setting `sandbox.autoAllowBashIfSandboxed` gives Bash, which wrote the project. `--restricted` shows a one-time onboarding dialog and drops WebFetch. Reply written, project edit refused, no shell, no prompt. |
| codex | **none** | User `~/.codex/rules/*.rules` `decision="allow"` commands (e.g. `gofmt -w`) run outside the sandbox under both `-s workspace-write` and `-s read-only` with `-a never`, and wrote the project. No CLI flag disables rules in interactive codex 0.172.0. Default workspace-write also makes `/tmp` and `$TMPDIR` writable (`-c sandbox_workspace_write.exclude_slash_tmp=true -c sandbox_workspace_write.exclude_tmpdir_env_var=true` removes them). |
| agy | `--mode plan --settings '{"permissions":{"allow":["write_file(<run dir>)"],"deny":["command(*)","write_file(<project>)"]}}'` | `--mode plan` alone prompts for the reply write, edits and shell. With the settings above: reply written, edit and shell refused, no prompt. Whether `--settings` merges with or replaces the user's own lists is **[unverified]**. `--mode auto` (T2 candidate): no prompts for edits, shell or writes outside the workspace; `git commit` failed in its sandbox (the user's included gitconfig is unreadable). |

- **Decision (requester, 2026-11-29): codex T0/T1 runs with `-C <run dir> -s workspace-write -a never` plus the two `exclude_*tmp*` overrides, and Ember snapshots the project's git state (HEAD, porcelain status, hashes of dirty/untracked files) before each turn and compares it after. Any change fails the run as 要確認, naming the changed paths. The same check runs for claude and agy.** Run dirs stay under Ember's data dir, never `/tmp` or `$TMPDIR`.
- **Decision (requester, 2026-11-29, after the T2 review): T2 agents are not confined by an OS sandbox.** Delegated T2 runs still start without confirmation (A5). Ember compares the shared Git area (`config`, `hooks/`, refs and `packed-refs`, the worktree registry) and the user's checkout before and after each T2 turn; any change is 要確認. Writes outside the repository (home directory, other paths) are not prevented or detected, and `docs/EMBER.md` and Settings say so. T2 worktrees live under Ember's data directory, not inside the user's checkout, so nothing is written into the checkout.
- P4: a long-lived claude pane took 4 briefs and codex 3, each turn ended cleanly with no leftover dialog. Pasting with `--new-run` adds a `[noa-timeline …]` header that agents try to act on; Ember's paste must not add it.
- P5: every model in `AgentKind::models()` started for all three CLIs (print mode).
- Dialogs D8 did not budget for: agy's per-directory trust prompt, and claude `--restricted`'s first-run onboarding dialog.
- Trust answers persist in user config (`~/.claude.json`, agy `trustedWorkspaces`): one entry per T2 worktree path if each run gets a new path.
- Not probed: claude `--permission-mode auto` and codex for T2.

## Tests

- Unit (no Noa): tier table and flags per kind (D4/D8), reply parsing (valid / partial / oversized / unknown fields / delegate rules), the v1→v2 migration from a fixture of today's `state.json`, and the readiness mapping.
- Backend against a **fake `Noa`** (the Discussion pattern): T0 pane reuse and restart on a generation change; T1 spawn → reply → close; cancel → `CancelRequested` → `Canceled`; pane vanished → `Uncertain`; connection lost → reconnect; board full → actionable error; delegation → exactly one T2.
- The existing service tests keep `FakeBackend` and must pass unchanged, apart from the `CompletionRequest`/`Completion` fields.
- Native snapshot: the avatar renders from the webp (`tests/native_snapshots.rs`), plus a Settings page with the agent picker and the server-off guidance.
- Manual (P1–P5 plus the L0 success definition) with a real Noa; recorded in `docs/EMBER.md` "Development and validation".
- Checks: `cargo test --manifest-path widgets/ember/Cargo.toml --locked` (with and without `--no-default-features`), `scripts/verify.sh --full`.

## Build order

1. P1–P5 (findings appended to this memo).
2. Model + migration (D14) and `Settings` (D3), with the API backend still compiled.
3. `agent/` module against the fake `Noa`. Swap the service to `NoaAgentBackend` and delete the OpenAI code (D1).
4. Tiers T0/T1 end to end. Then T2 with the worktree and delegation (D5, D9).
5. UI: agent picker, readiness, cards, avatar (D13).
6. Docs and snapshots.

## Open questions

| # | Question | Default if unanswered |
|---|---|---|
| Q1 | Should Settings also take a per-agent model/effort override? | No. Tiers only (D3). |
| Q2 | Idle timeout for a T0 pane? | 30 min, then close; the next message respawns it with full context (A3 makes this lossless). |
| Q3 | Should `.noa/ember/` worktrees be cleaned on run deletion? | Yes, when the worktree has no uncommitted changes; otherwise keep it and say so. |
