# Competition protocol (skill sessions)

Mirrors `widgets/competition` (spec `docs/specs/competition-multi-judge.md`,
validation `widgets/competition/src/model/validate.rs`, aggregation
`model/aggregate.rs`). `noa-competition.sh` implements every rule below; this
file is for reading a session by hand or explaining a rejection.

## Session directory `<repo>/.noa/competitions/skill-<millis>/`

| Path | Written by | Content |
|---|---|---|
| `session.json` | `init`, `extend` | `{schema:1, id, repo, dir, request, max_rounds, reveal_interval, contestants:[{id,kind}], judges:[{id,kind}], created_at}`; `judges[0]` is the lead |
| `interventions.jsonl` | `intervene` | one `{to, text, after_round, at}` per line; `to` = `all`, `judges` or a participant id |
| `entries/<part>/` | contestant | its deliverables (private until a reveal round) |
| `rN/report-<part>.md` | contestant | starts `# Summary: …`; has `## Beyond feedback`; reveal rounds add `## Peer review` |
| `rN/artifacts/<part>/` | `snapshot` | copy of the entry at submission |
| `rN/checks/<part>/`, `rN/checks/<part>.log` | `snapshot` | `competition --check` output (`manifest.md`, `snapshot/.preview/index.html`, screenshots) |
| `rN/checks/<part>/web-{open,console,network}.json` | `web-check` | `web-preview-control` output for the snapshot's `index.html`: load result, console warnings and errors, failed requests |
| `rN/<judge>.json` | judge | scorecard (`judge.json`, `judge-2.json`, `judge-3.json`) |
| `rN/verdict.json` | panel lead | `{"winner": "<id>", "final_verdict": "…"}` |
| `closed.json` | `close` | `{winner|null, final_verdict|null, reason, closed:true, by:"human", at}` |
| `adopt-<winner>.md` | `adopt` | widget adopt-task header + the report |

The widget's `events.jsonl`, `compare.html` viewer and timeline post are not
produced; the snapshot check's viewer copy and screenshots are.

## Snapshot check

`competition --check=ENTRY_DIR [--out=DIR]` (`widgets/competition/src/main.rs`)
inlines the entry's `index.html` into a viewer copy, screenshots it in
headless Chrome at 1440x900, 768x1024 and 320x568, and writes a manifest;
`problem:` lines list what failed (e.g. Chrome missing or blocked by a
sandbox). The script looks for `$COMPETITION_BIN`, then
`<repo>/widgets/competition/target/{release,debug}/competition`, then
`/Applications/Noa.app/Contents/Helpers/Noa Competition`. Without one, the
contestant brief omits the check and the judges inspect files directly.

## Scorecard (`rN/<judge>.json`)

```json
{
  "overview": "1-3 sentences",
  "evaluations": {
    "<contestant>": {
      "score": 85,
      "strengths": "…",
      "feedback": "≤3 items, each with a runnable check",
      "breakdown": [{"axis": "…", "score": 50, "max": 60}],
      "evidence": [{"claim": "…", "basis": "measured"}]
    }
  },
  "ranking": ["<best>", "…"],
  "checklist": ["…"],
  "amendments": [{"round": 1, "contestant": "<id>", "score": 80, "reason": "…"}],
  "winner": null,
  "final_verdict": null,
  "close": false
}
```

A ```` ``` ```` fence around the JSON is tolerated. Rejected when:
- an unknown top-level field is present, or `overview` is empty;
- an evaluation names an unknown contestant, misses one, has `score` outside
  integer 0..100, empty `feedback`, an evidence item with empty `claim` or
  `basis` not in `measured | self_reported | unverified`, more than 32
  breakdown axes, an axis with empty name, `max` outside 1..100, `score > max`,
  or breakdown scores not adding up to `score`;
- `ranking` has an unknown id, a duplicate, or does not list every contestant;
- single judge: `winner` not a contestant; `winner` + `final_verdict` missing
  on the last round or with `close: true`; `winner` without `final_verdict`;
- panel lead: any `winner` or `final_verdict` (they belong to `verdict.json`);
- panel non-lead: a non-empty `checklist`, `close: true`, `winner` or
  `final_verdict`;
- an amendment for a round that is not earlier, an unknown contestant, a
  score outside 0..100, or an empty reason.

Correction note sent to the agent (widget wording):

```text
Your previous output (rN/<id>) could not be accepted:
- <problem>
…

Please fix these issues and rewrite: <path>
```

## Panel aggregation

Per contestant: `sum` of the judges' scores, `n` judges; `rounded = floor((2·sum+n)/(2n))`
(half up), `mean` shown with one decimal (`floor((20·sum+n)/(2n))/10`),
`spread = max − min` (warn at ≥15). Ranking: the lead's ranking order, then
stable sort by `sum` descending. `top` = every contestant with the highest
sum; `verdict.json`'s winner must be one of them.

## Brief sections

Contestant: 1 request and round (BLIND or PEER REVEAL, rounds left, final
round notice, entry dir) · 2 rules (entry dir only, `index.html` for visual
work, code changes on its branch, sources under version control, snapshot
check command) plus the reveal or blind rule with peers' previous artifacts ·
3 previous submission with every judge's private score, strengths and feedback
(plus the combined mean for a panel) and the lead's checklist ·
5 interventions · 6 how to compete (`## Beyond feedback`) ·
7 how to submit (report path, then one line to `$NOA_RESULT`).

Judge: 1 round, request, contestants, seat (lead / panel) · 2 each
submission's summary, artifact dir, report, check dir · 3 interventions ·
5 judging rules (inspect files, checklist, breakdown, absolute bar, blind
rule, ≤3 feedback items with checks, evidence basis, amendments, seat rules
for winner/close) · 6 output path and template.
