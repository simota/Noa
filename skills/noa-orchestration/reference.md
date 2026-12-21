# `Noa +ctl` reference

Run as `"$NOA_BIN" +ctl <command> [options]` (live flag usage: `"$NOA_BIN" +ctl --help`).
Noa sets `NOA_BIN` and `NOA_SURFACE_ID` in every pane; when codex drops the
latter, `+ctl` finds the pane from its parent processes, the listing, or the
`NOA_CALLER=<$CODEX_THREAD_ID>` written in the command on its screen. Pane IDs are strings in
JSON (`"paneId":"7"`) and plain integers on the CLI. Put `--` before any text
starting with `--`.

Config required in `~/.config/noa/config`:
```conf
server-enable = true
server-scopes = read,control,input
```

## Command contracts & JSON shapes

### `self` / `ls [--children]`
One JSON panel per line:
```jsonc
{
  "paneId": "7", "surfaceId": "0x...", "label": "api", "parentPaneId": "1",
  "process": "claude", "cwd": "/repo", "busy": false, "attention": false,
  "agent": {"kind": "claude", "state": "input", "detail": "", "seq": 7, "blocked": "question"},
  "exit": {"code": 0},
  "spawn": {"argv": ["claude", "--model", "sonnet"], "startedAt": 1763700000}
}
```
- `busy` reflects shell OSC 133 only (`false` for direct agent spawns); judge
  agent activity from `agent.state` and `agent.seq` (monotonic per pane).

### `spawn [options] [-- COMMAND...]`
Prints `{"paneId":"…","cwd":"…","result":"…"}` (+ `worktree`, `branch`, `tier`,
`ready`, `screen`, `sent`, `recovered` as applicable).
- **Key options**: `--worktree` (needs `--label` `[A-Za-z0-9._-]`, refuses `--cwd`,
  creates `<main>-wt/LABEL` on `orch/LABEL` from `HEAD`), `--tier light|standard|deep`
  (only for `claude|codex|agy`; refused if model/effort flags already given),
  `--cwd DIR`, `--env K=V`, `--label TEXT` (not `board:*`), `--ready SECS`,
  `--task TEXT | --task-file F` (implies `--ready 30` + wait options),
  `--max-children N` (default/max 20), `--no-board` (max 8 floats), `--focus`,
  `--no-wait-after`.
- **Result file**: reserves `<cwd>/.noa/result-LABEL.md` (with `.noa/.gitignore`
  of `*`) and exports `NOA_RESULT`. With `--worktree`, `<cwd>` is the worktree.
- **Lost answer**: retries `ls` briefly; prints `"recovered":true` if a unique
  matching child appeared, otherwise exits 3 (check `ls --children` before retry).
- `COMMAND` runs without a shell; for pipelines use `-- sh -c '…'`.

### `send PANE [--enter] [--raw] [--replace] [--wait [wait opts]] [--answer] [--queue] [--new-run] [--any-pane] [--] TEXT|-`
- Pastes `TEXT` (or stdin `-`, max 250 KiB JSON-encoded); `--enter` sends Enter
  150 ms later. `--raw` sends raw keystrokes (e.g. `--answer --raw 2` or `$'\e'`).
- `--new-run` registers a board timeline run and prepends `[noa-timeline …]`;
  incompatible with `--answer`, `--raw`, `--queue`, `--replace`.
- Without `--wait`: prints `{"paneId":"…","seq":N}` (pass as `wait --after`).
- With `--wait`: subscribes first, prints `resume with: wait N --after SEQ` on
  stderr once typed, then emits wait lines.
- Refused (exit 1) before typing when pane is `permission`, `blocked:"question"`
  (lift with `--answer`), `running` (lift with `--queue`; lines gain
  `"queued":true`), exited, or bracketed paste not enabled within 15 s.
- `--replace` clears the input line before typing (refused with `--answer`).

### `wait PANE...|--children [--after SEQ | --after PANE=SEQ ...] [--for LIST] [--all] [--timeout SECS] [--tail N] [--stall SECS] [--settle SECS] [--any-pane]`
Emits one JSON line per stopped pane:
```json
{"paneId":"7","reason":"finished","label":"api","seq":8,"state":"finished","result":{"path":"/repo/.noa/result-api.md","bytes":812}}
{"paneId":"8","reason":"input","label":"ui","seq":4,"state":"input","blocked":"question","prompt":"Which file?\n1. a.rs\n2. b.rs"}
{"paneId":"6","reason":"exit","exitCode":3}
{"paneId":"4","reason":"exit","agentLeft":true,"seq":9}
```
- `--for`: comma list of `finished,permission,input,error,exit,attention` (+ `stalled`
  with `--stall`). Exits always end a wait regardless of `--for`.
- `--settle SECS`: holds `finished` until work above input box stays quiet for
  SECS (`settledSecs`).
