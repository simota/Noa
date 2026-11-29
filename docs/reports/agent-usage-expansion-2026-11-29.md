# Agent Usage: exploration, comparison and reports

## Scope and evidence before implementation

Baseline: `142d09043201f8456990babd9406776e952225cd`, clean checkout.
Noa is a terminal and coding-agent workspace. Terminal parsing, rendering,
configuration, sessions, IPC/orchestration, built-in widgets and repository
widgets were mapped through `README.md`, `docs/FEATURES.md`,
`docs/feature-map.md`, workspace manifests and the Agent Usage call paths.
Changes in this iteration are confined to Agent Usage and its documentation.

The widget already provides independent Claude/Codex/agy limit readers,
stale/error recovery, rate-limit history, incremental local-log statistics,
period/agent selection, charts, skills, and saved view preferences. Its
statistics report discards projects below the top 15; neither the UI nor CLI
can investigate a selected project's cross-cutting statistics, compare
periods, or export the result. Related issues are completed: #257/#258 preserve
unknown agy measurements, #256 adds skill statistics, and #287 supplies shared
appearance settings. No open related issue or PR was found during this audit.

The need for exploration → comparison → reuse is a product hypothesis derived
from these concrete constraints, not a claim about measured user demand.

## Selected capabilities and acceptance criteria

1. Browse every indexed project for the selected period/agent, search and sort
   the list, and reach later pages without rendering an unbounded widget tree.
2. Select a project and apply its exact identity to totals, agent/model/day
   breakdowns, heatmap, skills and sessions. A missing selection remains empty;
   it must never silently expand to all projects.
3. Preserve unknown and partial measurements. Project-attributed tool-call
   totals are available from buckets; tool-name breakdowns and Noa worker
   counts have no project attribution and must be marked unavailable.
4. Compare today/7d/30d against the corresponding earlier calendar period,
   with the same agent and project. Exclude the open UTC hour from both
   comparison totals. Show the actual ranges, unavailable comparisons and a
   zero baseline without inventing a percentage.
5. Copy JSON or CSV from the displayed selection, including metadata,
   coverage, unknown/partial values and cost-estimate limitations.
6. Export the same reports from a headless CLI without launching the GUI,
   provider CLIs or credential readers. Refuse existing destination files.
7. Save and restore the selected project; retain compatibility with version-1
   preference files and existing CLI flags.
8. Preserve input focus, keyboard editing, pagination and narrow-window
   access during updates. Add regression and acceptance tests for data flow,
   incomplete data, output safety and the native UI.

## Measurement rubric fixed before implementation

FVI is an explicitly subjective engineering assessment, not a user-study or
performance result. Weights are UVI 25%, FCI 25%, CEI 20%, UEI 15%, FRI 15%.
The anchors for each axis are 0 (unusable), 25 (prototype), 50 (basic task),
75 (main task with material constraints), 100 (complete task with supporting
verification). UVI judges the stated user task; FCI its end-to-end connection
and error recovery; CEI the usable analysis scope; UEI discovery, input burden
and recovery; FRI data accuracy, privacy and regression evidence.

The existing statistics experience is assessed before implementation as:
UVI 70, FCI 85, CEI 60, UEI 65, FRI 85; FVI **73.25**. The concrete limitations
above explain the lower analysis-scope and usability scores. The baseline
does not assign zero to new capabilities: they are **not provided** and will
be reported separately. Post-change scores must state remaining limits.

For objective capability coverage, the fixed task set is: (1) inspect current
limits, (2) inspect period/agent totals, (3) find any project, (4) investigate
one project's breakdowns, (5) compare periods, (6) copy selected reports,
(7) export without a GUI, (8) restore a project selection. Baseline code
supports 2/8; the other six are new capabilities. This is a code/acceptance-test
inventory, not measured user completion time. Interaction time, real user
success rate and production performance remain unmeasured.

## Baseline verification

