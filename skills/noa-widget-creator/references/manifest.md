# Manifest v1 authoring reference

## Package & top-level contract

Path: `.noa-widgets/<id>/widget.json` in the current worktree (no symlink
traversal or cross-worktree fallback).

- **Required fields**: `apiVersion` (`"noa.widget/v1"`), `id`, `version`
  (`major.minor.patch`, no prerelease/build), `title` (1..200 chars),
  `description` (1..2,000 chars), `dataSchema`, `initialData`, `view`, `actions`
  (explicit `[]` if display-only).
- **Optional**: `assets` (only when using `image`). Unknown top-level fields
  (`$schema`, permissions, collectors, scripts, dependencies) are rejected.
- **IDs** (package, node, action, asset): `^[a-z][a-z0-9]*(-[a-z0-9]+)*$`,
  max 64 chars. Directory name == manifest `id`. Node IDs unique in `view`;
  action IDs unique in `actions`.

## Schema subset (`dataSchema` & `payloadSchema`)

Root must be `type: "object"`. Every node declares a single `type`; only these
keywords are supported (no `$ref`, `oneOf`, `anyOf`, `pattern`, `format`,
`default`, or extra annotations):

| Type | Supported keywords |
|---|---|
| Any | `enum` |
| `object` | `properties`, `required`, boolean `additionalProperties` |
| `array` | Required `items`, optional `minItems`, `maxItems` |
| `string` | `minLength`, `maxLength` |
| `number`, `integer` | `minimum`, `maximum` |
| `boolean`, `null` | (none) |

Use `additionalProperties: false`, required displayed fields, and bounded
strings/arrays. Updates replace the complete object; `empty` and `error` states
must fit the same schema.

## Bindings & components

Bindable fields accept a literal or `{"source":"data","pointer":"/field"}`
(RFC 6901: escape `~` as `~0`, `/` as `~1`; no `#/...` or expressions). Every
binding must match a declared schema location and expected runtime type.

Every component has `type`, `id`, and optional boolean/binding `visible`
(default `true`).

| Component | Required | Optional |
|---|---|---|
| `column` | `children` | `gap` (`none\|xs\|sm\|md\|lg`) |
| `row` | `children` | `gap`, `minItemWidth` (80..640), `align` (`start\|center\|end\|stretch`) |
| `section` | Bindable string `title`, `children` | `gap` |
| `card` | `children` | Bindable `title`, `subtitle`, `gap`, `padding` (`none..lg`), `tone` |
| `text` | Bindable string `text` | `tone`, `variant` (`caption\|body\|heading\|title`) |
| `badge` | Bindable string `text` | `tone` |
| `metric` | Bindable `label`, bindable string/number `value` | Bindable `description`, `tone` |
| `progress` | Bindable number `value` (`0 <= value <= max`) | Bindable `max` (`> 0`, def 1), `label`, `tone` |
| `table` | Array/binding `rows`, `rowKey`, `columns` (`[{title, pointer}]`) | Bindable `emptyText` |
| `list` | Array/binding `items`, `itemKey`, `textPointer` | Bindable `emptyText` |
| `button` | Bindable `label`, `action` ID | Object/binding `payload` (def `{}`), `inputs`, `clearInputs`, `variant` (`primary\|secondary\|quiet`), bool/binding `disabled` |
| `text-input` | (none) | Bindable `label`, literal `placeholder`, `multiline`, `maxLength` (>0), `submit` button ID |
| `image` | Asset ID or enum-bound `src`, bindable `alt` | `size` (`sm\|md\|lg`) or `width`+`height` (1..1024), `shape` (`square\|circle`) |
| `divider` | (none) | (`visible` only) |

- **Tone** (`default|muted|success|warning|error`): literal or binding to a
  string schema whose `enum` contains only valid tones.
- **Table/list**: `rowKey`/`itemKey` are row-relative pointers (e.g. `/id`) to
  unique nonempty strings or 64-bit integers. Table cells must be scalars.
- **Hidden/disabled rules**: hidden nodes still require valid data and count
  toward limits; hidden `text-input` keeps its draft and disables buttons
  referencing it; `button.disabled` blocks clicks and Enter.

## Images

```json
"assets": {"logo": {"path": "assets/logo.png"}},
"view": {"type": "image", "id": "logo", "src": "logo", "alt": "Project logo", "size": "sm"}
```

- Paths under `assets/` only (no `..`, hidden names, backslashes, symlinks);
  PNG, JPEG, or still WebP by content.
- Bound `src` requires a string `enum` of declared asset IDs.
- Inline `open --definition-file` rejects manifests with `assets`.

## Actions & `text-input`

```json
{"id": "note", "kind": "agent-event",
 "payloadSchema": {"type": "object", "additionalProperties": false,
                   "required": ["note"], "properties": {"note": {"type": "string", "maxLength": 500}}}}
```
```json
{"type": "text-input", "id": "note", "label": "Note", "maxLength": 500, "submit": "send"},
{"type": "button", "id": "send", "label": "Send", "action": "note", "inputs": {"note": "note"}, "clearInputs": true}
```

- No-argument action `payloadSchema`: `{"type":"object","properties":{},"additionalProperties":false}`.
- Bind an entire payload object via `"payload":{"source":"data","pointer":"/req"}`
  (no nested binding inside a literal object; keys named `source`/`pointer` in
  business data must be bound as one object).
- `inputs` maps payload property -> `text-input` ID: declare each as `"type":"string"`
  with `maxLength` >= input's `maxLength`, keep it out of `button.payload`
  (bound payload schema needs `additionalProperties: false`). Set `submit` so
  Enter (`Cmd+Enter` when `multiline`; never during IME) triggers the button.
  Document in `README.md` that typed text is untrusted free text, never a command.

## Limits

| Resource | Limit |
|---|---:|
| Manifest / data / action payload | 64 / 128 / 16 KiB |
| JSON depth / nodes / single string | 32 / 20,000 / 64 KiB |
| View nodes / actions | 512 / 64 |
| Inputs per button / `text-input.maxLength` / `placeholder` | 16 / 16,384 / 200 chars |
| Table columns / rows / expanded nodes+cells | 32 / 1,000 / 8,192 |
| Displayed text across view | 512 KiB |
| Assets count / per asset / per package / dimensions | 16 / 512 KiB / 2 MiB / 2,048 px |

`widget validate` is authoritative for pointer types, row keys, action wiring,
and expanded-content budgets.
