# Agent Usage

Open **View → Agent Usage** on macOS or **Open Agent Usage** in the command
palette. It works independently of the Noa control server. The **制限** tab
shows provider limits; **統計** reads local agent logs to explain where usage
was recorded. This guide covers exploring and reusing those statistics.

## Read the limits

The headline names the window that runs out first. It judges by current
values only: when a source's values are old it says so, and names an old
window that would run out sooner at its last pace. A forecast is worked out
from the time its value was read, so an old value's forecast stays put; once
that time has passed it says so ("…に上限に達した見込み"). Each card lists its
windows with how much is used (**使用**) and when they reset (**リセット**:
"3時間08分後" or a date). The ▼ on a bar is how far the window has run; a bar
past its ▼ is ahead of pace. A source that failed or is not set up carries a
**取得失敗** / **未設定** tag on its card and at the top.

The agent switch (全体 / Claude / Codex / agy) narrows the cards, the
headline and the history alike. When it hides the window that runs out
first overall, a line under the headline names it. The history draws the 5h
and 7d windows as separate charts, each agent in its own colour (the colour
of its name on the card); click a legend entry to hide or show its line.

## Investigate a project

1. Select **統計**, then a period and agent.
2. Choose **プロジェクトを選択 (/)**. Search a project name or its displayed
   path; sort by tokens, turns or name. **前の5件 / 次の5件** reach every
   matching project, including those below the overview table's top 15.
3. Choose **詳細を見る**. The totals, agent/model breakdown, daily and
   cumulative charts, activity heatmap and skills now describe that project.
4. Use **全プロジェクトに戻す** to return to the overview.

The selected project is saved with the existing tab, period and agent in
`view.json`. Older preference files remain valid. A saved project without
records in the current period stays selected and shows an empty result;
the widget never silently expands it to all projects.

Projects use the index's exact display label, including `~` for a home path.
A session active in more than one project counts once in each applicable
project and once in the overall session total. Codex child threads remain
part of their root session. Active time sums event gaps of up to five minutes;
parallel sessions can exceed elapsed wall-clock time.

The logs can attribute tool-call **totals** to a project, but the existing
tool-name index and Noa worker journals do not identify a project. A project
view therefore marks those breakdowns unavailable. agy does not record
tokens, models, tool calls or skills. Its unknown values remain `—`, and a
mixed project's tokens and cost identify the measured contribution.

### Keyboard controls

| Key | Action |
| --- | --- |
| `1` / `2` / `T` | Limits / statistics / switch tabs |
| `P` / `A` | Cycle period / agent |
| `R` | Refresh providers and statistics |
| `?` (or **キー操作 (?)**) | Show or hide the list of keys; `Escape` hides it |
| `/` in statistics | Open project search and focus the search field |
| `Enter` in project search | Move focus to the first visible result |
| `Tab`, `Shift+Tab`, `Enter` / `Space` | Navigate and activate native controls |
| `Escape` in project search | Close the picker; an active IME conversion receives Escape first |

Typing in the search field does not trigger the single-letter shortcuts.
The search field, typed query and sorting survive background report updates.

## Compare periods

**前期間との比較** shows tokens, turns, sessions and API-equivalent cost
for today versus yesterday, 7 days versus the corresponding earlier week,
or 30 days versus the corresponding earlier 30-day period. It uses the same
agent and project as the current report and prints both actual time ranges.

Current totals include the ongoing hour. Comparisons exclude that unfinished
UTC hour from **both** sides, avoiding a partial current hour versus a complete
historical hour. The previous period ends at the corresponding local clock
time, shifted by 1, 7 or 30 calendar days. DST uses the local timezone; a
repeated wall-clock time resolves to its first occurrence, and a skipped time
to the first instant after the jump. All-time has no previous-period comparison.

A zero baseline has no percentage denominator: the widget shows the absolute
increase and **前期間は0**, not an infinite percentage. For a completed,
undamaged index, a known project's activity in only one side establishes a
recorded zero on its empty side. If both sides lack data or the scan is
incomplete, missing data remains unknown.

Statistics are stored in UTC-hour buckets. A bucket overlapping a local day
boundary is included whole; half-hour or quarter-hour timezone boundaries
therefore remain approximate. The comparison concerns recorded index data,
including retained entries for deleted logs, and does not guarantee complete
historical provider usage. The displayed cost is an API list-price estimate,
not an actual subscription invoice; unpriced models and agy's unknown usage
remain explicitly outside the priced amount.

