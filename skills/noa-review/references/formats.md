# noa-review formats

The shapes follow the Review widget's (`docs/specs/review-widget.md` L1-1 to
L1-4, L1-10). `noa-review.sh validate-*` enforces the rules below; one
Markdown code fence around the whole file is tolerated; unknown fields are
rejected.

## Session layout

```text
<repo>/.noa/reviews/skill-<ms>/
  session.json            id, repo, workdir, kind, request, max_rounds, lead, reviewers[{id,lens,checklist}], recheck?
  target/manifest.json    label, repo, base_ref, base_sha, head_ref?, head_sha, merge_base, files[], omitted[], diff_bytes, diff_digest, uncommitted?, captured_at
  target/diff.patch       git diff from the merge base (+ untracked files as new files)
  target/files/<path>     post-image of every captured text file
  target/document.md      document target
  briefs/r<N>-<part>.md   generated briefs; notes-r<N>-<part|all>.md = interventions
  r<N>/<reviewer>.json    reviewer reply
  r<N>/lead.json          lead output
  report.md, fix-<n>.md
```

`files[]`: `{path, status: added|modified|deleted|renamed|untracked|plain, from?, lines, bytes, additions, deletions, digest: "sha256:<hex>"}`.
The widget hashes with FNV-1a 64 and records changed line ranges; this skill
uses SHA-256 and does not record ranges.

## Reviewer reply `r<N>/<reviewer>.json`

```json
{
  "summary": "What you reviewed and your overall assessment.",
  "findings": [
    {"id": "1", "location": {"path": "src/store.rs", "line": 120, "end_line": 134},
     "severity": "high", "category": "correctness", "confidence": "medium",
     "claim": "A torn last line is kept, so the next append joins two batches.",
     "evidence": "store.rs:128 returns before set_len when …", "fix": "Truncate first."}
  ],
  "stances": [{"finding": "F2", "stance": "dispute", "note": "The lock is taken at 331.", "evidence": "…", "severity": "low"}],
  "coverage": {"reviewed": ["src/store.rs", "src/live/"], "skipped": [{"path": "src/ui/", "reason": "outside my lens"}]}
}
```

- `summary` non-empty. `findings` ≤ 50; `id` 1–16 of `[A-Za-z0-9_-]`, unique, not
  reused from this reviewer's earlier rounds (stored as `<reviewer>/<id>`).
- `location`: `null` or `{path, line?, end_line?}`; path relative, no `..`; for a
  captured file `line` ∈ 1..lines, `end_line` ∈ line..lines; other relative
  paths are accepted as context.
- `severity` critical|high|medium|low|info · `confidence` high|medium|low ·
  `category` a built-in lens id, a custom lens id of the session, or `other` ·
  `claim` one line, 1–300 chars · `evidence` required · `fix` optional.
- `stances`: not in round 1. From round 2: on existing findings, one per
  finding; `confirm|dispute|refine|unsure|withdraw`; an origin may only
  `refine`/`withdraw`, others may not `withdraw`; `note` required for
  `dispute`/`refine`. Required: a stance on every `open`/`agreed`/`disputed`
  finding the reviewer did not raise and has not yet taken a stance on.
- `coverage` optional: each entry a captured file, a directory prefix ending in
  `/` that matches one, or `*`.

## Lead output `r<N>/lead.json`

```json
{
  "summary": "What this round found and what is still in dispute.",
  "ops": [
    {"op": "add", "id": "F1", "from": ["claude/1", "codex/2"], "claim": "…",
     "location": {"path": "src/store.rs", "line": 120}, "severity": "high",
     "category": "correctness", "confidence": "high", "status": "open",
     "rationale": "Both traced the same path.", "fix": "…"},
    {"op": "merge", "id": "F1", "from": ["agy/4", "F6"]},
    {"op": "update", "id": "F2", "severity": "medium", "status": "disputed", "rationale": "…"},
    {"op": "dismiss", "raw": "agy/5", "reason": "Not a defect: checked at 88."}
  ],
  "questions": {"codex": "F2: does the lock at 331 cover the resume path?"},
  "verdict": {"decision": "request_changes", "rationale": "…", "must_fix": ["F1"]},
  "close": false,
  "rechecks": [
    {"previous_id": "skill-1797562040000/F1", "outcome": "resolved", "rationale": "…",
     "evidence": [{"location": {"path": "src/store.rs", "line": 120}, "note": "…"}],
     "current_findings": []}
  ]
}
```

- Every raw finding of the round is placed exactly once (`add.from`,
  `merge.from`, `dismiss.raw`): `unassigned raw findings: …` otherwise.
- `add`: new id, `from` non-empty, the reviewer fields plus `status`
  (open|agreed|disputed|rejected) and `rationale`. `merge`: into a live finding;
  `from` holds raw keys of this round or finding ids (which become `merged`).
  `update`: changes at least one field; `rejected` needs a rationale.
  A finding whose every origin withdrew becomes `withdrawn`.
- `verdict`: required in the last round and with `close`, not allowed
  otherwise. `approve` (must_fix empty) | `approve_with_fixes` /
  `request_changes` (must_fix non-empty, live ids) | `reject`. With a verdict
  no finding may stay `open`. `close` not in round 1 unless `max_rounds` is 1.
- `rechecks` (only with `--recheck`): each baseline key at most once;
  `resolved` needs current-snapshot evidence (note + captured path), `persists`
  needs a live current finding, `unverified` / `out_of_scope` explain why. Before
  a verdict every baseline key needs an assessment (any round).

## Report sections

`# レビュー結果`, then `## 総合判定`, `## 指摘一覧`, `## 観点別`,
`## 対立している指摘`, `## 却下・取り下げ・統合`, `## カバレッジの欠落`,
`## 前回指摘の確認` (re-review only), `## ラウンド記録` — the widget's order.
