# Repository overview

A declarative repository-health dashboard showing cards, text hierarchy,
semantic colors, responsive metric rows, progress, empty states and
conditional actions. The manifest uses `noa.widget/v1` with the presentation
and state fields described in [Repository widgets](../../docs/REPOSITORY_WIDGETS.md#presentation-and-state).

**Every included result is synthetic.** This package contains no collector,
test runner or automatic agent. The initial view deliberately says that no
results have been collected; zero test counts do not establish success.

## Layout and states

The overview card gives the project, branch and a plain-language summary.
The three metrics separate passing tests, failing tests and changed files.
A table shows the checks behind those counts. A warning card appears when
there is something to investigate. The primary action is verification;
secondary and quiet buttons request a summary and a refresh.

Cards and semantic tones follow the host appearance. Metric slots prefer
160 logical pixels and wrap in a narrow window. Supporting text remains
visible, so the meaning of a color does not have to be inferred from the
color alone.

| Fixture | What to inspect |
| --- | --- |
| `normal.json` | Completed checks, success tone, explanatory metric text and all footer actions |
| `running.json` | Partial progress and disabled actions; clicking or pressing Enter must not submit another request |
| `failure.json` | Error badge and metric, a conditional warning card, longer Japanese text and the investigation action |
| `empty.json` | Explicit unmeasured state, contextual empty-table text and no summary action |

The host catalog can switch between initial data and these four fixtures.
Each fixture is a complete snapshot with the same schema, including the
fields of hidden components. Visibility does not skip validation.

## Data contract

| Fields | Meaning |
| --- | --- |
| `project`, `branch`, `summary` | Project identity and the producer's explanation of the displayed snapshot |
| `status`, `statusTone` | Human-readable overall state and a supported semantic tone |
| `resultContext` | Whether the displayed counts are final, in progress or not yet measured |
| `passed`, `passedTone`, `failed`, `failedTone`, `changed` | Nonnegative counts and semantic emphasis; the producer must explain incomplete or unavailable measurements |
| `completed`, `total`, `progressLabel` | Finished checks and total checks, with `0 <= completed <= total` and `total > 0` |
| `checkSummary`, `checks`, `emptyChecks` | Context and up to 12 check records; each record has a stable `id`, `name`, `result` and `duration` |
| `attentionVisible`, `attentionTitle`, `attentionTone`, `attentionItems` | Optional attention card with up to eight stable-ID items |
| `busy`, `hasResults`, `runLabel` | Whether actions should be unavailable, whether a summary can be requested and the verification button's label |

The agent computes the counts, state booleans and tone names before updating
the widget. These fields are data; the host does not evaluate expressions,
derive completion from an empty array or run commands from display strings.
Keep check and attention-item IDs stable across updates to the same items.

## Actions

Every action emits an empty object payload and the displayed data revision.
These are requests for the responsible agent to handle:

| Action ID | Intended handling |
| --- | --- |
| `verify` | Run the repository's agreed verification commands and publish complete progress/result snapshots |
| `investigate` | Inspect the failures represented by the event's data revision and report the cause and next step |
| `summarize` | Summarize the results represented by that revision |
| `refresh` | Read the producer's current observations and publish a fresh snapshot |

The sample does not install an event consumer. A consumer must deduplicate
by `eventId`, retain the meaning of the clicked data revision, use revision
checks for data replacement and acknowledge handled events. It should
publish `busy: true` during work, then publish the final state. `disabled`
and `visible` describe UI availability; the consumer still decides whether
a request is appropriate and authorized. No button grants new permissions.

Offline preview only displays events locally. It never starts verification,
collects repository data or contacts an agent.

## Validate and preview

Run these commands from the repository root after building `widget-host`
as described in the repository-widget guide:

```sh
widget_noa=${NOA_BIN:-Noa}
overview_package=.noa-widgets/repository-overview
"$widget_noa" +ctl widget validate "$overview_package/widget.json"
for state in normal running failure empty; do
  "$widget_noa" +ctl widget validate "$overview_package/widget.json" \
    --data-file "$overview_package/fixtures/$state.json" || exit 1
done

overview_previews=$(mktemp -d)
"$widget_noa" +ctl widget preview "$overview_package/widget.json" \
  --data-file "$overview_package/fixtures/normal.json" \
  --snapshot "$overview_previews/normal.png" --size 960x1040
"$widget_noa" +ctl widget preview "$overview_package/widget.json" \
  --data-file "$overview_package/fixtures/failure.json" \
  --snapshot "$overview_previews/narrow.png" --size 480x1280
```

For keyboard, scrolling and disabled-action checks, omit `--snapshot` and
use the interactive preview. Inspect both light and dark appearances. A
960-pixel view should separate the three metrics across one row; at 480
pixels the row should wrap without clipping Japanese labels or hiding the
actions. An older host that does not know these fields will reject this
manifest, so validate with the Noa build that will display it.

Generated screenshots and live state do not belong in this package. Share
the manifest, README and fixtures through Git; use the `noa-widgets` skill
for opening a live instance, consuming events and cleaning up its history.