The exact baseline SHA passed all three existing CI jobs in
[run 46253991833](https://github.com/simota/Noa/actions/runs/46253991833):
macOS core, macOS widgets and Linux full verification. Both platform widget
logs contain `usage: ok` and final `verify: ok`; successful per-test counts are
not exposed by the gate's summary logs.

The initial local `scripts/verify.sh --full` was blocked by absent Cargo and
native build tools. Its registration, hook, skill-install and registration
unit checks passed. Rust 1.92.0 was subsequently installed in the task's
scratch directory, but the filesystem had only about 40 MiB free and native
font/Wayland development packages were absent. These are environment limits,
not source failures. A lightweight library harness and the unchanged remote
CI gate are used where possible; native GUI/visual results must be stated
separately from library tests.

## Deferred candidates

Recent-history rate forecasts remain useful, but account continuity is absent
from stored samples. Notifications, automatic provider switching, account
management, inferred billing and reading agy's conversation database introduce
new permissions or uncertain data semantics. They are outside this iteration.
No provider price, credential handling, agent log format, dependency, lockfile,
verification gate or release configuration is changed for these capabilities.

## Results

Review branch: `feat/agent-usage-exploration`, [draft PR #311](https://github.com/simota/Noa/pull/311).
The changes implement all eight selected acceptance criteria. The six newly
supported tasks are finding any indexed project, investigating its complete
breakdowns, comparing periods, copying the selected report, exporting without
a GUI, and restoring that project selection. Existing limit inspection and
period/agent statistics remain available. The fixed capability inventory is
therefore **2/8 → 8/8 implemented**, not an observed user task-success rate.

### Delivered behavior

| Capability | Kind | Result and constraint |
| --- | --- | --- |
| Project discovery | Extension | All projects, case-insensitive search, token/turn/name ordering and five-row pages; the overview table remains a compact top 15. |
| Project investigation | New | Exact project selection reaches all attributable totals, charts, sessions and skills. Missing selections stay empty. Named tools and workers show unavailable attribution. |
| Period comparison | New | Today/7d/30d versus the corresponding prior calendar range, completed UTC hours, actual range labels, unknown data and zero-baseline handling. All-time intentionally has no comparison. |
| Report reuse | New | Scoped JSON/CSV with comparison, coverage, metric availability and cost limitations; clipboard actions share the export encoder. |
| Headless export | New | Local-log scan and output without GUI/provider startup, explicit flags, stdout support, no overwrite, private atomic file publication and CSV formula protection. |
| Restored context | Extension | Selected project joins existing preferences; older files remain readable, CLI flags win and failed saves are surfaced. |
| Missing-source charts | Completion | A missing source no longer appears as a measured zero line; available sources with genuinely recorded zero values remain visible. |

### Value assessment

Using the pre-change anchors and weights, the expanded existing statistics
experience is assessed as UVI **88**, FCI **90**, CEI **90**, UEI **85**,
FRI **85**: **FVI 88.00**, versus **73.25** before (**+14.75 points**).
These are subjective engineering judgments. Broader scope and reuse explain
the value/expansion gains; missing native visual review, provider-dependent
input completeness and hour-bucket approximation limit confidence. This is
not measured adoption, time saved, production accuracy or user satisfaction.

The new capabilities are assessed separately; their baseline is **not provided**.

| New capability | UVI | FCI | CEI | UEI | FRI | FVI |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Project investigation | 90 | 90 | 90 | 90 | 90 | 90.00 |
| Period comparisons | 85 | 90 | 90 | 85 | 90 | 88.00 |
| JSON/CSV reuse and headless export | 90 | 95 | 90 | 90 | 90 | 91.25 |

No before/after completion-time, production memory, real-user success or
user-operation count has been measured. No pre-existing unfinished major
feature was established by the audit; newly offered capabilities are not
counted as fixes to an invented backlog.

### Verification evidence

- The unchanged baseline library passed **116 tests**, with zero failures and
  one existing ignored test. The changed library passed **138 tests**, with
  zero failures and the same ignored test: **14 new analysis and 8 new export
  regressions**. The ignored non-UTF-8 environment test is exercised by its
  existing parent test in a child process.
- Demo analysis passed **5 tests** (2 existing, 3 new). The Rust 1.92.0 harness
  uses the original source and exact locked versions of its 33 dependency
  entries, without modifying repository manifests or lockfiles. Its strict
  Clippy `--all-targets -- -D warnings` passed.
- Native acceptance coverage adds **13 UI tests**, **3 executable CLI tests**,
  **2 preference tests** and **1 argument test**, alongside all existing tests.
  UI cases include full project discovery, scope/filter consistency, persisted
  selection, copy isolation/failure, IME/keyboard behavior, preserved focus,
  minimum-width controls, comparison labels and missing-source charts.
- The UI stress case scales Button/TextField controls to 1.6 at 960×640. It is
  not a claim that every label was checked at a 1.6 global appearance setting;
  supported shared appearance settings stop at 1.5.
- Widget rustfmt and `git diff --check` passed. The existing macOS core,
  macOS widget and Linux full gates run on the PR. Their authoritative status
  and commit SHA are recorded in the [PR checks](https://github.com/simota/Noa/pull/311/checks),
  separately from the lightweight local harness.
- Static independent review covered scope leakage, unknown values, credential
  isolation, old preferences, write safety and input focus. It found the
  missing-source chart inconsistency, which was corrected with a regression
  test. No dependency, security permission or authentication boundary changes
  are needed.

Manual native GUI appearance, operating-system clipboard integration, live
authenticated provider behavior and production-scale performance remain
unverified. Existing snapshot tests verify rendering and PNG size; they do
not establish visual parity. The local full gate cannot complete because of
missing native development packages and workspace disk capacity; the PR uses
the original remote full gate for those checks.

### Additional processing cost

A fixed synthetic index with 1,000 files/projects/sessions and 48,000 hourly
buckets was measured in the same debug library build, with two warmups and
15 interleaved samples. These are aggregation timings, not GUI interaction
or production/release-build benchmarks.

| Query | Legacy report median | Analysis median | Additional work |
| --- | ---: | ---: | --- |
| 7d, all projects | 21.821 ms | 64.613 ms | Current report plus two comparison reports: +42.792 ms. |
| 7d, selected project | Not previously provided | 29.093 ms | Full catalog plus selective current/comparison reports. |
| All-time, all projects | 41.730 ms | 42.280 ms | Complete project catalog, no comparison: +0.550 ms. |
| All-time, selected project | Not previously provided | 44.666 ms | Catalog plus scoped report. |

The comparison adds linear scans; it does not perform a project-by-bucket
cross-product. Search and pagination reuse the loaded catalog, keep five
result rows and do not rescan logs. This measurement distinguishes the cost
of new comparisons from the legacy report path; it makes no production
latency or memory guarantee.

The derived session/project/hour values in that fixture contain 384,000 bytes
of hour numbers (1,000 × 48 × 8), excluding collection capacity and allocator
overhead; this is a calculation, not an RSS measurement. Initial indexing can
publish progress every 200 ms, with analysis performed on the UI thread.
The extra comparison work can therefore be noticeable during a large first
scan. Native/release latency remains to be measured before claiming no UI
performance effect; comparison caching or reduced progress recomputation is
a focused follow-up if that effect is observed.

### Remaining opportunities

Recent observed-rate forecasts and optional notifications could help plan long
agent runs, after account continuity and notification behavior are specified.
Named tool/worker drill-down needs actual project attribution in source records.
Saved custom date ranges could extend comparison once demand and timezone
semantics are established. Those are useful future candidates, not incomplete
controls in this iteration. Account mutation, inferred subscription billing,
automatic agent switching and unrelated widget expansion are intentionally
excluded because their safety/semantic cost exceeds the evidence of value.
