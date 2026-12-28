# Web Preview: proposals to try on the page

"A bit wider" and "calmer" cannot be answered with one more sentence, and an agent
that guesses pays with a round of rework. The Web Preview lets the agent put its
proposals into the question, and the person try them on the page itself, adjust them
and decide. The same values then judge what the agent built.

## Flow

1. The agent took an annotation up and asks
   `feedback ask ID TEXT --options FILE.json`. Each proposal is CSS, with up to four
   values that may be adjusted.
2. The session puts each proposal on the page for a moment, measures what it
   changes, takes a picture of it and takes it off. The agent gets the pictures and
   the changes. A proposal that would show nothing is refused with its reason, and
   the person is not asked.
3. In やりとり the person switches between 今のまま, 案 1, 案 2 … on the live page, which
   can be scrolled and used meanwhile, moves the sliders, and presses 案 N にする or
   今のままにする, with or without words. Answering in words alone stays possible.
4. The agent gets the CSS with the chosen values and a picture of it, and writes it
   into the sources in its own way.
5. `feedback done` compares the page with the choice. The agent reads how many
   values are the same and which differ; the person sees the same sentence, and
   選んだ案 between 修正前 and 修正後.

## The file

A JSON array of 1 to 4 proposals:

| Field | Meaning |
|---|---|
| `name` | One line of up to 40 characters, unlike the other names |
| `css` | A style sheet of up to 8,000 characters, without `@import`. May be left out when `adjust` sets custom properties that the page itself uses |
| `adjust[]` | Up to 4 of `property` (`--name`), `min`, `max`, `value`, and optionally `label`, `step` and `unit`. The value is set on `:root` with `!important` |

An unknown field is refused, so that a misspelt one is not lost in silence.

## Contract

- A trial changes neither a file nor the DOM. It is a style sheet of the browser's
  inspector: the page finds it in none of its lists, and the content security policy
  of the page does not hold it back.
- One trial at a time is on a page. It ends when the person chooses, answers or
  annotates, when the page loads another document, when the agent asks or reports,
  and when the last window closes. `status` and `screenshot` name it as `trial`.
- Offering and choosing need the path and the viewport of the annotation, trying
  only the path. Otherwise they are refused as `conflict` and change nothing.
- A choice names the question it was made on. When the agent has asked anew
  meanwhile it is refused; the same choice sent twice counts once.
- The comparison reads the computed values of the elements that the chosen CSS
  reached. Lengths within half a pixel are the same. It is evidence for the person,
  who alone accepts; a difference does not hold a report back.
- Selectors and values that were read from the page stand only under `page` in the
  output of the command line.

## Limits

- Looks only: no text, no structure, no script. Only the main document of the tab,
  neither frames nor shadow roots.
- Up to 5 elements for each rule and 60 values for each proposal are measured;
  `left_out` counts the others. Rules for a state such as `:hover` apply on the page
  and are counted in `only_in_states`, but not measured.
- `feedback done --no-picture` compares nothing.
- A comparison finds an element by the selector it had. When the structure of the
  page changed, the value is listed as not found.
- Proposals and choices last as long as their session, as annotations do.

## Evidence

| Criterion | Test |
|---|---|
| Offered, tried live, adjusted, chosen, handed over, built wrongly and rightly | e2e: a person tries what an agent proposes and the page is held to the choice |
| Transitions, pseudo-elements, nested rules, media queries, many elements | e2e: what a proposal changes is measured on moving, nested and many elements |
| Each end of a trial leaves the page as it was | e2e: a trial ends with its page, its question and its window |
| A choice answers only the proposals that were seen | `review` |
| What a proposal may hold; what counts as the same | `proposal` |
| The keyboard alone, tuned values that stay, the differences in words | `ui::feedback` |
| A drag asks for one trial at a time and ends on the last value | `ui` |
| The command line and what is told as of the page | `cli`, `tests/control_cli.rs` |
| The prompt carries the chosen CSS, or the way to it when it is too long | `feedback::prompt` |
