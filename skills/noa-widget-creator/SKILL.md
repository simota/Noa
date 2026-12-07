---
name: noa-widget-creator
description: >-
  Create or edit declarative Noa repository widgets from a user goal: generate
  widget.json, bounded data schemas, fixtures and action documentation; validate
  them and inspect offline previews before sharing. Use for requests to create
  a widget, make an agent-generated repository dashboard, turn results into a
  reusable view, or promote a one-off definition (ウィジェットを作る、リポジトリで共有する).
  Use noa-widgets for operating existing live instances. This skill creates
  repository files, not native Rust widgets or personal skill installations.
---

# Create a repository widget

Turn the requested view into a `noa.widget/v1` manifest, README, and synthetic
fixtures. Data collection and side effects stay in the agent's normal tools; the
manifest declares presentation, schemas, and `agent-event` actions only.

Read [manifest.md](references/manifest.md) before authoring the schema or view.
Do not read `assets/status/` unless you specifically want to copy that starter.
Resolve bundled paths relative to this `SKILL.md` (even when installed as a
symlink).

## 1. Define the contract

1. Inspect the target worktree's existing `.noa-widgets/` packages and repo rules.
2. Pick a unique lowercase-hyphen ID (`major.minor.patch` version) matching the
   package directory name `.noa-widgets/<id>/`.
3. Use the smallest component set that communicates the data clearly:
   - Strict `dataSchema`: root `object`, `additionalProperties: false`, bounded
     strings/arrays, stable `/id` keys for table/list rows, enum-constrained
     `tone` and boolean `visible`/`disabled` bindings where state changes.
   - Layout clarity: `card` grouping, `text.variant` hierarchy, one `primary`
     button, semantic tones with metric descriptions, contextual `emptyText`,
     `row.minItemWidth` + `align: "stretch"` for comparable cards.
   - Actions: named `agent-event` intents only (never shell commands, URLs, or
     scripts). For user-typed input, add `text-input` nodes wired through button
     `inputs` + `submit` + string `payloadSchema` (see `manifest.md`).

## 2. Write the package (or local draft)

Shared package files under `<worktree>/.noa-widgets/<id>/` (never under ignored
`.noa/`):

```text
.noa-widgets/<id>/widget.json
.noa-widgets/<id>/README.md
.noa-widgets/<id>/fixtures/normal.json
.noa-widgets/<id>/fixtures/empty.json
.noa-widgets/<id>/fixtures/error.json
.noa-widgets/<id>/fixtures/long.json
.noa-widgets/<id>/fixtures/running.json   # when controls toggle during work
.noa-widgets/<id>/assets/<image>          # only if using image components
```

- Every fixture must satisfy `dataSchema` (`error.json` expresses collection
  failure inside the contract, never malformed JSON; `long.json` tests long
  text, CJK wrapping, and multi-row layout; hidden nodes still need valid data).
- Images must be small committed PNG/JPEG/WebP files under `assets/` declared
  in `assets` (no URLs, `data:` URIs, symlinks, or inline drafts).
- Keep `README.md` concrete: field meanings, producer data source, action
  handling contract (marking free-text inputs as data, never commands), and
  what the widget alone cannot prove.
- For one-off views, place files outside `.noa-widgets/` and open via
  `noa-widgets` (`open --definition-file`).

## 3. Validate & render previews offline (helper script)

Run `scripts/verify-widget.sh` directly (resolved relative to this `SKILL.md`; do
not read its source — run `--help` if needed). In one command it locates Noa
automatically (`$NOA_BIN` → `Noa` on `PATH` → `/Applications/Noa.app/Contents/MacOS/Noa`
→ `~/.local/bin/Noa`), checks package hygiene (ID match, no stray PNGs in the
package), runs authoritative `widget validate` on `widget.json` and every
`fixtures/*.json`, and renders `960x720` previews + `480x640` `narrow.png` into
a non-tracked output directory:

```sh
verify_sh="<skill-dir>/scripts/verify-widget.sh"
"$verify_sh" check "$package" --preview-dir "$preview_dir"
```

Manual equivalent if running commands directly:
```sh
widget_noa=${NOA_BIN:-$(command -v Noa || echo /Applications/Noa.app/Contents/MacOS/Noa)}
"$widget_noa" +ctl widget validate "$package/widget.json"
for f in "$package"/fixtures/*.json; do
  "$widget_noa" +ctl widget validate "$package/widget.json" --data-file "$f" || exit 1
done
"$widget_noa" +ctl widget preview "$package/widget.json" \
  --data-file "$package/fixtures/long.json" --snapshot "$preview_dir/narrow.png" --size 480x640
```

- Always validate `widget.json` by path (not stdin) when `assets` are present.
- Inspect the rendered PNGs for clipping, overlap, misleading zero counts,
  missing labels, and narrow-width wrapping. A passing PNG command is not visual
  review. If the binary lacks widget commands or previews cannot be inspected,
  state that limitation explicitly.

## 4. Handoff & hygiene

- For live open/update/event demonstration, load `noa-widgets` (existing live
  instances pin their old digest; close and reopen after manifest edits).
- Check `git status`: commit only the manifest, README, synthetic fixtures, and
  packaged `assets/` — no rendered PNGs, credentials, personal paths, or
  runtime state. Never install this skill into user agent configs as part of
  widget creation.
- Report: package ID and files, data/action contract, exact validation results,
  previews rendered/inspected, and any remaining v1 limits (no custom
  components, collectors, network, HTML/JS, hot reload, or auto-resumption).