## Copy a report

In **統計**, **JSONをコピー** and **CSVをコピー** copy the current period,
agent and project, together with comparison ranges, coverage and measurement
availability. Search text and pagination select which projects the picker
shows; they do not restrict the report. To export one project, select it first.

Reports contain aggregate metadata such as project paths, model/tool/skill
names and counts. They do not contain prompts, message bodies, tool results,
provider credentials or account details. A running scan is identified as
incomplete. The catalog of other selectable projects is never added to a
project-scoped report.

## Export without a window

From a checkout, build the helper once:

```bash
cargo build --manifest-path widgets/agent-usage/Cargo.toml --locked
```

Then run the helper directly (the macOS bundle calls it `Noa Agent Usage`):

```bash
widgets/agent-usage/target/debug/agent-usage --export=usage.json
widgets/agent-usage/target/debug/agent-usage --export=usage.csv --period=30d --agent=codex
widgets/agent-usage/target/debug/agent-usage --export=- --format=json --project='~/work/alpha'
widgets/agent-usage/target/debug/agent-usage --demo --export=demo.csv
```

`--export` performs a synchronous local-log index pass and exits. It does not
open a window, launch provider CLIs, fetch live limits or read credentials.
The widget's own statistics index cache is read and updated as usual; the
source logs remain read-only. Defaults are `7d` and `all`; export uses only
explicit flags and does not load saved view preferences.

| Flag | Meaning |
| --- | --- |
| `--export=FILE.json` / `FILE.csv` | Write a new file; extension chooses the format |
| `--export=-` | Write only the report to stdout; JSON is the default |
| `--format=json` / `csv` | Choose the format explicitly, including for another extension |
| `--period=today` / `7d` / `30d` / `all` | Select the same local-calendar period as the UI |
| `--agent=all` / `claude` / `codex` / `agy` | Select the same agent filter as the UI |
| `--project=EXACT_DISPLAY_PATH` | Select one exact project label; quote it to preserve a literal `~` |
| `--project=` | Select all projects, also clearing a saved project in GUI mode |
| `--demo` | Use synthetic data and a fixed clock without reading live sources |

Export refuses combinations with `--tab`, `--prefs`, `--snapshot` or `--size`.
Existing destination files and symlinks are never replaced. The destination's
parent directory must already exist. On Unix, a completed file is published
with mode `0600`; failed writes do not publish a partial report. Standard
output remains machine-readable, with errors/completion notices on stderr.

### Data formats

JSON includes `version`, generation time, selection, coverage,
current statistics and an optional comparison. Each measurement has a `value`
and a `status`. The version identifies this export schema independently of
the internal index and preferences formats.

| Status | Interpretation |
| --- | --- |
| `full` | Value recorded for the selected scope |
| `partial` | Only a measured contribution, or incomplete/damaged-log coverage |
| `unavailable` | Missing source data or a metric the provider does not record |
| `unpriced` | Tokens exist but the price table cannot price them |
| `not_attributed` | The index cannot assign this metric to the selected dimension |
| `recorded_only` | Worker launches recorded in the Noa journal |

Unavailable measurements use JSON `null`, not a numeric zero.

CSV uses one row per measurement with these columns:

```text
section,scope,agent,project,name,metric,value,status,range_start,range_end,position,value_type
```

Filter `scope` by `current`, `comparison_current` or `comparison_previous`;
`metadata` rows carry selection and explanatory notes. `section` identifies
totals, agent/model/project/tool/skill breakdowns, charts, heatmap or coverage.
The range endpoints are inclusive Unix seconds. `position` distinguishes
repeated chart labels. A null measurement has an empty `value` and
`value_type=null`. Text fields are quoted and spreadsheet formula prefixes
are escaped with an apostrophe; numeric signs remain numeric.

## Verification

```bash
cargo test --manifest-path widgets/agent-usage/Cargo.toml --locked
cargo fmt --manifest-path widgets/agent-usage/Cargo.toml -- --check
scripts/verify.sh --full
```

The synthetic snapshot path remains `--demo --snapshot=FILE.png`, with
optional `--tab`, `--period`, `--agent`, `--project` and `--size`. A non-demo
snapshot remains refused. Native layout, input, export and data tests run
through the existing widget gate; real provider availability depends on the
installed, authenticated agent CLIs and their log formats.
