# Web Preview: the steps of a page

A person who finds a defect has to describe how they got there, and an agent that
fixed it has to show that the same way now works. The Web Preview keeps the way
itself: one numbered list per tab of what the person and the agent did, which
either of them can repeat.

## Flow

1. The person uses the page. Each act becomes a step: who, what, on which element,
   and the console errors and failed requests until the next step.
2. 注釈 keeps the steps to the frozen picture. The prompt lists the last 30 of them
   and names the exact `web-preview-control steps replay` command.
3. The agent repeats the steps, changes the source and repeats them again. The
   answer counts the failures of each step before and now.
4. The person watches it in the window, can stop it, and can repeat it with
   もう一度たどる in the 操作 tab.

## Contract

- A run goes from the last open or reload that something followed to the last step.
  Without `--from`, a replay takes that run.
- A replay adds no steps. It uses the viewport of each step and waits up to 5
  seconds for an element that is not there yet.
- It ends as `done`, or as `stopped` with the step, the reason and `go_on_from`. It
  stops when the element is gone or covered, when a click, key or choice reaches
  something else than then, and at a step that cannot be repeated.
- Clicking or typing in the window stops a replay, and so does trying or choosing a
  proposal. Input of the command line is refused as `conflict` until it ends, and so
  are proposals and a report with a picture, which put CSS on the page or scroll it.
  No replay starts while a person annotates.
- `steps list` prints what the page wrote only under `page`.

## Privacy

What was typed stays in the memory of the session process and is never listed,
logged or written to a file. The text of a field that is or was a password field,
or whose `autocomplete` names a password, a one-time code or a card, does not
leave the page. The list ends with the session.

## Limits

- 200 steps per tab; older ones go first.
- Not repeatable, and listed as such: steps in a frame or a shadow root, drags and
  drops, sliders, dates and colours, clicks with a modifier key, files that the
  person gave through the file dialog of another program.
- Not listed: what `evaluate` or a script of the page does, and scrolling.
- A replay resets neither storage nor the server, so it does everything again.
- A popup has a list of its own.

## Evidence

| Criterion | Test |
|---|---|
| A person's steps are listed, handed over, repeated and compared after a fix | e2e: an agent repeats the steps of a person and sees what changed |
| Clicks, double clicks, text, line breaks, keys, chords, choices, uploads | e2e: every kind of step is kept and repeated |
| A password is nowhere, and the replay goes on after the person | e2e: a password is not kept and a person enters it in a replay |
| Unrepeatable steps and missing elements are named | e2e: a replay names what it cannot repeat or find |
| The person has priority over a replay | e2e: a person takes a page over from a replay; `session::host`: a person who tries or chooses a proposal ends a replay |
| An agent disturbs no replay | `session::host`: a replay is not disturbed by what an agent does to the page |
| The prompt quotes the steps as data and drops them first when it is too long | `feedback::prompt` |
| The panel in each state | `ui::steps` |
