# Discussion protocol (skill sessions)

Mirrors `widgets/discussion` (briefs `widgets/discussion/tests/golden/briefs.txt`,
validation `src/model/validate.rs`, export `src/model/export.rs`).
`noa-discussion.sh` implements every rule below; this file is for reading a
session by hand or explaining a rejection.

One deliberate difference: the widget numbers every message `m1, m2, …`; a
skill session cites a reply by its file, `r<N>/<part>` (= `r<N>/<part>.md`).

## Session directory `<repo>/.noa/discussions/skill-<millis>/`

| Path | Written by | Content |
|---|---|---|
| `session.json` | `init` | `{schema:1, id, repo, dir, topic, max_rounds, round_limit_cap, moderator:{id:"noa",kind}, panelists:[{id,kind}], follow_up:null|{session_id, source_topic, source_rev, result_markdown}, created_at}` |
| `state.json` | `apply`, `debate`, `extend`, `close` | `{round, round_limit, issues:[{id,parent,title,state,stances:{part:{pos,basis}}}], minutes:{decisions,contested,open_questions,actions:[{text,issues,round}]}, questions:{part:text}, summaries:[{round,summary}], debate:null|{id,issue,pro,con,exchanges,max:3,status:"proposed"|"active",by}, debates:[…], conclusion, closed}` |
| `interventions.jsonl` | `intervene` | `{to, text, after_round, at}`; `to` = `all`, `moderator` or a panelist |
| `follow-up.md` | first panelist brief | the prior result of a follow-up |
| `rN/<part>.md` | panelist | reply with optional header |
| `rN/moderator.json` | moderator | round output |
| `implementation.md` | `implement` | widget implementation-task header + the result |

## Panelist reply (`rN/<part>.md`)

```text
---
issues: [A]            # issues the reply is about
reply_to: [r1/codex]   # replies it answers
stance: {A: against}   # for, against, neutral, unknown
---
Reply text.
```

The header is optional. Rejected when the text after the header is empty,
an issue in `issues` or `stance` does not exist, a stance is not one of the
four values, or a `reply_to` entry is not `r<N>/<part>`.

## Moderator output (`rN/moderator.json`)

```json
{ "summary": "…",
  "issue_ops": [{"op":"add","id":"C","parent":null,"title":"…"},
                {"op":"set_state","id":"B","state":"contested"},
                {"op":"set_stance","id":"B","part":"codex","pos":"against","basis":"r2/codex"}],
  "minutes_ops": [{"op":"add","section":"decisions","text":"…","issues":["A"]}],
  "questions": {"codex": "…"},
  "propose_debate": {"issue":"B","pro":["claude"],"con":["codex"]},
  "verdict": {"outcome":"agreed","rationale":"…"},
  "conclusion": "…",
  "round_limit": 7,
  "close": false }
```

Only `summary` is required. Rejected when:
- an unknown top-level field is present or `summary` is empty;
- `add`: id not 1–16 of `[A-Za-z0-9_-]`, id already exists or is added twice,
  unknown parent, empty title; `set_state`: unknown issue or state not in
  `open | contested | agreed | conditional | deferred`; `set_stance`: unknown
  issue or panelist, pos not in `for | against | neutral | unknown`, `basis`
  not an existing reply `r<k>/<part>` (k ≤ N); any other `op`;
- `minutes_ops`: op other than `add`, section not in
  `decisions | contested | open_questions | actions`, empty text, unknown issue;
- `questions` names a non-panelist;
- `propose_debate` during a debate, on an unknown issue, with an empty side,
  an unknown panelist, or a panelist named twice;
- `verdict` outside a debate round, or with an outcome not in
  `agreed | conditional | deferred` or an empty rationale; no `verdict` on a
  debate's 3rd exchange or on the last round;
- `round_limit` not a whole number, below this round, or above twice the
  starting limit;
- no `conclusion` on the last round (under the new limit if one is given) or
  with `close: true`; a `conclusion` together with a `round_limit` that
  leaves rounds after this one.

`apply` then: adds issues (state `open`), sets states and stances, appends
minutes, replaces `questions`, records the summary, sets `round_limit`,
counts a debate exchange (a verdict sets the issue's state to its outcome
and archives the debate), stores a proposal as `status: "proposed"`, and a
`conclusion` closes the discussion.

Correction note sent to the agent (widget wording):

```text
Your previous output (rN/<id>) could not be accepted:
- <problem>
…

Please fix these issues and rewrite: <path>
```

## Saved task (`task`)

Created with `skills/noa-tasks/scripts/noa-tasks.sh create --labels discussion`;
body sections `## 実施するアクション`, `## 議論の出典`, `## 結論`,
`## 関連する論点`, `## 決定事項` (the widget's sections; its extra
`discussion-*` header keys are not written).
