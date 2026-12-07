# Widget operations reference

## Commands (`"$NOA_BIN" +ctl widget …`)

| Command | Purpose |
|---|---|
| `schema` | Print v1 JSON Schema (offline) |
| `validate FILE [--data-file FILE]` | Authoritative offline manifest + data validation |
| `preview FILE [--data-file FILE] [--snapshot FILE.png] [--size WxH]` | Offline UI preview or 2× software PNG (`320..4096`, max 8M logical px; `--size` needs `--snapshot`; no stdin) |
| `list [--repo DIR]` | List current-worktree definitions, diagnostics, and local instances |
| `describe ID [--repo DIR]` | Read one shared manifest and digest |
| `open (ID \| --definition-file FILE) [--repo DIR] [--data-file FILE] --request-id ID` | Open shared or inline instance |
| `get INSTANCE` | Fetch pinned manifest, current data, lifecycle status, and `operations` |
| `set INSTANCE --data-file FILE --expected-revision N --request-id ID` | CAS full-object data replacement |
| `events INSTANCE [--consumer ID] [--after N] [--limit N] [--wait SECS]` | Claim/read event stream (page default 32, max 64; wait 0..300 s) |
| `ack INSTANCE --through N [--consumer ID] --request-id ID` | Acknowledge contiguous handled prefix |
| `report INSTANCE --event ID --expected-version N --state STATE [--consumer ID] [--message TEXT] --request-id ID` | Report event processing (`running\|waiting\|completed\|failed`; needs `repoWidgetOperationsV1`) |
| `close INSTANCE --request-id ID` | Stop host while retaining state, events, and retry history |
| `forget INSTANCE` | Delete stopped, fully acknowledged instance (idempotent, no `--request-id`) |

- `FILE=-` reads JSON from stdin for `validate`, `open`, `set` (not both
  manifest and data; not `preview`).
- Request/consumer IDs: `[A-Za-z0-9._:-]`, max 128 bytes. Generate once
  (`operation_id=$(python3 -c 'import uuid; print(uuid.uuid4().hex)')`) and
  persist before mutating.

## State, CAS & retry contract

- `open` / `get` return `instanceId` (`wi_…`, never substitute manifest ID),
  `definitionId`, `definitionDigest`, `definitionSource`, `repo`,
  `repositoryId`, `worktreeId`, `dataRevision`, `data`, `manifest`, `status`,
  `hostReady`, `ownerPaneId`, `consumerId`, `lastSeq`, `ackedThrough`,
  `dataUpdatedAtMs`, `operations` (`open` adds `created`).
- Definition digest is pinned per instance; close and open a new instance to
  pick up manifest edits.
- `set` increments `dataRevision`. Identical retry with same `--request-id`
  returns the original result; different payload/revision under a reused ID is
  a conflict. Never retry an old `open` ID after `forget`.

## Event & report loop

```text
read events + current `get` operations
for event in seq order:
  if eventId completed in durable journal -> reuse result
  else:
    if repoWidgetOperationsV1: report --state running (current version, saved req ID)
    perform authorized work & durably record outcome (use eventId as downstream idempotency key)
  if instance status == open: `set` updated data (CAS revision, saved req ID)
  if repoWidgetOperationsV1 and not yet final: report --state completed|failed (next version, saved req ID)
ack --through highest contiguous handled seq
```

- **Consumer**: defaults to `pane:<id>` inside a recognized Noa pane; required
  outside. No consumer takeover in v1.
- **`--after N`**: pages past delivered events only; omit on recovery to replay
  all unacknowledged events.
- **Operations (`report`)**: each queued UI action starts at version `1`
  (`accepted`, server-only). Allowed producer states: `running`, `waiting`,
  `completed` (final), `failed` (final). Message max 1,024 UTF-8 bytes (factual,
  no secrets). On recovery, read current version from `get`'s `operations`,
  re-send any in-flight report identically, and never repeat side effects for
  already-final operations. `report` also works after `ack` or on stopped
  instances.

## Lifecycle & limits

| `status` | Meaning |
|---|---|
| `open` | Check `hostReady`; updates and actions accepted |
| `closed` / `hostExited` / `ownerExited` / `restored` | Stopped; read/drain/ack/report allowed, no `set` or new clicks; open a new instance to continue |

- Close before final drain so no new clicks arrive; `forget` refuses open
  instances or pending events and permanently deletes data, events, reports,
  and retry ledgers.
- Service limits: 64 retained instances (16 open), 128 pending events / 256 KiB
  per instance, 1,024-entry mutation/action retry ledgers (not evicted — rotate
  to a fresh instance when full). Scopes: `read` (`list/describe/get`),
  `control` (`open/set/events/ack/report/close/forget`).
- V1 has no network collectors, arbitrary execution, embedded HTML/JS, hot
  reload, event broadcast, auto-watchers, or auto-resumption.
