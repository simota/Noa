# noa-verify formats

The shapes follow the Verify widget's (`docs/specs/verify-widget.md` L1-1 to
L1-6, L1-9). `noa-verify.sh` enforces the rules below; one Markdown code fence
around a file is tolerated; unknown fields are rejected.

## Session layout

```text
<repo>/.noa/verify/skill-<ms>/
  session.json              id, repo, kind, request, max_rounds, judge, verifiers[{id,strategy,checklist}],
                            isolation, user_criteria[], spec, criteria[] + frozen (after freeze), worktrees{id:{path,branch}}
  target/manifest.json      label, kind, head_sha, base_ref?/base_sha?/merge_base?, head_ref?, files[], omitted[], uncommitted?
  target/diff.patch         diff target: the change; state target: uncommitted changes vs HEAD (work-tree mode)
  target/worktree.patch     git diff --binary HEAD (work-tree mode) — applied to every verifier worktree
  target/untracked/<path>   untracked files copied into every verifier worktree
  target/spec.md            --spec
  c/criteria.json           judge's criteria
  briefs/                   generated briefs; notes-r<N>-<part|all>.md = interventions
  r<N>/<verifier>/reply.json        accepted copy of the verifier's reply
  r<N>/<verifier>/rerun/            run.sh, <n>.cmd, request.json, <n>.log/.exit/.pid/.timeout/.nocwd, done
  r<N>/<verifier>/rerun.json        re-run outcomes
  r<N>/judge.json
  evidence/r<N>/<verifier>/<path>   copied evidence; <verifier>.index.json (key → kind, path, bytes, sha256, stored)
  evidence/r<N>/<verifier>.rerun/<n>.log, evidence/r<N>/manifest.md
  report.md, fix-<n>.md
```

The verifier writes its reply and evidence in its own worktree at
`<worktree>/.noa/verify/<id>/inbox/r<N>/<verifier>/` (`reply-path` prints it; shared
isolation: the person's checkout); `ingest` copies them into the session.
The widget hashes with FNV-1a 64; this skill uses SHA-256.

## Criteria `c/criteria.json`

```json
{"summary": "What the change claims and how the criteria cover it.",
 "criteria": [{"id": "AC-1", "statement": "Opening a tab inherits the focused pane's cwd.",
               "how": "Run the app, cd /tmp in a pane, open a tab, check pwd.",
               "priority": "must", "source": "user"}]}
```

1–30 criteria; ids `AC-1…` without gaps; statement 1–300 chars; `how`
required; `priority` must|should; `source` user|request|inferred|`spec:<line>`
(a line of `target/spec.md`); every person's line appears once as `source: user`
with the same text (trimmed).

## Verifier reply `reply.json`

```json
{
  "summary": "What I ran and what I found.",
  "environment": "macOS 26.1, rustc 1.92, debug build",
  "results": [{"criterion": "AC-1", "result": "fail", "note": "New tab opens in $HOME.", "evidence": ["e1", "e2"]}],
  "evidence": [
    {"id": "e1", "kind": "command", "cmd": "cargo test -p noa-app cwd_inherit", "cwd": ".", "exit": 101, "log": "logs/1.log", "rerun": true},
    {"id": "e2", "kind": "file", "path": "shots/tab.png", "caption": "pwd in the new tab", "shows": ["AC-1"]},
    {"id": "o1", "kind": "observation", "text": "The tab title flickers."}
  ],
  "defects": [{"id": "1", "claim": "…", "severity": "high", "category": "falsify", "confidence": "high",
               "location": {"path": "crates/…", "line": 40}, "repro": "1. … 2. …", "evidence": ["e1"]}],
  "cross_checks": [{"subject": "codex/AC-2", "outcome": "not_reproduced", "note": "…", "evidence": ["e1"]}]
}
```

- Round 1: exactly one result per criterion; later rounds: optional updates.
- `pass` needs a `command` or `file`; `fail` needs evidence and a note;
  `blocked` / `not_tested` need a note.
- Evidence ids unique; every cited id exists; every item cited at least once;
  ≤ 40 items; ≤ 8 with `rerun: true`. `cmd` 1–2000 chars; `cwd` relative;
  `exit` integer; `log`/`path` relative to the reply dir, no `..`, not under
  `rerun/`, a regular file (no link): logs ≤ 8 MiB, files ≤ 15 MiB, images and
  videos ≤ 200 MiB. `shows` only on images/videos and names criteria.
- `defects` ≤ 20, review-finding fields plus `repro` and ≥ 1 evidence id.
- `cross_checks`: not in round 1; from round 2 exactly one per assignment;
  `reproduced|not_reproduced|disputed`; evidence required except `disputed`
  with a note.

## Judge ruling `r<N>/judge.json`

```json
{
  "summary": "…",
  "rulings": [{"criterion": "AC-1", "ruling": "failed", "rationale": "…", "evidence": ["claude/r1/e1", "codex/r2/e3"]}],
  "defect_ops": [{"op": "add", "id": "D1", "from": ["claude/1"], "claim": "…", "severity": "high",
                  "category": "falsify", "confidence": "high", "status": "open", "rationale": "…"}],
  "assign": {"codex": ["claude/AC-1"], "claude": ["D1"]},
  "verdict": {"decision": "fail", "rationale": "…", "blocking": ["AC-1", "D1"]},
  "close": false
}
```

Evidence keys are `<verifier>/r<round>/<evidence id>`. Checked:

- One ruling per criterion per round (`same` carries the previous one over).
- `verified`: cites a stored command/file that is evidence for the criterion
  (cited by a result on it or a cross-check about one); no **open** fail (a
  fail stays open until a later `not_reproduced` cross-check about it cites
  stored command/file evidence); no **confirmed** fail (a `reproduced`
  cross-check about it); and a cited command of an uncontested pass whose
  re-run `matched`, or uncontested passes from two different verifiers. A pass
  is contested by a later `not_reproduced` cross-check about it with stored evidence.
- `failed`: cites evidence of a fail result, of a `reproduced` cross-check about
  a fail, or of a `reproduced` cross-check on a defect.
- `inconclusive` / `not_applicable`: rationale.
- Defect ops as review's lead ops; every raw defect of the round placed once;
  a defect id never equals a criterion id.
- `assign`: verifier ids → `<other verifier>/AC-n` or a defect id; never the
  verifier's own result.
- `verdict`: in the last round or with `close` (round 1 only when
  `max_rounds` is 1 or every criterion is verified). `pass`: every must
  verified, no live critical/high defect. `pass_with_issues`: every must
  verified (a must `not_applicable` only when listed in blocking); blocking
  lists every unverified should and live defect. `fail`: some must failed,
  every failed must in blocking. `inconclusive`: some must inconclusive, none
  failed. A verified criterion never blocks.

This validator approximates the widget's full history rules (L1-6 rules 1–6):
it does not distinguish which of a verifier's results a cross-check was about
when that verifier reported several, and it does not apply the video-only
rationale rule.

## Strategies

| id | Checklist |
|---|---|
| `conformance` | exercise each criterion's `how` as written; record the command and output |
| `falsify` | try to make each criterion fail; throwaway tests in the worktree |
| `regression` | the repo's own checks and the tests of touched code; compare with the base in a second worktree (no `git stash`) |
| `e2e` | build and run the product as a user; screenshots / transcripts as file evidence |
| `nonfunctional` | measure time, memory, CPU, size, security-relevant behaviour, with the command |
