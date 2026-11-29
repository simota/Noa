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

Implementation and verification results are recorded here after integration.
