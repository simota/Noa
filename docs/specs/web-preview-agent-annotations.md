# Web Preview: annotations of an agent

A person could mark a page and an agent could answer, but not the other way round. What an
agent noticed on its own ended in the terminal, in words, away from the page, or it
went ahead and changed what nobody had asked for. An agent can now put its finding on
the element it means, in the same list as the person's annotations, and the person
decides on it there. Nothing an agent writes becomes work by itself.

## Flow

1. The agent runs `feedback add TEXT --selector S` (or `--at X,Y`). The session scrolls
   to the element, takes a picture for the annotation and scrolls the page back.
2. The window announces it. The annotation stands in the list as 指摘, with the green
   mark of an agent; those of a person are red. Selecting it shows the picture it was
   made on.
3. The person presses 直してもらう or このままでよい, with or without words, or answers in
   words alone. 削除 removes it.
4. `feedback wait` brings the agent what is to be fixed. From there on it is an
   annotation like any other: `start`, `ask`, `done`, これでよい.

A finding with more than one answer takes proposals: `feedback ask ID TEXT --options
FILE.json` right after `add` ([proposals](web-preview-proposals.md)). Choosing one is the
decision to fix it, 今のままにする the decision to keep the page.

## Contract

| Decision of the person | `state` | `decision` | For the agent |
|---|---|---|---|
| none yet | `asked` | null | `start` is refused as `conflict` |
| 直してもらう, or a proposal | `handed` | `fix` | Work; words of the person go first |
| このままでよい, or 今のままにする | `accepted` | `keep` | Change nothing |
| words alone | `handed` | null | Do what the words say, no more |

- `raised_by` of every annotation is `person` or `agent`. The prompt says so too: an
  annotation of an agent is never handed over as the person's request.
- `add` answers with `annotation`, `picture`, `window` (whether a window is open to show
  it) and `was_there`. The same text on the same element of the same screen is annotated
  once while nobody has answered, so a command whose answer was lost can be repeated.
- `withdraw ID` takes back an annotation of an agent until the person has answered. That
  of a person is never removed by an agent.
- A decision names the state it was made on. When the agent has said something new
  meanwhile it is refused; the same decision sent twice counts once.
- `done` on an undecided annotation is allowed: it reports what the agent has changed
  already, and the person accepts it or sends it back.
- Words after このままでよい open the annotation again.
- Agents have up to 10 annotations at a time, of the 20 of a session, so that the person
  always has room for their own.
- `add` is refused, and changes nothing, while the page loads or is frozen, while steps
  are repeated, while the person tries a proposal, when the element is not drawn, and
  when it does not stop moving.
- An older session process refuses `add` and `withdraw` with `unavailable` and says that
  it is older. Annotations written before are read as the person's.

## Limits

- Elements only, no regions. `--at` names the element at a point of the viewport.
- The picture is of the running page: scrolling to the element is visible for a moment
  and triggers what the page does on scrolling. Scroll areas inside the page are not
  scrolled back.
- Annotations last as long as their session, as those of a person do.

## Evidence

| Criterion | Test |
|---|---|
| Added off screen, scrolled back, decided, handed over, reported, accepted; kept; proposals | e2e: an agent annotates and the person decides |
| Not drawn, moving, frozen, limit, room for the person, withdrawn | e2e: an agent annotates only a page it can show as it is |
| No work before a decision; stale and repeated decisions; older data | `review` |
| Refused without words, while loading and under a replay | `session::host` |
| The buttons, the words, the announcement, the picture on selecting | `ui::feedback`, `ui` |
| The colour of the mark; the prompt says whose it is | `feedback::annotate`, `feedback::prompt` |
| The command line | `cli`, `tests/control_cli.rs` |
