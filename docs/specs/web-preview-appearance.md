# Web Preview: dark colors and reduced motion

A page can have a dark form and one with less movement, chosen by what the system asks
for. To see them, one had to change the settings of the machine, and an agent could not
see them at all. A tab of the Web Preview tells its pages what the person or the agent
chooses.

## Flow

1. The person opens デバッグ → 表示 and chooses 配色 (自動, ライト, ダーク) or
   動きを減らす設定 (自動, 減らさない, 減らす). An agent runs
   `web-preview-control appearance --colors dark --motion reduced`.
2. The page changes at once, without a load. The status line names what is chosen.
3. They look, take pictures or annotate, and choose 自動 (`auto`) again.

## Contract

- `prefers-color-scheme` and `prefers-reduced-motion` answer as chosen, in styles and in
  `matchMedia`, whose listeners are called. 自動 leaves the answer to the browser, which
  may follow the system. While nothing was chosen, the browser is told nothing.
- One of the two can be changed alone; the other stays as it is.
- An appearance belongs to a tab. It holds for its frames, for the popups it opens, from
  the start of every load, and after a restart of the browser. A new tab starts with
  自動.
- It is not changed while a page is frozen for annotations or steps are replayed
  (`conflict`). A recording goes on.
- An annotation keeps the appearance it was made in, and its prompt names it with the
  command that sets it. A report with a picture, an offer of proposals and a choice are
  `conflict` in another one: the pictures would not show the same.
- A choice that the browser refuses leaves the last one.

## Limits

- A page that chooses its colors by a button, a class or a stored value does not ask the
  system, and stays as it is.
- Other settings, such as higher contrast or forced colors, are not offered.
- Steps do not say in which appearance they were made; a replay goes on in the present
  one.

## Evidence

| Criterion | Test |
|---|---|
| Colors and motion reach the page, a frame of another site, the next document, a popup and a restarted browser, and end again | e2e: colours and motion are told to all of a tab |
| The screenshot and the window show the dark page | the same |
| An annotation keeps its appearance, and a report in another one is refused | the same; `session::host`: a finding on another screen or page is refused |
| Two quick changes are both kept | `session::page`: two changes that overtake their answers are both kept |
| A refused change leaves the last appearance; a frozen page keeps its own | `session::page`: a refused appearance leaves the last one, a held page keeps its appearance |
| The panel follows the tab and changes one setting at a time | `ui::debug`: the conditions follow the tab |
| The status line names it, also beside a connection | `ui`: an appearance is shown as chosen |