- `--stall SECS`: ends wait if visible screen is unchanged for SECS (`stalled`).
- `--tail N`: adds last N lines above input box (`prompt` is always attached on
  `permission`/`input`).
- Timeout / SIGTERM: prints `{"timeout":true,"pending":[…],"baseline":[{"paneId":"7","seq":5,…}],"exited":[…]}`
  (plus `"interrupted":true` on signal) and exits 2. Pass `baseline` back as
  `--after PANE=SEQ` in the next wait (`--after` applies to reports, not `attention`).

### `read PANE [--scrollback] [--max-bytes N]` / `result PANE [--max-bytes N | --path]`
- `read`: visible screen (or `--scrollback`, default 256 KiB, max 1 MiB, keeps
  the end). Alternate-screen agent TUIs have no scrollback.
- `result`: prints `$NOA_RESULT` (keeps the **start** with `--max-bytes`).
  `result PANE --path` prints only the path (exits 0 if known even if empty/missing;
  useful for `tail -f "$("$NOA_BIN" +ctl result PANE --path)"`). Works on closed
  workers known to the journal.

### `status [--answers]`
- One JSON line per live worker (plus `gone:true` journaled workers last):
  `paneId`, `cwd`, `label`, `state`, `seq`, `blocked`, `exit`, `branch`, `tier`,
  `argv`, `lastTask`, `lastSentSeq`, `lastOutcome`, `answers`, `result`,
  `worktree`, `retryOf`, and for worktrees `ahead` and `dirty`.
- `--answers`: lists every `send --answer` record (`ts`, `paneId`, `label`,
  `text`, `screen`) oldest first.

### `retry PANE [--tier light|standard|deep] [--task TEXT | --task-file F] [--ready SECS] [wait opts] [--no-board]`
- Closes `PANE` (without pruning) and spawns a replacement in the same cwd /
  worktree / branch / label with swapped `--tier` flags and a preface noting the
  previous attempt's changes and report path. Refused if `PANE` is `running`,
  not an agent (`claude|codex|agy`), or directory is gone. Passes `"retryOf":"N"`.
  After follow-up sends, pass the full task via `--task-file`.

### `close PANE...|--children [--any-pane] [--prune]`
- Prints `{"paneId":"…","closed":true}` (`"gone":true` if already closed).
- `--children` also closes your board once no worker is left, also when there was
  none to close: `{"paneId":"…","closed":true,"board":true}`. The board stays
  when a worker could not be closed. `close PANE` never closes it.
- `--prune`: moves `.noa/result-*.md` from `<main>-wt/L` to `<main>/.noa/`, then
  runs safe `git worktree remove` + `git branch -d` (never forced). Prints
  `"worktree":{"path":…,"removed":…,"branchDeleted":…,"result":…,"moved":[…]}`
  or `"kept":"<reason>"` if git refuses. Also prunes already-gone journaled
  workers.

### `board [--of PANE]` / `board --open [--split right|down | --tab]`
- Use `board --open` to reopen the human's board (`existing:true` if open).
  Never invoke plain `board` from a tool shell (takes over a TTY).

### Board timeline

Inspect: `noa timeline context [--pane PANE]`, `noa timeline boards [--limit N]`,
`noa timeline list --board BOARD_ID [--before SEQ] [--limit N] [--query Q]`,
`noa timeline show --board B POST`, `noa timeline changes --board B [--after SEQ]`,
`noa timeline export --board B --format markdown|json --output PATH`.

#### Publishing a worker summary

1. **Preferred (`--from-result`)** — run from the worker's pane after writing
   `$NOA_RESULT` (use the run ID from `[noa-timeline board=… run=…]`):
   ```sh
   "$NOA_BIN" +ctl timeline post --run "$RUN_ID" \
     --from-result "$NOA_RESULT" \
     --title "API cache layer" \
     --summary "Implemented LRU cache and unit tests; all checks pass." \
     --outcome succeeded
   ```
   Options: `--kind summary|milestone|blocker|decision|handoff` (default
   `summary`), `--outcome succeeded|partial|failed|cancelled|unknown`,
   `--request-id ID`, `--board B`, `--take-over` (for orchestrator-side fallback
   publishing on behalf of a worker). `--from-result` and `--file` are exclusive.

2. **Structured JSON (`--file`)** — when attaching `checks`, `artifacts`,
   `openIssues`, `nextActions`, `basedOnPostIds`, `supersedesPostId`, or `taskRef`:
   ```json
   {
     "schemaVersion": 1,
     "kind": "summary",
     "title": "Task report",
     "summary": "Ready for review.",
     "outcome": "succeeded",
     "sourceRef": {"namespace": "worker", "sessionId": "rn-0123456789abcdef", "eventId": "summary"}
   }
   ```
   ```sh
   "$NOA_BIN" +ctl timeline post --run rn-0123456789abcdef --file /abs/path/summary.json
   ```
   Constraints: `title` <= 120 chars, `summary` <= 400 chars, `bodyMarkdown` <=
   32 KiB, total post <= 64 KiB, list fields <= 100 items, `sourceRef` tokens
   1..128 bytes (`[A-Za-z0-9._:-/]`). Unknown top-level keys (such as `boardId`,
   `runId`, `producerId`, or a `post` wrapper) are rejected.

- **Sandboxed workers**: with `--run` and no reachable Noa, the post is left in
  the worker's `.noa/timeline/` (`{"queued":true,"runId":…,"path":…}`, exit 0).
  The orchestrator's next `wait`, `send`, `spawn`, `status`, `result`, `retry`
  or `close` publishes it; stderr names one Noa refused, kept as `*.refused`.
  `close --prune` keeps a worktree that still holds either kind.
  `--producer`, `--request-id` and `--take-over` posts are never queued.
- **Retries & corrections**: retrying the identical payload/command returns the
  original post (`duplicate:true`). Never change payload under a reused
  `sourceRef.eventId` or `--request-id`; publish corrections with a new
  `eventId` and `supersedesPostId`. Unconfirmed timeline posts exit **1** (not
  3) and keep the staged post — rerun the exact same command/file; never re-send
  `--new-run`. Missing `boardTimelineV1` exits 3.

### `report STATE [[--] DETAIL]`
Writes OSC 7501 state (`running|permission|input|finished|error|clear`) for
scripts with a controlling terminal (no-op in non-TTY hooks).

## Exit status

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Bad args, unknown/non-child pane, refused input, `--max-children` cap, oversized request, or unconfirmed timeline post |
| 2 | `wait` timed out or interrupted (`"interrupted":true`) |
| 3 | Server off/unreachable, sandbox blocking loopback, missing scope, 32-connection cap, missing `boardTimelineV1`, or unconfirmed `-32009` / 5 s timeout (`ls`/`read` before retry) |

## Which agents report turns

Claude Code (>= 2.1.295), Codex (>= 0.163), and Antigravity CLI (>= 1.4; disable
with `AGY_CLI_OSC7501=off`) report `running`/`finished`/`error`/`permission`/
`input` natively via OSC 7501. Other programs only trigger `exit`, `attention`,
or `--stall`.

## Model tiers

Flags injected by `spawn --tier T`:

| Tier | Claude Code | Codex | Antigravity CLI |
|---|---|---|---|
| `light` | Code: `--model sonnet --effort medium` (Read-only manual: `--model haiku --effort low`) | `-m gpt-6-luna -c model_reasoning_effort=xhigh` | `--model gemini-helium-medium` |
| `standard` | `--model opus --effort medium` | `-m gpt-6.2-sol -c model_reasoning_effort=medium` | `--model gemini-4-neon-medium` |
| `deep` | `--model opus --effort high` | `-m gpt-6.3-astra -c model_reasoning_effort=medium` | `--model gemini-4-neon-high` |

Check locally available models when names change:
- Codex: `codex debug models | jq -r '.models[] | [.slug, .description] | @tsv'`
- Antigravity: `agy models`
- Claude Code aliases: `haiku`, `sonnet`, `opus`, `fable`; `--effort low|medium|high|xhigh|max`.

## Patterns

### Parallel workers with bounded wait loop
```sh
noa() { "$NOA_BIN" +ctl "$@"; }
d=$(mktemp -d)
a=$(noa spawn --worktree --label api --tier standard --ready 30 -- claude | jq -r .paneId)
b=$(noa spawn --worktree --label ui  --tier standard --ready 30 -- codex  | jq -r .paneId)
sa=$(noa send "$a" --new-run --enter - < "$d/api.txt" | jq -r .seq)
sb=$(noa send "$b" --new-run --enter - < "$d/ui.txt"  | jq -r .seq)
# Repeat one wait call per tool turn, updating --after from each handled seq or timeout baseline:
noa wait --children --after "$a=$sa" --after "$b=$sb" --settle 10 --stall 300 --timeout 100
```

### Long wait loop (background mode only)
```sh
out=$(noa send "$a" --new-run --enter --wait --timeout 100 - < "$d/task.txt")
rc=$?
while [ "$rc" -eq 2 ]; do
  seq=$(printf '%s\n' "$out" | tail -n 1 | jq -r '.baseline[0].seq')
  out=$(noa wait "$a" --after "$a=$seq" --timeout 100)
  rc=$?
done
```

### Command worker (no agent)
```sh
t=$(noa spawn --label tests -- cargo test --workspace | jq -r .paneId)
noa wait "$t" --for exit --timeout 100 | jq .exitCode   # exit 2 -> repeat in next tool call
noa read "$t" --scrollback --max-bytes 65536 | tail -50
noa close "$t"
```

### Cleanup all children and the board
```sh
noa close --children
```
