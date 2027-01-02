# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Remote control: Noa on one Mac shows and operates the windows of Noa on your other
  Macs, side by side with its own. Programs keep running on the other machine; tabs,
  splits, floats, copy and paste, pictures, dropped files, links, notices and Web Preview
  work from here. The connection runs through a small Linux server of yours (`noa-hub`)
  and is encrypted from Mac to Mac by OpenSSH, so the server cannot read it. Nothing is
  open until you set `remote-hub`, `remote-name` and, on a Mac that others may operate,
  `remote-host`, and approve each device by its fingerprint in **Remote Devices…** or
  with `Noa +remote`. Setup: `docs/CONFIGURATION.md`, "Remote control through an SSH hub".
- Programs can ask for the color scheme (`CSI ? 996 n`) and get dark or light by the
  background.

## [0.9.57] - 2026-12-31

Copy mode moves and selects by word, row, page and whole line, and sandboxed workers
post to the board timeline without asking to leave their sandbox.

### Added

- Copy mode moves by word, to the start and end of the row, by page and to both ends of
  the output, with the keys a text editor uses: Ctrl+arrows, Home, End, PageUp, PageDown and
  Ctrl+Home/End (on macOS ⌥arrows, ⌘←/→ and ⌘Home/End). With Shift they extend the
  selection. Alt+L (⌘L on macOS) selects the whole line and, pressed again, the next one;
  the `copy_mode:line` action does the same from a key of your choice. Until now these keys
  left copy mode and went to the shell, or scrolled.

### Fixed

- codex and agy workers no longer ask to leave their sandbox to post to the board
  timeline, an approval that was often never given and lost the post. The noa skills,
  the briefs they write, `+ctl --help` and the message about a blocked connection say
  that the post is queued inside the sandbox.

## [0.9.56] - 2026-12-30

Mobile Preview shows and operates an app on an iOS simulator or an Android emulator,
for a person in a window and for an agent from the shell.

### Added

- Mobile Preview (View → Mobile Preview): shows and operates an iOS simulator or an
  Android emulator in a window, reads its log, and hands annotated screens to an agent.
  `mobile-preview-control` and the `noa-mobile-preview` skill do the same from the shell.
  Where there is no screen to show, the window says why and offers the next step. Annotations
  can be edited, put back after a removal and made with the keyboard alone, and ending a
  device asks first. The screen of an Android emulator is read beside the input, so that it
  follows a drag while the finger is still down.

## [0.9.55] - 2026-12-30

Web Preview shows why a request failed, and lets a page be tried over a slow or
missing connection, in dark or light colors and with reduced motion.

### Added

- Web Preview: the body of an answer can be read, in デバッグ → ネットワーク → 応答の本文
  and with `web-preview-control response SEQ`. It is read when it is asked for and
  kept nowhere, and values under names such as token or password are hidden.
- Web Preview: a tab can be used over 低速 4G, 3G or オフライン, chosen beside the
  network list or with `web-preview-control connection`. The status line and
  `status` say so while it lasts.
- Web Preview: a page can be looked at in its dark or light colors and with reduced
  motion, chosen in デバッグ → 表示 or with `web-preview-control appearance`, without
  changing the system's settings. An annotation keeps the appearance it was made in, and
  a report on it is taken in the same one.

### Fixed

- Web Preview: in a low window, the end of a console entry's or request's detail can
  be scrolled into sight.

## [0.9.54] - 2026-12-29

Colored and Japanese output is taken in faster and its history needs less memory,
and the helper scripts of the agent skills work with older jq, large sessions and
uncommitted work.

### Changed

- Scrollback is stored as text with style runs instead of 8 bytes per cell.
  `scrollback-limit` keeps the same rows in less memory, and copying or searching a
  long history is faster.
- Lines with colors inside their text, or with Japanese and other non-ASCII text,
  scroll in batches as plain ASCII did. `docs/performance-measurements.md` has the
  numbers, and the case of one flooded window that measured slower on a Linux VM.
- Skills: `noa-repo-browser` shows uncommitted and untracked work in its diffs,
  overlaps and predicted conflicts by default. `--mode base`, `overlap --uncommitted`
  and `conflicts --heads` narrow them.

### Fixed

- Skills: `noa-factory` and `noa-workflow` could not make a definition with jq before
  1.8, and `noa-review` and `noa-verify` could not start with jq 1.6. The scripts need
  jq 1.6 or later.
- Skills: a large review, verify, competition or discussion session no longer ends in
  "Argument list too long" on Linux.
- Skills: a discussion update that fails leaves the discussion's state as it was, and a
  long Japanese task title is no longer cut inside a character.
- Skills: `noa-repo-browser` finds a file that is committed in one worktree and edited
  in another, and prints Japanese paths as they are.
- Skills: `noa-scaffold` finds a setup task of the main worktree from a linked one.

## [0.9.53] - 2026-12-28

An agent can annotate a page in Web Preview and the person decides what becomes
work, and what answers an agent stays in sight in every window size.

### Added

- Web Preview: an agent can annotate the page too (`web-preview-control feedback add`).
  Its finding stands on the element it means, in the same list as the person's, with a
  mark of another colour. The person presses 直してもらう or このままでよい, or answers in
  words; before that an agent cannot take it up. `feedback withdraw` takes one back, and
  `raised_by` and `decision` in `feedback list` tell whose an annotation is and what was
  decided.

### Changed

- Web Preview: the field and the buttons that answer an agent stay in sight below the
  panel, whatever the window's size, and the panel scrolls to what was said last. An
  annotation's own words now open its talk, the list shows more of each comment, and a
  narrow window counts what waits on its switch between ページ and パネル. The page sizes
  moved to the header, 注釈 reads 注釈を終える while it is on, the page says at which size it
  is drawn, and a filter that nothing passes can be undone where the list was.

### Fixed

- Web Preview: a proposal or a report with a picture of an agent no longer changes or
  scrolls the page under a running replay, and a person who tries or chooses a
  proposal ends the replay, as every other act of theirs does.
- Web Preview: a screenshot that is asked for while the page moves to another address
  waits for the new page. It failed at times with "Not attached to an active page".
- Web Preview: `feedback done --no-picture` reaches its annotation when the tab it was
  asked through is gone.

## [0.9.52] - 2026-12-28

Web Preview keeps the steps taken in a page and repeats them, and a person can
try an agent's proposals on the live page before deciding.

### Added

- Web Preview keeps what a person and an agent do in a page as numbered steps. The
  new 操作 panel lists who did what and which errors and failed requests followed,
  and repeats the steps. `web-preview-control steps list`, `replay` and `stop` do
  the same for an agent, and an annotation handed over carries the steps to its
  picture. The text of password, card and one-time-code fields is not kept.
- Web Preview: a question of an agent can carry up to four proposals
  (`web-preview-control feedback ask --options`). The person switches between them on
  the live page, adjusts their values with sliders and decides. The agent gets the
  chosen CSS, and `feedback done` tells both which values of the page differ from it.

### Fixed

- Web Preview: 今のページ, 修正前 and 修正後 can be switched with the arrow keys while the
  window keeps updating.
- Web Preview: Tab on the last element of a page moves the focus the same way each
  time in Google Chrome, where it had alternated between the page and the browser
  window. A replay of such a step had stopped at the key after it.

## [0.9.51] - 2026-12-28

A person and an agent can review a web page together through annotations, and
an agent can wait for and check what each of its actions did.

### Added

- Web Preview: an annotation carries a review to and fro. An agent waits for the
  annotations with `web-preview-control feedback wait`, takes one up with `start`,
  asks with `ask` and reports with `done`, which photographs the page where the
  annotation was made. The person hands annotations over with 渡す, answers or
  sends them back, compares 修正前 with 修正後, and finishes them with これでよい.
- `web-preview-control`: `click`, `type`, `press` and `upload` wait for an element
  or an address with `--until-selector` and `--until-url-path`, and `wait` does so
  alone. They, `open` and `reload` count the errors and failed requests since, and
  `--report` lists them. An input whose condition does not come exits with 6.
- `web-preview-control outline`, `press`, `reload` and `viewport`, `type --clear`,
  `click --accept-dialog`, and `--brief` for `console` and `network`, which also
  tell how much of the history is gone (`dropped_before`).

### Changed

- `web-preview-control click --selector` is refused as `covered` when another
  element lies over the target, instead of clicking that element.

## [0.9.50] - 2026-12-28

The Web Preview follows a flow that spans several pages, such as a login or
payment window beside the page that opened it.

### Added

- Web Preview opens up to 10 pages in tabs (⌘T, ⌘W, ⌘1–⌘9) that share cookies
  and storage. `web-preview-control tab` lists, opens, selects and closes them,
  and `--tab` sends a command to a tab without showing it.

### Changed

- Web Preview: a window that a page opens becomes a tab, which can talk to its
  opener, instead of being closed.

## [0.9.49] - 2026-12-27

Agents can show what they changed on a web page, in videos, annotated pictures
and before/after comparisons, and the Web Preview handles input and navigation
more reliably.

### Added

- Web Preview uploads files: a page's file input opens the macOS file dialog,
  files can be dropped on the page, and `web-preview-control upload` gives files
  to a file input or to the file chooser a click has opened.
- `web-preview-control record` takes a video of the page. `note` puts numbered
  explanations and boxes on it, `--annotated` gives a video or a screenshot both
  plain and with them, and `compare` puts two of them side by side as before and
  after.

### Changed

- The web preview, verify, orchestration, workflow and factory skills capture a
  page before and after a change that can be seen on it, without being asked.

### Fixed

- Web Preview: ⌘C, ⌘X and ⌘V in a page use the macOS clipboard.
- Web Preview: text still being composed by an input method is entered where it
  was begun, instead of being lost or entered elsewhere, when another place is
  pressed.
- Web Preview: hover menus of a page close when the pointer leaves it, and Tab
  leaves a page that takes no input.
- Web Preview: an address being entered is no longer mixed with the one the page
  moves to, and requests made without a connection say why nothing happened.
- Web Preview: an edited prompt survives a reconnect, and the result of an
  earlier send is not shown beside a new prompt.
- Web Preview: a `<select>` shows its options in the page, so that the mouse, the
  keyboard and `web-preview-control click` can choose one.
- Web Preview: a title changed by a script is shown.
- Web Preview: ⌘⇧Z redoes in a page, a download that is stopped is named in the
  console, and the reason of a failed load goes once a page is loaded.
- Web Preview: a page in an endless loop can be left; its browser is restarted.
- Web Preview: a promise that never settles no longer blocks annotating.
- `web-preview-control` no longer stalls and times out when a click, typing, an
  upload or a screenshot meets a page that is moving on.
- `web-preview-control click` reaches elements larger than the screen and links
  that wrap over lines, and refuses a point outside the screen.

After upgrading, run `"$NOA_BIN" +skills update` to get the new skills.

## [0.9.48] - 2026-12-27

Noa previews web pages next to your agents, and the agent skills finish runs
faster and stop less for a person.

### Added

- Web Preview (View → Web Preview, macOS) shows a live page from an installed
  Chrome, Chromium, Edge or Brave for the focused pane's worktree: click, scroll
  and type in it, switch between mobile, tablet and desktop sizes, read its
  console and failed requests, and inspect an element. Freeze the page to mark
  what to change, and send the marks to claude, codex or agy as one prompt. (#390)
- `web-preview-control` and the `noa-web-preview` skill let agents open, check
  and screenshot the same page from the shell. (#390)
- The verify, competition, orchestration, workflow and factory skills check web
  pages in the Web Preview when it is installed.
- The factory skill has a helper, `factory.sh`, that sets up a factory, starts,
  follows and lands its runs, and shows one status line per unit.

### Changed

- Reviews of factory and Workflow runs started by the skills send a change back
  only for a missed criterion, a wrong result in ordinary use, data loss, a
  crash, a security hole or a regression. Other findings become follow-up tasks.
- Being asked to delegate, an orchestrator answers the permission prompts of its
  own workers in their worktrees, within the approve and refuse lists of the
  orchestration skill. Pushing, deleting outside the worktree and installing
  stay refused.
- The verify skill no longer waits for you to confirm the criteria, and the
  discussion skill decides proposed debates itself, unless you ask to do so.
- The skills choose the number of workers, the rounds and the model tier by the
  size of the change.

### Fixed

- The factory and workflow skills notice an agent that never started, for
  example at a folder trust prompt. Workflow showed such a stage as working for
  as long as nobody answered.

After upgrading, run `"$NOA_BIN" +skills update` to get the new skills.

## [0.9.47] - 2026-12-25

agy and codex workers no longer stall on their folder trust screen in a small
pane or right after a spawn.

### Changed

- The orchestration skill lets the orchestrator accept the folder trust prompt
  of a worker it spawned in this repository, not only in a worktree of it.

### Fixed

- Noa answers the folder trust screens of codex and agy in small panes too.
  codex leaves out blank rows, the folder path and the end of its footer there,
  and agy cuts its screen off, so Noa did not recognise them. A pane too small
  to show the trusting choice still waits for you.
- `+ctl spawn --task` waits for Noa to answer agy's trust screen before it
  sends the task. It gave up with `"sent":false` just before the answer.

## [0.9.46] - 2026-12-24

The agent skills now come with Noa, and workers started in parallel share one
board.

### Added

- `Noa +skills` installs, updates, lists and uninstalls the agent skills for
  Claude Code, Codex and agy without a checkout of the repository. Skills you
  edited or linked yourself are left alone. After upgrading Noa, run
  `"$NOA_BIN" +skills update`. (#386)

### Fixed

- Several `+ctl spawn` commands run at once by one orchestrator open one board.
  Each opened its own, and `close --children` closed only one of them. (#387)
- A `+ctl spawn` whose answer is lost no longer takes the worker of another
  spawn running at the same time and sends it its task. (#387)
- The discussion skill gives the moderator each reply whole. Replies were cut
  at 8192 bytes, which dropped their end or, inside a Japanese character, made
  the brief fail to send.

## [0.9.45] - 2026-12-22

Retried workers get their whole brief again, and Claude 5.6 usage has a cost.

### Fixed

- Agent Usage prices Claude Opus 5.6 and Sonnet 5.6. Their tokens counted as
  unpriced and their cost was missing. (#384)
- The review, verify, competition and discussion skills hand a retried worker
  its full brief; after a correction note it got only that note. (#384)
- Competition contestants see every judge's score and feedback and the mean,
  not the lead judge's alone, and judges other than the lead are told to apply
  the lead's checklist. (#384)
- Noa skill descriptions say when to use the skill first, so Claude Code no
  longer cuts that part off, and four of them are valid strict YAML again.
  (#384)

## [0.9.44] - 2026-12-21

codex and agy can start and drive workers through the Noa skills, several codex
at once included.

### Fixed

- `Noa +ctl` finds its own pane when codex runs it. codex runs the shell
  commands of every pane in one shared background server, which lost
  `NOA_SURFACE_ID` or carried another pane's, so orchestration from codex failed
  with `not running inside a Noa pane`. Several codex can orchestrate at once
  when their commands begin with `export NOA_CALLER=` and the session's id,
  which the skills have them do; without it `+ctl` refuses when more than one
  could be the caller and prints the line to add. (#382)
- The Noa skills tell codex and agy to run `+ctl` outside their sandbox from the
  first call and how, and no longer stop when codex drops `NOA_BIN`. Two
  verifications or competitions in one repository no longer clash on their
  worktree branches. (#382)

## [0.9.43] - 2026-12-21

Workers spawned into a fresh worktree no longer stall on their agent's folder
trust screen.

### Added

- Noa answers the folder trust screen that Claude Code and codex (`Trust
  this folder?`) and agy (`Do you trust the contents of this project?`) open
  on start in a folder not yet trusted, choosing to trust it, in every tab
  whether or not its auto approval is on. Claude Code selects `No, exit`
  first, so Noa moves to `Yes, I trust this folder` before confirming.
  `auto-approve-trust = false` leaves the screen to the user again. (#380)

## [0.9.42] - 2026-12-20

agy and codex workers reach the board timeline from inside their own
sandboxes, and orchestrators close their boards when the work is over.

### Added

- `workflow-control close-boards` closes the boards a repository's Workflow
  runs opened once no agent is on them. (#377)

### Changed

- `noa +ctl close --children` also closes the orchestrator's board once no
  worker is left, and the Noa skills close the boards they used when their
  work is over. (#377)
- `+ctl spawn --tier` starts stronger models: `light`, `standard` and `deep`
  each name newer Claude Code, Codex or Antigravity CLI models or efforts.
- The `[noa-timeline …]` header names the whole `timeline post --from-result`
  command, and the journal's 200-character start of a sent text no longer
  counts the header. (#378)

### Fixed

- Workers whose sandbox blocks Noa (agy, codex) get their summaries onto the
  board timeline: `timeline post` queues them in the worker's `.noa/timeline/`
  and the orchestrator's next `+ctl` command publishes them. (#378)
- `+ctl` says a sandbox hides Noa's config instead of calling the control
  server disabled. (#378)
- `$NOA_RESULT` and `$NOA_BIN` reach codex workers whose
  `shell_environment_policy` drops them. (#378)

## [0.9.41] - 2026-12-19

The sidebar's tab list reaches the panes inside a tab, agents can do from
the shell what the widgets do, and a repository's Workflow runs share one
board.

### Added

- A tab with several panes in the sidebar's tab list
  (`tab-bar-position = sidebar`) shows its pane count and a `▸` mark;
  clicking the mark lists the tab's panes under it, and clicking a pane row
  brings that tab forward with the pane focused. (#374)
- Skills let an agent in a Noa pane do what the Review, Verify, Competition,
  Discussion, Repo Browser, Agent Usage and Scaffold widgets do:
  `noa-review`, `noa-verify`, `noa-competition`, `noa-discussion`,
  `noa-repo-browser`, `noa-agent-usage` and `noa-scaffold`. `noa-tasks` can
  also edit, reopen and start tasks, and `noa-workflow` can pause, resume,
  cancel and retry runs. (#373)

### Fixed

- Workflow runs of one repository show their agents on one board: its
  worktrees (`noa-factory`'s lanes), the planner and a restarted controller
  reuse the open board instead of each opening a tab of its own. A second
  board opens only while the first holds its 20 agents. (#375)
- A Workflow stage that fails before its agent starts can be retried. (#375)
- The first wheel turn up in the sidebar is no longer swallowed after its
  list shrinks. (#374)

## [0.9.40] - 2026-12-17

A window's tabs can be listed in the sidebar instead of a tab bar, on
macOS and Linux.

### Added

- `tab-bar-position = sidebar` lists a window's tabs in the sidebar, one
  row per tab in tab order, in place of the session cards and the top tab
  bar; new windows open with the sidebar shown, and hiding it brings a top
  bar back. The default, `top`, keeps the tab bar where it was. (#370,
  #371)
- On macOS a window opened with `sidebar` holds its tabs in one window with
  no native tab bar; a reload that changes the key applies to windows
  opened afterwards. Off macOS a reload moves the tabs of open windows.
  (#371)
- `sidebar-tab-height` sets the height of one tab row in the sidebar,
  `20..=80` points, default `30`. (#371)
- Settings › Sidebar has rows for Tab Bar Position and Sidebar Tab Height.
  (#371)

### Fixed

- Releasing a press taken by the top tab bar or the sidebar no longer
  reaches a program with mouse reporting in the pane behind it. (#370)
## [0.9.39] - 2026-12-13

The cursor takes Ghostty's colour, opacity and size keys, and three of
noa's own for unfocused panes and a gliding cursor.

### Added

- `cursor-text`, `cursor-opacity`, `adjust-cursor-thickness` and
  `adjust-cursor-height`, as in Ghostty; `cursor-color` and `cursor-text`
  also take `cell-foreground` and `cell-background`. (#368)
- `cursor-style-unfocused` and `cursor-color-unfocused` set the cursor of a
  pane without the keyboard; `none` hides it. (#368)
- `cursor-animation = smooth` glides a focused cursor between cells over
  100ms. (#368)
- Settings › Cursor has a row for each new key. (#368)

### Fixed

- `cursor-color` colours the cursor again; it had been read but not drawn.
  (#368)
## [0.9.38] - 2026-12-12

The board gains ten views, and the board, the app's surfaces and every
widget read, confirm and fail the same way on a light theme as on a dark
one.

### Added

- The board switches between views with `v` / `V` and `--view`: Mission
  Control, Kanban, Swimlane, Matrix, Heat map, Orbit, DAG, Metro, Signal
  and Treemap, beside the list and the flow. (#364)
- Every widget has a screen for loading, empty, no match, failed and
  offline. (#365)

### Changed

- The board draws in inks worked out from the colours the terminal
  reports, so its text holds 4.5:1 and its rules 3:1 on a light theme.
  (#365)
- The board's close confirmation wraps instead of being cut to one line,
  its header shortens in a narrow pane, and a row that waits on a person
  is bold and shows more of what it asks. (#365)
- The sidebar, palette, settings cards, overlays and approval panel share
  state wording, empty and failed states and focus return. (#365)
- Widgets hold their layout at 720×640 and at 150% scale. (#365)
- Agent Dashboard: pressing `X` twice no longer ends a single agent, and
  "end all" acts only on the rows shown under Ended. (#365)
- Agent Usage draws the limit history with its own chart. (#365)
- A widget snapshot takes scripted input (`--keys`, `--click`) on demo
  data only. (#365)

### Fixed

- A widget's confirmation no longer fires on a default Return, or on the
  second press of the key that armed it. (#365)
- Counts, names and targets in a confirmation come from one list, so what
  is named is what is acted on. (#365)

## [0.9.37] - 2026-12-12

The factory runs its units side by side and merges only what its checks
passed, and the widgets share one set of chrome, state wording and keys.

### Added

- `workflow-control` gains `enqueue`, `integrate` and `queue`: an approved
  run is merged through a durable queue, and only the merge commit its
  check passed reaches the branch. (#360)
- `workflow-control wait` blocks until a run needs its follower and prints
  a summary instead of the whole view. (#361)
- Saved metrics reports can be compared across harness evaluations to
  measure quality and timing changes on fixed task sets. (#362)

### Changed

- noa-factory runs units side by side, each in a lane with its own
  worktree and controller, and merges them through the integration queue;
  the human's checkout is no longer switched or required to be clean.
  (#360, #361)
- Workflow, Repo Browser, Discussion, Competition, Review and Agent Usage
  share one header band, toned state tags and Japanese state wording, and
  fit their window instead of pushing the status bar out. (#359)
- Settings rows are grouped under section headings. (#359)
- The widgets build against noa-gpui 0.4.0. (#358)
- The landing page shows the board's fan-out diagram. (#357)

### Fixed

- A Plan, Review or Verify agent that died without a report (crash, login,
  plan or quota) is retried instead of being read as a failed verdict that
  reset Implement and used up a repair attempt. (#362)
- A follower keeps following a failed run while a sibling check still
  works, and the factory's own checks no longer leave files in a lane
  that made the next run there fail. (#361)

## [0.9.36] - 2026-12-10

The board's fan-out diagram reads as a dashboard: each worker's state
shows in its frame, and the loop from the lead back to the lead is one
line.

### Changed

- Worker cards in the fan-out diagram are framed in their state's
  colour, heavy while selected, with the number on the frame and the
  name, model, latest word and state centred inside. (#355)
- The lead and the return are dashed boxes joined to the connectors, so
  the loop from the lead through the workers and back is one line. (#355)
- Latest reports sit in a frame with time and name in columns. (#355)

### Added

- A "Worker states" panel between the lead and the cards draws how many
  workers stand in each state as bars of one scale, when the pane has
  room for it after the diagram. (#355)

## [0.9.35] - 2026-12-10

Panes get a scrollbar you can drag, and wheel scrolling speed is now a
setting.

### Added

- Pointing at a pane's right edge shows its scrollbar, widened over a
  faint track. Dragging the thumb scrolls the pane, and a press on the
  track jumps there and keeps dragging; neither starts a selection or
  reaches a program that uses the mouse. `scrollbar = never` turns it
  off. (#353)
- `mouse-scroll-multiplier` sets how many rows one unit of scrolling
  moves, for trackpads (`precision:N`) and mouse wheels (`discrete:N`)
  apart or both at once (a bare number), as in Ghostty. (#353)

### Changed

- A mouse wheel now scrolls three rows per notch instead of one,
  Ghostty's default; `mouse-scroll-multiplier = discrete:1` restores the
  old speed. Trackpad scrolling is unchanged. (#353)
- The scrollbar thumb shown while a pane is scrolled back is fainter and
  keeps clear of the pane's top and bottom edges. (#353)

## [0.9.34] - 2026-12-10

The board draws an orchestrator's workers as one fan-out diagram, and
making a window taller no longer rebuilds the whole scrollback.

### Added

- When the board is scoped to an orchestrator and the pane is at least
  90 columns by 19 body rows, the Workflow view draws the lead once, a
  grid of cards for the workers under way and a line back to the lead
  with the done count; finished workers are one line each, and the
  latest reports across workers fill the rows left over with their
  wall-clock time. Narrower panes keep the path layout. (#349, #350)

### Changed

- Growing a terminal's height at the same width pulls the rows it
  needs from the scrollback tail instead of reflowing the whole
  history: with 100,000 rows of history, a one-row resize went from a
  127 ms median to 0.15 ms. (#348)
- The board's rules and box borders are brighter, so they show on the
  default background. (#350)

## [0.9.33] - 2026-12-09

Session restore brings back the agent that was running in a pane, and a
waiting permission prompt can be approved from Ember, from a floating
panel, or watched by a script with `+ctl events`.

### Added

- Session restore types the command a pane's program last reported
  through the Program Resume Protocol (OSC 7577, or `OSC 777;noa-resume;`)
  into the restored shell once. Reports count only when signed with the
  pane's `OSC7577_TOKEN`, recent, and from a process under the pane; the
  Claude Code hook reports `claude --resume <session_id>` on SessionStart
  and clears it on SessionEnd. (#344)
- `+ctl events` prints one JSON line per change of a pane's agent state
  until interrupted; `--children` follows workers spawned after the
  start. (#345)
- Ember shows 許可する under a pane waiting for an approval and answers
  the dialog on screen with its first choice. (#345)
- `permission-panel = true` floats a non-activating panel over every app
  with one card per waiting pane, its dialog, 許可する and ペインへ移動.
  Defaults to off and hot-reloads. (#345)

### Changed

- The session file is written with mode 0600, since a resume command can
  carry a secret. (#344)

## [0.9.32] - 2026-12-08

The software factory runs through Workflow: every step is a durable,
replayable Workflow run with a per-run evidence bundle and run metrics,
and ready factory tasks are started from Tasks under a daily budget. The
README, site and docs now lead with running coding agents in parallel.

### Added

- `workflow-control start --request FILE` submits one Start that survives
  a lost reply or a restart by replaying the same file; `--max-effort`
  refuses a graph whose agent stages exceed the cap. (#342)
- Workflow keeps an evidence bundle for every finished attempt under
  `runs/<run-id>/evidence/`, re-hashed against the accepted report;
  `workflow-control paths` and `evidence` list it. (#342)
- `workflow-control metrics` reports lead time, rework, first-pass yield
  and approval waits from saved runs, as a table or JSON. (#342)
- `tasks-intake run` starts ready local tasks labelled `factory` through
  Workflow, one per invocation and capped per day. (#342)
- Skills: helper scripts for `noa-tasks`, `noa-workflow` and the widget
  skills, and a guide to installing and choosing Noa's agent skills.
  (#339, #340)

### Changed

- `noa-factory` starts each spec and unit step as a Workflow run instead
  of spawning worker panes. (#342)
- README, site, FEATURES, About text and `--version` describe Noa as the
  terminal for running coding agents in parallel; the site's latency
  figure is the measured 25 µs median and the stale idle-RSS figure is
  removed. (#338, #339)

### Fixed

- `noa-tasks` close keeps a task body's bytes as they were, and
  `noa-workflow` uses a `mktemp -d` scratch directory instead of an unset
  `$TMPDIR`. (#341)

## [0.9.31] - 2026-12-06

Ember conversations with agy reply again, and Ember gets past the folder
trust prompt of claude and agy on its own.

### Changed

- Ember answers the folder trust prompt of claude and agy in any scope,
  including your project; codex's is still left to you. (#336)

### Fixed

- Ember: an agy conversation in a project no longer stops at 要確認 on a
  read of `.git/HEAD`; read-only agy turns may read the project, and
  commands and writes to it stay denied. (#336)

## [0.9.30] - 2026-12-06

The in-window overlays became legible and editable, config keys and their
spellings are defined once so `+show-config` prints every key, and the
sidebar leaves floating panes out.

### Added

- Command palette: a caret-aware query editor, a contiguous-substring match
  highlight, an "N / total" position counter and an actionable empty state.
  (#331)
- Theme card: the theme list fills the card, with a filter field, chips,
  accent selection and empty states. (#331)
- Skills: `noa-workflow` teaches an agent to start and follow a Workflow run
  through `workflow-control`, approve the draft-PR gate and answer an agent's
  question or permission request.

### Changed

- Settings rows have separate label, value and badge columns, scroll cues
  and a wrapped description; a save error offers retry or discard. (#331)
- Overlay footers, the Session Overview hint bar, context-menu shortcuts and
  the undo toast show the platform's key labels; Alt+1-N switches tabs off
  macOS. (#331)
- `+show-config` prints every key the parser reads, secrets redacted, and its
  output reads back as the same config. (#332)
- The Settings panel writes `macos-option-as-alt` as `false`/`true`, as
  Ghostty spells it; `none`/`both` still load. (#332)
- Sidebar: floating panes no longer get a card of their own;
  NextNotification still reveals a float in attention. (#334)

### Fixed

- Ctrl/Cmd chords no longer type letters into overlay fields. (#331)
- A long sidebar rename keeps its tail and caret visible, and palette IME
  composition is drawn at the caret. (#331)
- Sidebar names are ellipsized before the updated time. (#331)
- An empty `copy-on-select`, `right-click-action`, `middle-click-action` or
  `mouse-shift-capture` resets the key instead of reporting it invalid; an
  empty or invalid `file-link-editor` resets to the default. (#332)

## [0.9.29] - 2026-12-05

Local bot clients can drive the Workflow runner through `workflow-control`,
parity fuzzing with malformed sequences fixed VT, resize, config, input and
IPC bugs, and shaping, selection drags and OSC 8 links got faster.

### Added

- Workflow: trusted local bot clients share the runner with Noa's windows
  through a private, same-user Unix socket. Commands carry request IDs and
  the expected store, run and planning identities; a duplicate request
  returns the saved outcome and an uncertain one is reported, never
  replayed. `docs/BOT.md` describes the API. (#327)
- `workflow-control serve|status|submit|receipt|run` ships in the macOS app's
  Helpers directory and the Linux tarball. `run --repo PATH --run-id ID`
  reads a saved run without a live controller. (#327, #328)

### Changed

- Terminal: standard CSI controls with intermediates, private markers or
  extra parameters are ignored, and ED/EL take only their defined modes (ED
  22 added), as in Ghostty v1.3.1. A CUP with three parameters, for example,
  now does nothing. (#325)
- An unbracketed multi-line paste sends newlines as CR, as in Ghostty. (#325)

### Fixed

- Terminal: SGR colon sub-parameters are grouped as Ghostty groups them; a
  trailing `;` no longer adds an empty parameter; DECSCUSR with no parameter
  selects the configured default; DECSC/DECRC save and restore the character
  sets; REP maps through the current character set; OSC 10/11/12 accept
  several parameters, `#RGB` through `#RRRRGGGGBBBB` and X11 names. (#325)
- Resize: the pending-wrap state survives a resize; growing rows with the
  cursor on the bottom row pulls history back; the alternate screen and the
  primary screen with DECAWM off are not reflowed; new cells are default
  blanks, which stops scrollback from growing on every resize. (#325)
- Config: a quoted `"?path"` include is a literal path; an empty value resets
  `theme`, the launch keys and the list keys; colours accept X11 names and
  `#RGB`; `font-feature` accepts list syntax; the import keeps every key the
  parser reads. (#325)
- Input: Home/End follow DECCKM; Kitty keypad keys with Num Lock off report
  navigation codes; mouse buttons 8 and 9 are reported and drags track every
  held button; wheel deltas accumulate fractions of a row. (#325)
- IPC: scope is checked before params; responses over 1 MiB answer -32005
  instead of dropping the connection. (#325)
- Workflow: the bot runner queue holds at most 16 waiting commands and
  refuses more with `unavailable`; a timed-out or disconnected owner window
  recovers the outcome from the command's saved receipt instead of reporting
  an accepted Start as unknown. Receipts are validated in replies and errors,
  and `expected_run_id`/`expected_planning_id` are required. (#328, #329)

### Performance

- Shaping keeps each parsed `rustybuzz` face: a shape-cache miss is about 55%
  faster and a warm hit about 92%. (#326)
- A selection change rebuilds only the rows it touches; a drag frame drops
  from about 2.7 ms to 50 µs. (#326)
- OSC 8 links are interned from the sequence bytes and stored once. (#326)

## [0.9.28] - 2026-12-01

The VT core now matches the released Ghostty v1.3.1 under differential
fuzzing, and Ghostty's launch settings (`command`, `working-directory`,
`env`, `term`, `shell-integration`) and `selection-word-chars` are supported.

### Added

- Launch settings from Ghostty's config: `command` (another shell, still
  started as a login shell with shell integration, or any program or
  command line, with `direct:` and `shell:` prefixes), `initial-command`
  (first pane only; `-e` wins), `working-directory` (`inherit`, `home` or a
  path), `window-inherit-working-directory`, repeatable `env` (`KEY=VALUE`,
  `KEY=` to remove, empty to clear), `term`, and `shell-integration`
  (`detect`, `none`, `bash`, `zsh`, `fish`). They apply to every new local
  pane, including after a live reload, are kept by
  `--import-ghostty-config`, and are printed by `+show-config`. The CLI
  gains `--working-directory=DIR`, which also opens a fresh window instead
  of restoring the session. (#321)
- `selection-word-chars` sets the characters that end a double-clicked word
  (and a Quick Look lookup), replacing the built-in boundary set; it
  applies to open panes on reload. (#321)
- `scripts/parity-oracle.sh` replays the parity fixtures in a real xterm and
  diffs screen contents, renditions, cursor reports and replies against noa.
  The fixture corpus grows from 20 to 104 cases; fixtures that are known to
  differ from xterm say why (`## divergence:`). (#319)
- `scripts/parity-oracle.sh --reference ghostty` replays the fixtures in
  Ghostty's own VT core (the `ghostty-web` npm package's WebAssembly build,
  fetched at run time and checked against a pinned sha512) and compares every
  cell, colour and style flag, background colour erase included. Known
  differences are declared per fixture (`## ghostty-divergence:`). The four
  fixtures whose Ghostty behavior was unverified now match Ghostty. (#320)
- `--fuzz N` generates random control sequences, compares noa with Ghostty,
  and shrinks each divergence to a minimal case (`--fuzz-out` writes them as
  fixtures for triage against xterm). The corpus grows to 123 fixtures. (#320)
- The Ghostty reference is now the released Ghostty v1.3.1 (the
  `@wterm/ghostty` npm package's WebAssembly build, pinned by its sha512)
  instead of an unpinned `ghostty-web` build, and it also compares
  underline styles and colours, the cursor and each row's soft-wrap flag.
  Fixtures can declare a Ghostty difference as `extension:` or `defect:`;
  `unverified:` is gone for Ghostty. The fuzzer also generates DECSLRM,
  origin and insert modes, mode 2027, RIS and underline styles. The corpus
  grows to 150 fixtures. (#322)

### Changed

- The VT core now matches the released Ghostty v1.3.1 under differential
  fuzzing (no divergence in 220,000 random cases), where noa followed xterm
  or got it wrong before:
  - a row is soft-wrapped only when text wraps from the screen's last
    column (not at a DECSLRM right margin); IL, DL, SU and SD clear the
    wrap of the rows they move, EL 0, ECH, DCH and ED 0 end the cursor
    row's wrap, and a scroll that keeps no scrollback recycles the retired
    row with its flag, so copy and reflow join lines as Ghostty does;
  - an explicit 0 makes CHT, CBT, IL, DL, DCH, SU and SD do nothing, and
    HPR and VPR clear the wrap latch without moving;
  - HPR, VPR, CHA, HPA and VPA move like a CUP to the cursor's position,
    so in origin mode the other coordinate gains the margin offset;
  - CUB is stopped only by column 1, CBT at the left margin only in origin
    mode, a tab right of the margins does not move, a wrap lands on the left
    margin, IND/RI outside the margins at the region edge do nothing, NEL
    indexes before returning, `CSI s` is DECSLRM while DECLRMM is set, and
    setting DECLRMM leaves the cursor alone;
  - DECALN paints the pen colours and turns origin mode off;
  - `?1049h` on the alternate screen and `?1047l` erase with the pen's
    background, a cursor saved there survives, and REP repeats the last
    character printed on either screen;
  - RI that scrolls keeps the wrap latch, and with autowrap off it survives
    CBT, later prints and a dropped wide character;
  - the cell a wrapping wide character skips takes the whole pen, and ECH
    and DCH reset such fillers; a DECSLRM scroll that splits a wide
    character keeps the halves' style;
  - in insert mode a wide character inserts before it wraps and not when
    dropped; combining marks attach where Ghostty attaches them, with and
    without mode 2027. (#322)

### Fixed

- Terminal: the cursor (position, pending wrap, SGR pen), scroll margins and
  tab stops are shared by the primary and alternate screens, as in xterm and
  Ghostty. Leaving `?47`/`?1047` no longer puts the cursor back where the
  primary screen last had it, and `?1049h` no longer starts the alternate
  screen with its own margins and tab stops. (#319)
- Terminal: CUU from below the scroll region stops at the top margin, and CUD
  from above it at the bottom margin. (#319)
- Terminal: IL and DL move the cursor to the left margin. (#319)
- Terminal: HT, CHT and CBT keep the pending-wrap state, so the next
  character still wraps. (#319)
- Terminal, found by fuzzing against Ghostty and confirmed by xterm:
  - DECRC, SCORC, `?1048l` and `?1049l` with nothing saved restore the
    power-on cursor (home, default pen, origin mode off) instead of nothing.
  - EL and ED clear the pending-wrap state, so the next character overwrites
    the last column instead of wrapping.
  - IL and DL outside the scroll region leave the pending-wrap state alone.
  - SD with an explicit 0 scrolls nothing.
  - VPR is stopped by the bottom margin only in origin mode.
  - DECALN resets the scroll region and left/right margins and clears the
    pen's attribute flags.
  - With autowrap off, a wide character that does not fit is dropped without
    erasing the last cell.
  - `?1049l` no longer clears the alternate screen (only `?1049h` does, on
    entry); setting `?1049` again while on the alternate screen keeps the
    cursor, saves it on that screen and clears the pending-wrap state, as
    does leaving with `?1047l`. (#320)
- Workflow: snapshots keep staged additions, renames and deletions, also
  when mixed with unstaged edits. A repair that invalidates a check already
  waiting for an automatic retry starts a fresh retry round instead of
  waiting for the old deadline or recording the failed attempt twice. (#316)
- Ember: refuse snapshots, change worktrees, summaries, removal and diff
  previews while tracked files are marked `assume-unchanged` or
  `skip-worktree`, so hidden edits cannot be lost. A control request has two
  seconds in total to arrive; a delayed acknowledgement keeps the draft and
  selected sources when its scope changed meanwhile. (#317)
- `scripts/install-agent-skill.sh` uses each `--dir` path literally
  (spaces, wildcards, newlines), and the agent notification hook ignores JSON
  nested beyond the decoder's limit instead of failing. (#318)

### Performance

- Scrollback: a two-entry style memo in the scrollback style table cuts
  lookups when output alternates between two styles. (#323)

## [0.9.27] - 2026-11-29

Repository widgets gain richer layout and state controls, and the Review,
Discussion, Repo Browser, Agent Dashboard, Agent Usage and Tasks widgets let
earlier results feed the next piece of work.

### Added

- Repository widgets: `card` and `divider` components, text variants, semantic
  tones, metric descriptions, empty-state text, row wrapping/alignment, button
  variants, data-bound `disabled` and `visible` on every node. Existing
  `noa.widget/v1` definitions remain valid; hidden inputs keep drafts,
  selections and IME composition, and disabled or hidden controls reject
  submissions. (#307)
- Review: re-reviews assess each previous finding as resolved, persists,
  unverified or out of scope against the current snapshot, shown in a
  comparison tab and the Markdown report. The coverage matrix can start a
  follow-up review limited to files no reviewer covered. (#308)
- Discussion: search history, reuse a discussion's settings, start a follow-up
  carrying a frozen outcome, and save individual next actions to Tasks through
  a preview. None of these start an agent automatically. (#310)
- Repo Browser: choose a per-repository comparison base (branch, remote
  branch, tag or commit; also `--base=REF`), filter files with `path:`,
  `status:`, `-path:` and `-status:`, and keep inspecting local Git state while
  the Noa control server is unavailable. See `docs/REPO_BROWSER.md`. (#314)
- Agent Dashboard: inspect and search the recorded instruction body, copy it,
  or prepare an editable multi-line draft with explicit sending. The original
  record's completeness and timestamp are shown; partial and legacy records
  cannot silently become complete prompts. (#312)
- Agent Dashboard: preview, copy and save a frozen Markdown handoff for one
  worker or the current scope and filter, including closed workers. Result
  reads run off the UI thread; missing and truncated content is explicit.
  Saves create private files without overwriting existing ones. (#312)
- Agent Usage: search and page through every project, select one to inspect
  its tokens, models, daily activity and skills, and restore that selection.
  Compare completed hours against the corresponding previous day/week/month,
  keeping missing measurements distinct from recorded zeroes. (#311)
- Agent Usage: copy aggregate JSON/CSV reports or export them headlessly with
  `--export`, `--format` and `--project`. Reports retain scope, coverage and
  unknown/partial values; file exports refuse existing destinations and do
  not launch provider CLIs or read credentials. See `docs/AGENT_USAGE.md`. (#311)
- Tasks: **着手可能** and **依存待ち** queues resolve prerequisites across
  all available task sources. `ready:` / `is:ready` and `waiting:` /
  `is:waiting` can be combined with existing searches and saved views. (#309)
- Tasks: follow parents, children, prerequisites and dependents from task
  detail, see child progress, and return to the previous view. Missing
  source tasks are shown explicitly and never assumed complete. (#309)
- Tasks: **今日が期限**, **期限超過**, due-date sorting, relative due searches
  and date-range queries make stored plans usable for daily work. (#309)

### Fixed

- Agent Dashboard: strip exact internal Timeline headers from recorded task
  summaries and reuse; reject journals belonging to a different known spawn.
  Multi-line sending requires bracketed-paste mode and keeps rejected drafts. (#312)
- Workflow: a PR stage that stops before its push (expired GitHub
  authentication, a failed base check or a changed target) fails and can be
  retried instead of locking the run as uncertain. PR URLs are matched to
  the repository regardless of name case. (#313)
- Workflow: approval waits for every Review and Verify stage, retrying an
  approval refused for a changed target re-verifies that change from
  Implement, automatic retries are bounded per round, and a run canceled
  before it started ends as canceled. (#313)
- Workflow: approval, retry and repair are disabled when the run would
  refuse them; editing a stage keeps generated timeouts and titles that
  were not changed; a worker that exited with an unknown status is no
  longer shown as working; snapshot errors name the refused untracked entry. (#313)
- Tasks: validate the persisted plan and current local/code task sources
  immediately before starting work. A newly unresolved prerequisite or
  damaged plan refuses the start before creating execution artifacts.
  GitHub checks use the latest fetched submission snapshot and do not
  combine a changed issue listing with an older cached description. (#309)

## [0.9.26] - 2026-11-29

Ember can search and page through retained history, reuse an ended run as a
new request, and preview a change's worktree diff.

### Added

- Ember: search the selected scope's retained conversation and activity, and
  read older conversations in pages of 60 messages without exporting the store.
  (#302)
- Ember: prepare an editable request from an ended run, preserving its frozen
  sources, or explicitly reference a completed result for a new instruction.
  Submission creates a separate run and revalidates the source; preparing a
  draft never starts an agent. See `docs/EMBER.md`. (#302)
- Ember: inspect an ended change's actual worktree diff and new text files
  against its original base. The bounded, read-only preview runs separately
  from message/stop handling and rejects stale worktree identities. (#302)

### Fixed

- Ember: refuse partial clone and promisor settings before project checks and
  worktree operations, preventing missing Git objects from starting remote
  helpers or writing fetched objects during those operations. Validate a new
  worktree's conditional Git configuration before its first checkout, and
  preserve unexpected files instead of overwriting them during setup. (#305)
- Ember: discard stale artifact, export, attachment and Workflow handoff previews
  after navigation or another preview, and retain memory edit conflicts when a
  retried save receipt includes a newer revision from another window. (#305)
- Ember: explain that clearing a scope removes its requests, artifacts, handoff
  copies and removable owned worktrees as well as its conversation. (#305)
- Ember: changes delegated by a conversation inherit its frozen attachments
  and explicit result reference. A delegation based on invalidated history or
  memory is refused with an explanation. (#302)
- Ember: project requests retain their Git repository identity across request
  kinds and check it again before dispatch. An empty `.git` directory no longer
  enables the change-request UI. (#302)

## [0.9.25] - 2026-11-29

Ember runs on Noa's own agent panes, and Tasks and Workflow can turn a single
request into an editable plan.

### Added

- Tasks: **Noaに計画を依頼** sends one described result to an installed Claude
  or Codex CLI, which returns a previewable plan of steps with instructions,
  completion conditions, labels, priority, estimate and dependencies.
  **工程を作成** registers the plan as ordinary local tasks without starting
  any agent; an interrupted registration is recovered without duplicating
  steps. See `docs/specs/tasks-workspace.md`. (#298)
- Workflow: **Noaに工程を作成してもらう** asks Noa's orchestrator to build a
  complete, validated graph with instructions for every stage from the
  objective. The result stays an editable, undoable draft and starts nothing
  until **このフローで開始**. See `docs/WORKFLOW.md`. (#299)
- Control API: `Panel.autoApprove` reports a tab's agent auto approval. (#300)

### Changed

- Ember: requests run through claude, codex or agy (chosen in Settings) in
  Noa agent panes instead of the OpenAI API, so no API key is needed and the
  agent can read the project. Conversation, research and document runs are
  read-only and fail as 要確認 if the project changes. Change requests run in
  a dedicated git worktree with change detection on the user's checkout and
  shared Git area, and hand off to Workflow when done. Noa's control server
  must allow the `read`, `control` and `input` scopes. Ember's store moves to
  schema 2 with an automatic migration. See `docs/EMBER.md`. (#300)

## [0.9.24] - 2026-11-29

A conversation-first redesign of the Ember assistant.

### Changed

- Ember: the window is organized around the conversation, with conversation,
  activity, memory and settings pages in a horizontal tab bar. Messages sit in
  a centered reading column with the composer kept below, an empty
  conversation offers editable starter drafts, and up to three recent activity
  cards show background requests alongside the conversation. The Activity page
  filters requests by All, Active, Completed and Needs attention. The
  conversation shows the selected scope's latest 60 messages. See
  `docs/EMBER.md`. (#296)

## [0.9.23] - 2026-11-29

A persistent personal assistant widget, faster plain-text and OSC parsing, and
hardened Review, Verify and Workflow runs.

### Added

- Ember: View → Ember, `ember.open` in the command palette, or the Ember
  menu-bar entry opens a persistent assistant window with conversation,
  requests, memory and settings pages. It answers in conversation, produces
  Markdown documents and research reports from explicitly shared files as
  independent background requests, keeps only the preferences the user saves,
  and hands a reviewable draft to Workflow's unstarted form. It uses an OpenAI
  API key from the environment or the macOS Keychain and ships in the macOS
  bundle. See `docs/EMBER.md`. (#294)

### Performance

- Plain ASCII text after a narrow ASCII character is written straight from the
  source bytes (mixed ASCII/SGR/cursor flood about 19% fewer instructions). (#290)
- Shell-mark eviction is constant time, the Style hash is written once, and OSC
  string screening no longer allocates (OSC 8 link floods about 31% fewer
  instructions). (#289)

### Fixed

- Review captures Git changes without running repository filters or hooks or
  refreshing the original index. Type changes, index-only removals, and paths
  containing spaces or literal backslashes keep the correct snapshot and
  finding locations.
- Review opens snapshot, reply, and report files through their parent directory
  descriptors, rejects non-regular reply files without blocking, and refuses
  symlinked session logs. Relative working directories are resolved before
  agents start.
- Review keeps correction attempts available when an old rejected reply cannot
  be removed, backs off after connection failures, and bounds the installed-agent
  probe's output while cleaning up its child processes. Resuming a session checks
  its panel and round limit, and finding updates preserve a non-empty rationale.
- Review prevents duplicate starts, reveals findings reached through links even
  when filters hide them, and shows cumulative file coverage consistently in the
  matrix and report. Footer controls and their keyboard focus rings stay inside
  the window at compact sizes.
- Verify rejects blocking reply files and reads, replaces, or removes them
  through checked directory handles. Re-run status errors no longer stop
  timeout monitoring, and stored logs are rechecked before being displayed
  or quoted to the judge or repair agent.
- Verify prevents duplicate starts and stale file-dialog or confirmation
  answers from acting on another verification. Agent detection bounds its
  output and closes the read pipe when the check ends.
- Verify rejects ambiguous criterion/defect IDs and misleading verdict
  blockers, and preserves shell backticks and Markdown fences in evidence
  reports and agent briefs.
- Workflow opens saved runs with their graph, history, and evidence in a
  read-only window. Narrow-window resizing keeps the inspector in bounds;
  invalid form input can be undone or replaced by a conflict reload, and
  newly saved assignment presets appear without leaving settings.
- Workflow reconciles a stage's response timeout once per attempt, keeps
  queued work from starting after cancellation or a run limit, and waits
  for every Plan stage before starting the implementation writer.
- Failed Workflow reports retain their evidence for inspection and repair.
  Repair inputs are copied with their recorded hashes checked, and past
  evidence identifies its original attempt and target. Answers are bound
  to the displayed run and attempt instead of a reused stage name.
- Workflow captures Git patches independently of color, prefix, and
  submodule display settings, detects hidden submodule changes, and
  preserves trailing whitespace in repository paths.

## [0.9.22] - 2026-11-28

Exact handoffs between task widgets, reported processing state for widget
events, shared widget appearance settings, and safer control-client requests.

### Added

- Tasks can open Review or Verify prefilled for the exact recorded commit of
  a task's run, and **Workflow で進める** hands the selected task to Workflow's
  setup form; Workflow publishes bounded result summaries back to the task.
  Scaffold can open the task it created, and the Tasks calendar separates
  due-date plans from actual runs. See `docs/TASKS.md` and
  `docs/WIDGET_USABILITY.md`. (#287)
- Widget Appearance Settings (`widget-settings.open`, or any helper's
  `--widget-settings`) saves appearance, text size and spacing shared by all
  widgets. Tasks and Review support 720-pixel compact layouts, and the
  command palette finds widgets by Japanese purpose words. (#287)
- Repository widget consumers report the processing state of a button event
  (`running`, `waiting`, `completed`, `failed`) with `Noa +ctl widget report`;
  the host shows an accepted event as awaiting a response rather than done.
  The catalog keeps valid definitions visible beside per-package
  diagnostics, and previews step through the package's fixtures. See
  `docs/REPOSITORY_WIDGETS.md`. (#287)
- Verify shows bounded PNG/JPEG/WebP evidence thumbnails with a native image
  window, checking stored bytes and digests before decoding. See
  `docs/VERIFY.md`. (#287)

### Fixed

- The control server rejects a request envelope that is not a JSON object
  with `-32600` and keeps the connection open. The Rust client refuses a
  request over the 256 KiB frame limit before sending it and treats a missing
  or false `ok` acknowledgement as a protocol error. (#286)
- Workflow keeps a worker spawn that timed out with `-32009`
  (`OutcomeUnknown`) uncertain instead of retryable, and a saved cancellation
  stops a worker discovered later. (#286)

## [0.9.21] - 2026-11-27

A native visual editor and runner for the development cycle, and typed text
and packaged images in repository widgets.

### Added

- Workflow: View → Workflow on macOS, or Open Workflow in the command
  palette, opens a native editor that lays out a development cycle as
  connected stages with typed inputs and outputs. The standard graph plans
  and implements a change, reviews and verifies it in separate worktrees,
  waits for a person's approval of that exact target and evidence, and
  creates a draft pull request. Runs record the graph version and repository
  state each result belongs to, and stage reports and evidence open in a
  read-only viewer that checks their recorded SHA-256. Agents cannot approve
  a run, and the runner does not accept agent permission prompts. The
  `Noa Workflow` helper ships in the macOS bundle and the Linux package. See
  `docs/WORKFLOW.md`. (#282)
- Repository widgets gain a `text-input` component whose typed text a button
  sends in its event payload, and an `image` component that shows PNG, JPEG
  or still WebP files packaged under the widget's `assets/` directory. Caret,
  selection and an in-progress IME composition survive live data updates.
  Assets are size-bounded and covered by the definition digest. See
  `docs/REPOSITORY_WIDGETS.md`. (#283)

### Fixed

- The board timeline follows its live orchestrator when it is rebound to a
  different board, instead of staying on the old history. Explicit board IDs
  and the history of closed orchestrators remain readable. Visit counts and
  post details are kept separate when the board changes.
- Timeline worker and agent filters remain selected when a search returns
  no posts. Failed reads show the cause, and `r` retries the current search
  or open post. Empty timelines explain how results are published.
- The orchestration skill's two-step spawn/send examples now register new
  tasks with `--new-run` and explain publishing a worker summary; ordinary
  state reports and result files do not create timeline posts.

## [0.9.20] - 2026-11-27

Repository-defined widgets that agents open and update from a JSON
manifest, and guided project setup in Scaffold.

### Added

- Repository widgets: agents share declarative
  `.noa-widgets/<id>/widget.json` packages, render native views with the
  bundled `widget-host`, and use `Noa +ctl widget` to open instances, replace
  schema-validated data with revision checks, and consume durable button
  events. `Repository Widgets…` opens the current worktree's catalog; schema,
  validation and fixture/PNG previews work without the control server. A
  manifest cannot run a shell, JavaScript, HTML, a repository binary or an
  arbitrary network request. The `noa-widgets` and `noa-widget-creator`
  repository skills cover using and authoring packages. See
  `docs/REPOSITORY_WIDGETS.md`. (#278)
- Scaffold guides setting up a project before it has a Noa registry: it shows
  which development instructions, rules and verification entry points are
  present, the next step for anything missing, and registers assets or hands
  a setup task to Tasks. It reads files only; it does not install tools, run
  project commands or start an agent. See `docs/SCAFFOLD.md`. (#279)

## [0.9.19] - 2026-11-27

A Linear-style planning workspace in Tasks, a scaffold widget that checks
widget registration, a one-list Agent Dashboard, and reverification in
Verify.

### Added

- Tasks gains a personal workspace with a default List, navigation sidebar,
  manual work states separate from agent/source state, priorities, assignees,
  project/cycle groupings, due dates, estimates, parent/dependency links and
  local comments/activity. Inline edits, multiple selection, atomic bulk
  updates, undo, pins, manual list ordering, a command palette and saved views
  keep frequent operations in the window. Search covers available bodies,
  comments and properties with qualifiers and negation. Per-repository local
  metadata and view preferences persist with conflict detection; GitHub stays
  read-only. The existing Board, Timeline and Calendar remain views of source
  state and execution history, without due-date scheduling. (#275)
- Orchestration panes show a colored role strip with an Orchestrator or Board
  label, keeping the coordinator recognizable even after its last worker
  closes. The strip reserves space above the terminal instead of covering
  its output. (#273)
- The board gains a workflow view (`v`) of the actual delegation links from
  orchestrator to workers and their children, with state and progress counts
  and the existing worker controls. (#273)
- The board timeline gains a compact one-post-per-line view (`c`), a loaded
  post count and selection indicator, and one-step search and filter reset
  (`F`). Switching density preserves the selected post and pending
  updates. (#273)
- Verify gains result filters for unresolved required criteria, failed
  rulings, differing re-runs, blocked checks and untested criteria. A result
  opens its cited evidence and returns to the same filtered matrix. Older
  rulings, progress details and secondary actions open on demand. (#274)
- Verify can reuse structured criteria when rechecking a changed target,
  preserving their ids, order, verification methods, priorities and sources.
  A fresh confirmation precedes verification; the report compares the two
  target versions and labels criteria as resolved, continuing, newly failing,
  newly runnable or unconfirmed. Previous results do not count in the new
  run. (#274)
- Verify keeps execution settings behind a disclosure while automatic
  assignment stays visible, and switches its three panes to navigation at
  narrow widths down to 720 × 640. Stored images can be compared side by side
  with zoom in a local browser page; native media cards remain
  placeholders. (#274)
- Scaffold (`widgets/scaffold`): View → Scaffold and the palette's Open
  Scaffold open a window that lists a repository's development assets and
  the registration gaps found, each with `file:line` evidence, records
  decisions and turns a gap into a local task for the Tasks widget. It never
  runs code from the scanned repository. `scripts/bundle-macos.sh` ships it
  as `Noa Scaffold`. (#271)

### Changed

- Agent Dashboard's operations view is one list with a row per worker pane
  (not per task) instead of five panels. Rows put approvals, inputs and
  failures first, longest wait first, then running workers in a stable order
  a clock tick never changes; each row shows its state, task and latest
  report with its parent, agent, wait or last update, and one action. A
  現在 / 要対応 / 終了 switch (keys 1–3) replaces the panel toggles, and one
  attention definition (approval, input, failure; never a notice or quiet
  output) now drives the counts, the switch, `state:要対応` search,
  statistics and the map. Quiet output reads 実行中 with 出力未変化 N分, and
  終了 never says 成功. The drawer leads with the reason and the actions and
  keeps the log and run info (model, effort, branch, cwd) collapsed;
  statistics, map and timeline open from 分析. The link state reads 同期済み
  or 最後の受信から N秒. Saved version 1 preferences load into 現在. (#276)
- Review, Verify and Competition start views put the past-runs list beside
  the form in two columns, as Discussion's does. (#269)
- Discussion, Review and Competition put state, content and the next action
  first: secondary details collapse, session controls gather in one Actions
  panel, failures and pending decisions stay visible, and drafts, selections
  and focus survive updates. Closed discussions and competitions hide the
  composer. (#272)

### Fixed

- Verify includes unsaved criterion edits when starting verification and
  persists the validated edits and freeze in one batch. Invalid edits keep
  the confirmation open without partially changing the accepted criteria. (#274)
- Verify labels a matching re-run as an exit-code match, makes clear that
  output content was not compared, and flags a missing stored re-run log.
  Clearing a known failed result requires stored evidence; an observation
  alone cannot clear it. (#274)
- Tasks reloads previously opened GitHub issue bodies and comments when a
  refreshed listing reports a newer issue update, keeping unchanged details
  cached and retaining retry behavior after a failed detail fetch. (#275)

## [0.9.18] - 2026-11-26

Automatic worker assignment in the agent widgets, a durable board timeline
of worker results, and links from a task to everything done for it.

### Added

- Review, Verify, Discussion, Competition and Tasks: 「自動で割り当て」 lets
  claude or codex pick the agent, model and effort for every worker slot from
  the run's content, with a reason per slot, shown in the form before the run
  starts and recorded in the run's log. (#265)
- Board timeline: each board keeps a durable, append-only feed of what its
  workers did (summary, outcome, checks, open issues, artifacts) that
  outlives the pane, the board and Noa. People read it in `+ctl board`,
  agents through `+ctl timeline` and the `noa.timeline.*` JSON-RPC methods
  (advertised as `boardTimelineV1` in `noa.hello`); workers post explicitly
  and the Tasks, Review, Verify, Discussion and Competition widgets post at
  confirmed results. Posting never starts work. (#266)
- Tasks: a task's detail gains 「関連成果」, which lists its runs, the
  versions of its change (v1, v2, …), every Review and Verify session with
  the version it checked and its outcome, the latest version's missing
  checks (「未登録」) and its PRs, and opens each of them. Review and Verify
  windows link back to the task they came from. (#261)

### Fixed

- Agent widgets: a failed 「自動で割り当て」 showed 「…終了しました（logout）」,
  the line an interactive login bash prints as it exits, instead of the
  planner's error; the trailing `logout` is now skipped. (#267)
- Tasks: the same code marker text in two files could select the wrong
  marker; a marker is now selected by key and path. (#261)

## [0.9.17] - 2026-11-25

A tasks widget that hands local tasks, GitHub issues and code markers to
agents, and skill statistics in Agent Usage.

### Added

- Tasks (`widgets/tasks`): View → Tasks (and the command palette's Open
  Tasks) opens a window per repository that lists its local tasks
  (`.noa/tasks/*.md`), its GitHub issues (read-only, through `gh`) and the
  `TODO:` / `FIXME:` / `#TODO(agent):` markers in its tracked files
  together, in four columns derived from what happened (未着手 / 実行中 /
  確認待ち / 完了), or as a list, a 14-day timeline or a month calendar.
  実行 hands a task to claude, codex or agy, attended, in this work tree or
  a new worktree, as a float on the repository's board tab; the agent's
  report shows beside the task. Nothing auto-closes: 完了 is the person's
  call. `skills/noa-tasks` documents the local task format for agents.
  `scripts/bundle-macos.sh` ships it as `Noa Tasks`. (#259)
- Agent Usage: the 統計 tab lists skill uses (skill, agent, uses, sessions,
  projects, last use) for the chosen period and agent, and the project table
  counts each project's skill uses. Claude Code's come from `Skill` tool
  calls and from slash commands that ran a skill (built-ins such as `/clear`
  are not counted); Codex's from reads of a skill's `SKILL.md` in its skill
  directories, once per skill per turn; agy records none. The statistics
  index is rebuilt once on the first start.

### Fixed

- Agent Usage: in the project table, a project only agy worked in showed
  `0` tokens under 全体 although agy records no tokens; it now shows `—`, as
  under agy. A project agy worked in beside Claude Code or Codex marks its
  token and skill counts as partial (`(一部)`). (#257)

## [0.9.16] - 2026-11-25

A verification widget, an Agent Usage window, multi-judge competitions, and
agent widgets that run their agents as floats on a board tab.

### Added

- Verify (`widgets/verify`): View → Verify (and the command palette's Open
  Verify) opens a multi-agent window that checks whether a change does what
  it claims by running things. A judge drafts acceptance criteria (which the
  person can edit before verification starts), verifiers with a strategy
  each (仕様適合 / 反証 / 回帰 / 実機・E2E / 非機能 / custom) work in their own
  detached worktree or a shared read-only one, and evidence (logs,
  screenshots, videos) is copied, hashed and, for commands marked
  `rerun: true`, run again in the verifier's pane. `verified` needs a
  matched re-run or two independent passes, and the verdict (合格 /
  条件付き合格 / 不合格 / 判定不能) must follow from the rulings. Round 2 and
  later cross-check each other's results. The board has a criteria ×
  verifier matrix, evidence list and gallery, defects, a Markdown report,
  修正を依頼 and 同じ設定で再検証. `scripts/bundle-macos.sh` ships it as
  `Noa Verify`.
- `noa.newTab` takes `board: true`: the tab runs `noa +ctl board --of self`
  and is its own orchestrator, so floats spawned with `parentPaneId` set to
  it are stowed on it. `noa.hello` gains a `capabilities` array that lists
  `boardTab`.
- ペインをすべて閉じる in the review, discussion, competition and verify
  widgets closes every agent pane (and the board tab) the session started,
  once the session has ended. Panes Noa could not confirm closed are listed.
- Linux: `scripts/package-linux.sh` ships the widget programs (agent
  dashboard, repo browser, discussion, competition, review, agent usage) in
  the tarball's `libexec/noa/`, `install.sh` installs and uninstalls them,
  and Noa looks for them in `libexec/noa` beside its `bin/`.
- Agent Usage (`widgets/agent-usage`): View → Agent Usage (and the command
  palette's Open Agent Usage) opens a window with the usage limits of Claude
  Code, Codex and Antigravity (used %, reset, pace and when a window runs
  out, stale values marked with their age, and a history of used % it
  records itself from live fetches) and statistics and graphs read from the
  agents' local logs (sessions, tokens, cost estimate, models, projects,
  tools, heatmap). It only reads the agents' logs
  and credentials; its own files (statistics index, limit history, view
  prefs) live under `<data dir>/noa/agent-usage/`, or at `--prefs=FILE`.
  `agent-usage --demo --snapshot=FILE.png` renders it headlessly and writes
  the PNG to that path. Limits from Codex start a `codex app-server`, which
  may create its own state under `~/.codex`. `scripts/bundle-macos.sh` ships
  it as `Noa Agent Usage`.
- Competition: the start view seats 1–3 judges (agent, model and effort
  per row; `judge` leads, `judge-2` and `judge-3` only score), and a
  rematch fills every judge row. With more than one judge the leaderboard,
  the judge board, the Markdown report and `compare.html` show each
  entry's mean, every judge's score and the spread between them; the
  progress strip has a chip per judge, counts the scorecards in
  (`採点 2/3`) and adds a `講評 (judge)` chip once the lead's verdict is
  asked for; the composer can address every judge or one;
  `competition --demo --judges` shows a canned three-judge competition.
  Single-judge competitions look and export exactly as before.

### Changed

- The review, discussion, competition and verify widgets open a board tab
  per session and run every agent as a float stowed on it, instead of
  splits in one tab. The board is recovered on resume and reopened when
  gone. Fix-request and adopt tabs still open as plain tabs.

### Notes

- The agent widgets need a Noa that advertises `boardTab` (0.9.16 or
  later); on an older Noa they start nothing and say why.
- A competition with more than one judge is not readable by an earlier
  version of the widget; downgrading is not supported.
- A competition trusts its agents: replies are attributed by file name
  only, so an agent able to write the round directory could write another
  judge's scorecard or the lead judge's verdict and it would be accepted.

## [0.9.15] - 2026-11-24

A multi-agent review widget, `+ctl retry`, and resumable, extendable
discussion and competition sessions.

### Added

- A review widget (`widgets/review`): blind independent reviews of a git
  diff, files or a document, cross-examination with stances, and a lead
  that consolidates each round into de-duplicated findings and a verdict,
  with a Markdown report and stored, resumable reviews. Noa opens it on the
  focused pane's directory (`--repo=DIR`). 修正を依頼 hands the must-fix,
  shown or selected findings to claude, codex or agy in a new tab without
  auto approval; 再レビュー starts again with the same setup; 検索 (⌘F)
  searches the findings and a file's coverage narrows them to that file;
  past reviews list beyond the newest twelve.
- `+ctl retry PANE` closes a failed worker and starts its journaled command
  again in the same directory, worktree and branch under its label, swapping
  the tier's flags for `--tier`'s, and types its last task again. The board's
  detail view shows each worker's task and its `$NOA_RESULT` file.
- The competition and discussion start views offer only the agents installed
  on the machine (checked through the login shell), and a discussion panel
  takes 1–6 rows where a kind may appear more than once.
- The discussion and competition start views list past sessions: a finished
  one opens read-only without starting agents, an interrupted one resumes
  (taking its labelled panes back), and a new session or a rematch with the
  same settings starts from the same window. `--session=DIR` renders a stored
  one. A session's log is locked while a runner holds it, so two windows never
  resume the same one.
- Discussions and competitions can hold after each round until 次のラウンドへ,
  and +1 / +3 adds rounds to a running session or continues one that ran out
  of rounds.
- A competition panel takes 2–6 entries, so one CLI can compete against itself
  on different models or efforts.
- The discussion, competition and repo browser jump to an agent's pane
  (`noa.focusPane`).
- The repo browser starts claude, codex or agy in a worktree, pane-less ones
  included, with the review prompt as its first prompt (passed through a
  private file, never on a listed command line); shows a predicted merge
  conflict's file with its markers and quotes it; names the file and line
  range in quotes from a commit; and opens on a worktree with
  `--worktree=PATH`.
- The agent dashboard closes every ended worker of the filter at once (⇧X,
  confirmed after Shift is let go), shows closed workers and their results
  from the ctl journals, keeps its view across runs, and opens a worker's
  worktree in the repo browser (D).
- docs/FEATURES.md describes the competition window.

### Fixed

- The agent dashboard never types a message into a pane whose agent went
  back to its shell (`refuseShell`, and nothing is sent to a Noa older than
  0.9.12).
- The discussion window draws the stored discussions listed at launch.
- The agent dashboard counts the workers of an open orchestrator whose
  workers all closed before it started.
- A read-only competition's viewer page links its artifacts when written
  elsewhere, and `--session` through a symlink or relative path resumes.
- The repo browser lists `--worktree` with no pane in its repository, and
  caps the agent argument to fit Linux's `MAX_ARG_STRLEN`.
- The review widget's Return reaches the screen's primary action, keyboard
  focus stays on what was pressed, and the progress strip wraps in a narrow
  window.

## [0.9.14] - 2026-11-23

An animated split zoom, fixes for the seven High findings from the
2026-11-23 scans, and a fifth whole-repo performance pass.

### Added

- Toggling split zoom animates: the zoomed pane grows from (or shrinks back
  to) its split rect with a clip reveal while its siblings fade, and Reduce
  Motion skips the tween. A zoomed tab shows a zoom mark in its title.

### Fixed

- `noa.getText` with `source=screen` reads the live screen rows even when the
  viewport is scrolled back.
- Agent-CLI auto approval rescans prompts already on screen when it is turned
  on or retargeted.
- The sidebar, session store, IPC and auto approval detect a pane's agent the
  same way.
- macOS modal overlays are exposed to VoiceOver, and accessibility focus moves
  into them.
- The settings panel reloads the saved config after a save, and Reset undoes
  only the directives it edited.
- Copying a large selection builds the text on a worker thread instead of
  blocking the UI.

### Performance

- `noa.listPanels` and push notifications are serialized without an
  intermediate JSON tree, and the published listing is shared across requests
  instead of copied.
- The repo browser runs fewer git processes per refresh (HEAD from the status
  it already reads, one diff for "vs main", each pane cwd inspected once).
- The competition preview caches inlined assets (about 11x faster on a
  realistic page) and the viewer caches closed rounds; the discussion and
  dashboard widgets cut clones and redundant rebuilds.

## [0.9.13] - 2026-11-23

Competitions judged from what the viewer shows, and a model and effort
choice for every discussion and competition agent.

### Added

- The discussion and competition start views give the moderator or judge and
  every panel agent a model box (suggestions per CLI, empty for the CLI
  default) and an effort menu. A resumed session starts its agents with the
  same choice, and one with a model or effort the CLI does not take is refused.
- Each competition snapshot gets a self-contained viewer copy of its root
  `index.html`, headless-Chrome screenshots at 1440x900, 768x1024 and
  320x568, and a manifest under `r<N>/checks/<part>/`; the judge and the
  viewer use them, so entries are no longer compared unstyled.
  `competition --check=DIR` runs the same check before submitting.
- The competition judge records per-claim evidence (measured, self-reported
  or unverified), a per-criterion score breakdown, a checklist published in
  round 1, and amendments that correct earlier rounds' scores. Contestants
  see their rank and gap, the checklist, their breakdown and corrections.
- The competition window shows a progress strip and a round map, and opens
  its tab with auto approval so contestants and the judge run unattended.
- `noa.newTab` takes `autoApprove` to turn the new tab's agent-CLI auto
  approval on or off (`true` needs the `input` scope); `noa.split` refuses it.

### Changed

- The landing page is rebuilt around output floods, agents and the Ghostty
  import step.
- The README is reordered (install, usage, configuration, orchestration,
  performance, compatibility) and keeps only figures a committed run supports.

## [0.9.12] - 2026-11-22

A blind multi-agent competition window, a fuller agent dashboard, a repo
browser that reviews every worktree, and discussions that reach a conclusion.

### Added

- View > Competition (and the command palette's Open Competition) opens the
  competition, a separate window where agents work on the same task blind to
  each other, with periodic peer reveals and a viewer that compares their
  artifacts side by side. `Noa.app` ships it, signed, as "Noa Competition".
- The agent dashboard acts on workers: its drawer sends a message to the
  selected worker (`S`, needs `input`) and closes its pane (`X`, pressed
  twice, needs `control`). Nothing is sent to a pane waiting for a
  permission, an undelivered message comes back as the worker's draft, and
  both actions are refused on another server instance than the one shown.
- The agent dashboard's filter takes `field:value` qualifiers (`state:`,
  `need:`, `agent:`, `model:`, `branch:`, `parent:`, `label:`, `task:`,
  `result:`) and `-` to negate a term, and new tabs show statistics (統計),
  a map of workers by orchestrator, branch or state (マップ) and a timeline
  (タイムライン). `--tab=` and `--filter=` set the initial tab and filter.
- The agent dashboard's needs-you queue is split into 判断待ち, 要確認 and a
  folded 参考情報; notices move to a line at the window's foot; the drawer
  shows the pane id and parent, up to 40 screen lines and, on request, the
  worker's `$NOA_RESULT` file.
- A discussion ends within its round limit: briefs count down the rounds
  left and the last round requires the moderator's conclusion, shown first in
  the exported result. The moderator may lower the limit or raise it up to
  twice what the user set when the panel cannot converge.
- The repo browser opens a new Noa tab in the selected worktree: "ここでシェルを開く"
  (⌘T) starts a shell in its root, and "エディタで開く" (⌘E) opens the
  selected file in `$VISUAL`/`$EDITOR` at the selected diff line. Both are in
  the toolbar's split button and the command palette, and work for a worktree
  without panes.
- The repo browser builds one review prompt from several places: quoting
  (⌘L) appends a block per selection instead of replacing the prompt, Clear
  empties it (and Restore brings it back), and the review tab picks which
  pane of the worktree receives it, with the live terminal following that pane.
- The repo browser lists every worktree of each repository a pane is in, not
  only the ones a pane is in: a worker's worktree stays, marked ペインなし,
  after its pane closes. It predicts which files would conflict when a
  branch is merged into the base (`git merge-tree`, git 2.38 or later) and
  marks them ⛔マージ衝突. The filter takes `no-pane` and `merge-conflict`.
- The repo browser lists each worktree's commits beyond `main`/`master` in a
  new "コミット" tab (also in the command palette as "コミット: <sha>
  <subject>"), so a finished agent's branch can be reviewed commit by commit:
  choosing one shows its full diff, and a quote from it is headed by the
  commit's short sha.
- `noa.sendText` takes `refuseShell`: the server checks the pane's
  foreground process at that moment and refuses (`-32010`, nothing written)
  when it is a plain shell, where text meant for an agent would run as
  commands. The repo browser submits review prompts with it.

### Changed

- The repo theater is now the repo browser: View > Repo Browser and the
  command palette's Open Repo Browser open it, and `Noa.app` ships it as
  "Noa Repo Browser". Its action is `repo-browser.open`; the old
  `repo-theater.open` still works.
- The repo browser shows old and new line numbers beside each diff line, and
  a quoted selection names its line range in the review prompt. Its column
  browser fills its pane and follows it when the pane is resized.

## [0.9.11] - 2026-11-22

A moderated discussion window where agent panelists debate a topic in panes.

### Added

- View > Discussion (and the command palette's Open Discussion) opens the
  discussion, a separate window where a moderator agent relays a topic to
  claude, codex and agy panelists, each running in a pane of a Noa tab of its
  own, and summarizes every round. `Noa.app` ships it as "Noa Discussion".

## [0.9.10] - 2026-11-22

A repo theater window that reviews every worktree's diffs beside its panes.

### Added

- View > Repo Theater (and the command palette's Open Repo Theater) opens the
  repo theater, a separate window that shows every worktree's changed files
  and diffs beside its panes. `Noa.app` ships it as "Noa Repo Theater".

### Changed

- The agent dashboard's window title follows the system locale's language,
  and its focus notice no longer carries a "mock" prefix.

## [0.9.9] - 2026-11-22

Pane subscriptions that report removals and filter by field, and an agent
dashboard driven from the keyboard.

### Added

- `noa.stateChanged` carries `removedPaneIds` when panes go away.
  `noa.subscribe` accepts a `fields` filter, and `noa.updateSubscription`
  changes an existing subscription's events, panes and fields in place.
- Agent Dashboard: keyboard selection (J / K, arrows, Enter opens the pane),
  a `/` filter over label, agent, model, branch and task, paging, link health
  and a details view.
- `+ctl result --path` prints the path of a worker's result file.

### Changed

- `+ctl spawn --cwd` normalizes the directory it resolves and prints it.
- The agent dashboard sources move to `widgets/agent-dashboard`.

### Fixed

- `+ctl spawn --task -- codex` types the task into Codex 0.171 instead of
  returning `"sent":false`, and `--ready` no longer takes Codex's start-up
  "running" report as ready.
- The bundled dashboard shows as "Noa Agent Dashboard" in the menu bar and
  Dock instead of `agent-dashboard-mock`.

## [0.9.8] - 2026-11-21

A keybind action that starts a program in the background, and an agent
dashboard that ships inside Noa.app.

### Added

- `spawn:<command line>` (Noa extension) runs a command in the background
  through `$SHELL -l -c`, in the focused pane's directory (else home), detached
  in its own process group. `keybind` and `command-palette-entry` accept it.
- View > Agent Dashboard opens a separate dashboard window that shows the
  running Noa's agent panes, read live from the control server. It ships in
  `Noa.app/Contents/Helpers`.

## [0.9.7] - 2026-11-21

The GPU layer moves to wgpu 30.

### Changed

- The renderer is built on wgpu 30 (was 27).
- Off macOS, the GPU instance is given the event loop's display handle, which
  the GLES backend uses to pick its EGL platform.

## [0.9.6] - 2026-11-21

Orchestration that hands a worker its task and reads back its result, with a
board that shows the orchestrator too and stays up while Noa is unreachable.

### Added

- `Noa +ctl spawn --ready` waits until the worker is ready, and `--task` gives
  it its task then.
- Each worker gets a result file (`NOA_RESULT`), and spawns, sends and outcomes
  are kept in a journal; `Noa +ctl status` and `Noa +ctl result` read them.
- `Noa +ctl wait --settle` holds a `finished` until the agent stays quiet.
- The board shows the orchestrator's own state, and puts it at the head of the
  queue while it needs someone.
- The board shows each worker's model, effort, start time and branch, and what
  a blocked worker is asking.
- The `noa-factory` skill runs a goal through design, implementation, review
  and verification on worker panes, merging only what passes.

### Changed

- `Noa +ctl send` checks everything before typing: it refuses a text over
  250 KiB, a pane whose agent is running (unless `--queue`) and a pane blocked
  on a question, and waits for an agent to enable bracketed paste.
- A request Noa did not answer in time is reported as outcome unknown
  (RPC `-32009`, exit 3) instead of a failure; `spawn` recovers the worker
  whose answer was lost.
- Noa enforces `--max-children` itself, and a full server or an oversized
  request is named as such; a refused or dropped connection is retried.
- A worker running a plain command shows as running on the board, not as
  "no report".
- The board draws each frame inside a synchronized update and skips unchanged
  frames.
- Closing a worker in a `spawn --worktree` worktree says that the worktree and
  branch stay; `close --prune` keeps the worker's result file.

### Fixed

- The board no longer ends after 30 seconds of failed listings or when another
  Noa answers a reconnect: it keeps retrying, and holds its actions until its
  own Noa answers.
- A second `^C` by reflex no longer ends the board and closes workers; ending a
  board that will close workers asks for `y`.
- Board keys stay on the worker they were meant for when that worker goes away,
  and a message that was not sent is kept as that worker's draft.
- The board restores the terminal on `SIGTERM`, `SIGHUP` and `SIGINT`, and does
  not show stale or not-yet-read state as current.
- `wait` keeps its outcome when a `--tail` read fails, prints its baselines
  when killed, says which worker each outcome is for, and reports an agent
  that quit back to its shell.
- `spawn --worktree` and `close --prune` find the worktree from any worktree or
  subdirectory.
- The sidebar re-reads the branch when a command or agent turn ends.
- Worker floats started over IPC are left out of the restored session.

## [0.9.5] - 2026-11-20

No more frozen windows: the main-thread hangs and multi-second stalls are gone,
and hover links, glyph rasterization and minimum-contrast got faster.

### Fixed

- A window that Core Animation stops compositing no longer hangs the main
  thread: the wait for a Metal drawable is bounded and the frame is dropped on
  timeout.
- A large `REP` (`CSI n b`) no longer freezes the app for seconds. It writes
  whole row segments instead of one character at a time (64 KiB chunk at 80x24,
  ASCII: 5.02 s -> 0.32 s on the primary screen, 4.76 s -> 31 ms on the
  alternate screen).

### Changed

- Curated CJK and cascade fallback faces are cached per process.
- Cmd+hover link detection does less work per pointer move.
- `minimum-contrast` above 1 rebuilds frames faster (`rebuild_contrast` -85%
  in `bench_frame`); the default of 1 is unchanged.
- `font-thicken` reuses its gamma table, and glyph rasterization reuses hinting
  state per face.
- Auto-approve prompt scans, session JSON parsing, startup config loading and
  `+ctl` replies and notifications do less work.

### Added

- A Noa landing page on GitHub Pages.
- The README covers agent orchestration, floating panes and the website.

## [0.9.4] - 2026-11-20

Orchestration that runs without the human, and a board that shows first what
needs a person.

### Added

- `Noa +ctl spawn --worktree` starts a worker in its own git worktree on branch
  `orch/<label>`; `close --prune` removes that worktree and branch afterwards
  (never forced).
- `Noa +ctl spawn --tier light|standard|deep` picks the model and effort of a
  `claude`, `codex` or `agy` worker.
- `Noa +ctl send --replace` clears the worker's input line before typing.
- `Noa +ctl wait --stall S` ends the wait with `stalled` for a pane whose screen
  has not changed for S seconds.
- Workers handed back when a board closes are stowed again when that board
  reopens.

### Changed

- The board lists every worker that needs a person in a queue at the top,
  above the tree of work under way; finished and exited workers fold into one
  line. The selected worker's screen is previewed beside or under the list, and
  each state has a mark that reads without colour.
- The board speaks English outside a Japanese locale.

## [0.9.3] - 2026-11-20

Orchestration that explains its failures and scales to 20 workers, with one
level of nested workers.

### Changed

- `Noa +ctl` explains failures: a sandbox that blocks loopback, a server that is
  not listening, a pane whose process exited, a `wait` on a pane id that is not
  listed, and a float that could not open (with the pty error).
- `Noa +ctl spawn` refuses a `--cwd` that is not a directory and a command not
  found on the worker's `PATH`, and `--max-children` above 20.
- A board holds up to 20 workers (was 8); its list scrolls, numbers take two
  digits, and two digits typed in a row pick worker 10–20. Other floats keep
  the limit of 8 per pane.
- `Noa +ctl board` survives a failed listing, keeps worker numbers stable, shows
  failed commands and long-waiting workers first, flags workers with no output
  for 2 minutes, and asks before `q` closes it with workers open.

### Added

- One level of nested orchestration: a worker's own workers are stowed on its
  orchestrator's board, drawn under it as a tree with a count on its row;
  `Space` folds a subtree. Closing a worker closes the workers it started, and
  a worker's worker cannot spawn.
- `Noa +ctl wait --tail N` (and `send --wait --tail N`) adds each pane's last
  output lines to its result; `board --open` reports an open board as
  `existing`; a worker's spawn directory appears as its `cwd`.

## [0.9.2] - 2026-11-18

Auto-approve and agent state reporting that match current Claude Code, Codex
and agy.

### Fixed

- Auto-approve recognizes Claude Code's real Edit, Write, Read and
  AskUserQuestion dialogs (checked against Claude Code 2.1.327); the earlier
  patterns never matched.
- Auto-approve answers agy dialogs drawn above a custom multi-row status line
  while agy reports that it waits on an answer.
- `scripts/noa-agent-hook.py` reports through Claude Code's `terminalSequence`
  hook output, because Claude Code runs hooks without a controlling terminal.

### Added

- Auto-approve answers Codex's patch approval ("Would you like to make the
  following edits?").

### Changed

- The agent docs say that Claude Code, Codex and agy report their state
  through OSC 7501, and drop the Codex and agy hook recipes (the Codex one
  could never reach the terminal; neither agent needs hooks for `+ctl wait`).

## [0.9.1] - 2026-11-18

A denser board that keeps worker floats out of the orchestrator's way.

### Changed

- The `+ctl` board shows one aligned row per worker with the end of its work
  below it; pane ids and report counts move to the detail view. Keys 1-9
  select a worker, `n` jumps to the next one that needs someone, `?` shows the
  key help. A scrolled list says how many workers it hides and how many need
  someone, closed workers stay in a "閉じた" section, and the pane title shows
  "ボード · 要対応 N".
- Worker floats are stowed on the board instead of floating over the
  orchestrator: collapsed, they draw no title strip and the board row stands
  in for them; opened, they span the board below its top 35%, one at a time.
  Closing the board hands them back to the orchestrator as collapsed floats;
  closing the orchestrator still ends them. `--no-board` keeps the old
  placement.
- `Noa +ctl close` treats a pane that is already gone as closed (`"gone":true`)
  and keeps closing the rest after a failure, so cleanup always finishes.
- `Noa +ctl send` refuses a pane whose agent waits for an approval, before
  typing and again before Enter; `--answer` sends anyway.
- `Noa +ctl wait` prints each pending pane's report count as `baseline` when it
  times out and takes `--after PANE=SEQ` for several panes, so a wait can be
  carried on without missing a report.

## [0.9.0] - 2026-11-17

Agents that run other agents: `Noa +ctl` and a live board of workers.

### Added

- `Noa +ctl` orchestrates worker panes from a script or an agent: `spawn`, `send`,
  `wait`, `read`, `close`, `ls`, `self`, and `report` (agent-orchestration).
- noa-server: `Panel` gains `surfaceId`, `agent` (kind, state, report count),
  `exit`, `parentPaneId`, and `label`; `noa.newTab`/`noa.split` accept a spawn
  config, label, parent, and `focus`, and `noa.split` accepts `direction: "auto"`.
  All additive; the protocol stays at version 3.
- Every pane's environment carries `NOA_BIN`, the running Noa's path.
- `Noa +ctl board` shows an orchestrator's workers in a pane: who needs you
  first, then who is working, done or exited, each with its last report, the
  last lines of its work above the agent's input box, and how long it has been
  in its state. Open a worker for its live screen and the reports seen
  since the board opened; send it a message, move to it, or close it.
  `+ctl board --open` starts one next to the orchestrator.
- `Noa +ctl spawn` puts every worker in a floating pane over the
  orchestrator, collapsed to its title strip, so workers stay out of the way
  while the board shows them; the first spawn opens the board (`--no-board`
  to skip). noa-server lists such worker floats (`noa.split` with
  `direction: "float"`); other floats stay hidden from it.

### Fixed

- A worker spawned with `+ctl spawn` got no locale when Noa was started from
  the Dock, so scripts in it (a Claude Code status line drawing a bar with
  `tr`) cut multibyte characters into bytes and the pane showed replacement
  characters. Workers now get the orchestrator's `LANG` and `LC_*`.
- A Claude Code turn that ended (OSC 7501 `state=done`, or `state=error` for a
  failed one) left the session card at "running"; it now shows finished or
  error.

## [0.8.1] - 2026-11-11

Links that follow soft wraps, and a UI accent that comes from the theme.

### Added

- Cmd+hover URL and path detection follows soft-wrapped lines: a link that
  wraps at the right margin is underlined, selected and opened as a whole
  instead of being cut at the wrap. Rows wrapped at DECLRMM left/right margins
  contribute only the cells inside the margins. Wraps an application draws
  itself with hard newlines are not joined.

### Changed

- The UI accent of the sidebar, Session Overview, the overlays and the
  split-pane focus ring is derived from the active theme instead of the fixed
  blue `#14A2FF`. A theme whose cursor has a usable hue supplies the accent; a
  hueless or red cursor falls back to the brand orange `#E8A33D`, which is also
  what `theme = Noa` and the unset default resolve to. Every accent is kept at
  3.0:1 contrast or better against the surfaces it is drawn on.

## [0.8.0] - 2026-11-10

Floating panes, and a working scratch and quick terminal on Wayland.

### Added

- Floating panes: terminals that float above the split layout and stay until
  closed (`float.new`, `cmd+shift+y` on macOS, `ctrl+shift+y` elsewhere). Drag
  the title strip to move one and an edge or corner to resize it; the strip
  collapses it, maximizes it over its anchor, and switches the anchor between
  the pane, the tab and the window. The strip shows the agent's state and takes
  the attention color. `float.toggle-focus` (`cmd+shift+i` / `ctrl+shift+i`)
  moves focus between the last float and the split pane.
- Floating panes are saved with the session when `window-save-state` is on. The
  session file moves to version 4.
- A quick terminal key on Linux: `ctrl+shift+b`, as an in-app keybind.
- A Linux shortcut cheat sheet (`docs/LINUX-CHEATSHEET.md`).

### Changed

- On Linux the scratch terminal moves from `ctrl+shift+x` to `ctrl+shift+d`.

### Fixed

- The scratch terminal opens on Wayland; it used to fail silently because the
  compositor never reports window positions.
- The quick terminal on Wayland opens at the `quick-terminal-position` edge and
  can be hidden again.
- The background image is placed within the quick terminal's panel rather than
  the whole surface.
- The IME cursor area no longer drives a redraw loop on Wayland.

## [0.7.2] - 2026-11-07

A performance release for TUI output and raw attach connections.

### Changed

- Faster TUI-shaped output: erases stop at each row's occupied cells, and wide
  characters are repaired only at the erased range's edges. CJK TUI output takes
  26% less time, and combining marks, erase-heavy edits and full repaints 17-19%
  less. Bulk throughput is unchanged.
- Raw attach connections wait on `poll(2)` instead of a 1 ms read loop. Output
  latency (p50) drops from 761 µs to 52 µs, flood throughput rises from 51 MiB/s
  to 1930 MiB/s, and idle context switches fall from 900/s to 40/s.
- An attach connection can now take up to 50 ms, rather than 1 ms, to notice
  shutdown or a revoked lease.
- JSON-RPC success responses and `noa.getText` drop redundant copies, and
  auto-approve reads live rows without copying them.

## [0.7.1] - 2026-11-07

A performance release with no behavior changes.

### Changed

- Faster non-ASCII output: mixed-script text prints in one bulk loop and
  scrollback packs on a single worker, so concurrent threads no longer slow the
  pty transport. A windowed 199x60 unicode flood drops from 475 ms to about
  410 ms, on par with Ghostty 1.4.0 in the fullscreen harness.
- Faster work over long history: reflow, scrolled-back frames, select-all copy
  and search take roughly half to a third of the time at 138k retained rows.
- Faster frame rebuilds, most of all on sparse screens (1180 µs → 255 µs), and
  unchanged redraws, which no longer upload pane uniforms (138 µs → 75 µs).
- Faster Kitty images: 6 MiB chunked transmission 69.7 ms → 6.0 ms, insert with
  4096 images stored 134 ms → 1.7 ms, and lower peak memory.
- Faster shaping and glyph lookup: shape plans are reused, and shape cache hits
  take half the time.

## [0.7.0] - 2026-11-06

Brings Noa in line with Ghostty 1.4.0.

### Added

- Kitty clipboard protocol (OSC 5522 and paste events, mode 5522), with
  `clipboard-write` and `clipboard-write-limit-bytes`. OSC 52 writes now honor
  `clipboard-write` too.
- Idle scrollback compression (`scrollback-compression`, default on) and a line
  cap, `scrollback-limit-lines`.
- Kitty graphics relative placements (`P=`/`Q=`/`H=`/`V=`) and the transient
  usage hint (`N=1`).
- Terminal reports and modes: window visibility (mode 2033, `CSI ? 998 n`),
  DECXCPR, `CSI 19 t`, ANSI modes in DECRQM, DECBKM, keypad mode 1035, the Glyph
  Protocol, and XTGETTCAP answers from Ghostty's full terminfo entry.
- DECRQCRA and XTCHECKSUM (`vt-xt-checksum-report`, `vt-xt-checksum-extension`,
  default off) and program window resizing with `CSI 8 t`
  (`vt-window-resize-allowed`, default off).
- OSC 133 `click_events`: a click at the prompt moves the shell's cursor
  (`cursor-click-to-move`, default on).
- New config keys: `right-click-action`, `middle-click-action`, `link-osc8`,
  `window-padding-balance`, `command-palette-entry` and
  `abnormal-command-exit-runtime`.
- New actions: `move_tab`, `move_tab_to_new_window`,
  `toggle_background_opacity` (macOS) and `open_config:new_window`. Ghostty's
  `open_config`, `jump_to_prompt:-1/1`, `scroll_to_top`, `scroll_to_bottom`,
  `scroll_page_up` and `scroll_page_down` names and its key names such as
  `arrow_up` are accepted.
- Review Windows: when quitting or closing a window leaves two or more tabs
  running programs, step through them or end them all.
- A notice for a child that fails to launch: its pane stays open with an error
  instead of closing. On macOS it is a bar along the pane's bottom edge.
- `+explain-config`, paged output for it and `+show-config` (`$NOA_PAGER`,
  `$PAGER`, `less`, or `--no-pager`), and an interactive theme preview in
  `+list-themes` (`--plain` keeps the list).
- `NOA_SURFACE_ID` in every pane and `NOA_QUICK_TERMINAL=1` in quick terminal
  panes.
- AppleScript: a writable `name override` on tabs and terminals.
- The search query is shared through the macOS find pasteboard.
- The Tab Overview moves panes across window groups and detaches them into a
  new tab, or with Option into a new window.
- `cmd+shift+arrowup/down` jump between prompts on macOS.
- The command palette also matches title initials and command descriptions.

### Changed

- `scrollback-limit` is now `scrollback-limit-bytes` and its default rises from
  10 MB to 50 MB. The old name is still accepted.
- `copy-on-select` takes `none`, `primary`, `clipboard` and `both`, defaulting
  to `primary` on Linux and `none` elsewhere. The old `true` still works.
- On Linux `jump_to_prompt` moves from `ctrl+shift+pageup/pagedown` to
  `ctrl+shift+arrowup/arrowdown`.
- Kitty images are sized like Ghostty's: without `c=`/`r=` they keep their own
  pixel size, with one the other follows the aspect ratio. SIXEL images also
  draw at their own pixel size.
- Kitty APC payloads are capped at 65 MiB and an APC over the cap is dropped
  silently; it used to be cut at 1 MiB and answered with EFBIG.
- Kitty graphics commands, transmit, delete, region scroll and `a=c` compose
  handling follow Ghostty 1.4.0, as do OSC and combining-mark limits.
- Backspace, Tab, Enter, Escape and keypad keys encode like Ghostty 1.4.0.

### Fixed

- The search prompt is a working text field: copy and paste, a movable caret
  and the usual editing keys.
- Unicode Hex Input surrogate pairs commit as one character instead of crashing
  or misbehaving, through a patched winit in `vendor/winit`.

## [0.6.1] - 2026-10-29

### Changed

- Faster ingest of non-ASCII output: grapheme cluster checks skip full
  segmentation on the common path (headless 150 MB unicode feed
  920 ms → 591 ms).

### Fixed

- A resize that changes the column count (e.g. entering fullscreen) no longer
  pulls scrollback back above the screen when the cursor is above the last
  row, so after Ctrl+L the prompt stays at the top, matching Ghostty.

## [0.6.0] - 2026-10-29

### Added

- Linux support (X11 and Wayland) with native desktop integration:
  fontconfig font fallback, clipboard with the PRIMARY selection and
  middle-click paste, `xdg-open` links, `notify-send` notifications, and
  Ghostty's GTK default keybindings. New tabs open inside the same window
  with an in-window tab bar, and right-click opens a context menu. See
  [docs/LINUX.md](docs/LINUX.md).
- Linux release tarball `Noa-<version>-linux-x86_64.tar.gz` with a desktop
  entry, AppStream metainfo, icons and an `install.sh` (`--uninstall`).
- On Linux the context menu names Close Pane when the tab is split and shows
  each command's chord; `ctrl+shift+l` opens the session overview.
- `Noa`, Noa's own theme built from the brand palette (`theme = Noa`). The
  default theme is unchanged.
- Opt-in idle Ember companion (`ember-idle-after`, default `0`, also editable as Idle Ember in Settings): fade-in/out, a silent play and question emote in the focused main pane, with gentle gestures every 20 seconds that stop after 10 minutes of resting. Respects macOS Reduce Motion.

## [0.5.0] - 2026-10-21

### Changed

- Ember is now part of Noa instead of a separate app: View → Ember in Menu
  Bar (or `ember = true` at launch, `ember.toggle` as an action) shows the
  ghost and its pane list. It reads panes in-process, so it no longer needs
  `server-enable`, a token or the `control` scope, and an agent's own
  approval-pending report (`OSC 777;noa-agent`) now counts as `waiting.`.
  The menu ends with `Hide Ember`.

### Removed

- The standalone `ember` binary (`bin/ember`, `cargo run -p ember`).

## [0.4.0] - 2026-10-21

### Added

- Ember, a menu bar companion (`cargo run -p ember`): click the ghost to see
  every pane ordered by what needs you first — `waiting.` (attention), then
  `running…`, `idle`, `done.` — with name · process over branch · cwd; pick a
  row to jump there via `noa.focusPane`. The order is frozen while the menu is
  open. Needs `server-enable = true`; jumping needs `control` in
  `server-scopes` (the list still works with `read` alone).
- AppleScript now covers Ghostty 1.3's dictionary: `front window`,
  `selected tab`, `focused terminal`, `pid`, `tty`, `terminals` elements,
  `count`/`exists`, `close tab`/`close window`, `new surface configuration`
  and `with configuration` (font size, working directory, command, initial
  input, wait after command, environment variables), `new tab in <window>`,
  `split <terminal> direction <dir>`, `perform action … on <terminal>`, and
  `send key` / `send mouse button|position|scroll`. `new window`, `new tab` and
  `split` return the object they create, usable in the very next statement.
- Noa Extensions: a terminal's `contents`, `selection` and `scrollback` can be
  read from AppleScript.
- Terminal panes appear in the accessibility tree as text areas (value,
  selected text, insertion line, frame, focus), so assistants that read the
  AX tree can find and read every pane.

### Changed

- **Breaking (AppleScript):** `command` on `new window`/`new tab` now runs
  instead of the shell, as in Ghostty; the terminal closes when it exits
  unless `wait after command` is set. Previously it was typed into a shell.
- **Breaking (AppleScript):** `count windows` counts logical windows (tab
  groups) rather than native tabs, and tab ids are small per-process integers
  instead of window-handle values.
- **Breaking (AppleScript):** with Ghostty's `close tab` command in the
  dictionary, `close tab 2 of window 1` no longer compiles; write
  `close (tab 2 of window 1)` or `close tab (tab 2 of window 1)`.
- Reading a terminal's scrollback tail (AppleScript `scrollback`,
  `noa.getText` scrollback) renders each row once instead of twice.

## [0.3.0] - 2026-10-16

### Changed

- **Breaking:** raw attach seeds require protocol version 3, which carries
  stored cell boundaries and widths. Update Noa clients and servers together;
  older peers are rejected during hello (#101).
- Grapheme clustering (mode 2027) is enabled by default; applications can
  still query and reset it for scalar-width behavior (#101).

### Fixed

- Emoji sequences split across output chunks stay composed, colour emoji no
  longer fall back to monochrome glyphs, and wide glyphs no longer overlap the
  characters that follow them (#101).
- Auto-approve leaves Codex and agy dialogs that would run a destructive
  command for the user, and resumes when re-enabled right after the runaway
  breaker trips (#94).
- Agents that exit without an end-of-session report no longer stay shown as
  running or waiting in the sidebar and Overview (#94).
- Invalid DECRQSS and XTGETTCAP requests are no longer echoed back into the
  pty input, and window titles and OSC 8 URIs are size-capped (#100).
- The server refuses non-loopback browser origins, closes the connection after
  a wrong token, and releases attach leases when their control session ends
  (#100).
- OSC 52 clipboard-read confirmation ignores keys for 600 ms; Cmd+click refuses
  executable targets; unbracketed pastes with control characters ask first;
  remote panes no longer lend their cwd or accept kitty file/shared-memory
  media (#100).
- Config writes reject control characters, imported and seeded configs are
  created 0600, an unreadable keychain no longer overwrites the scrollback
  key, and shell integration strips control characters from the OSC 7 path
  (#100).

## [0.2.22] - 2026-10-14

### Fixed

- Support application requests for Shift-modified mouse input (XTSHIFTESCAPE)
  and the `mouse-shift-capture` setting, including remote client replay.
- Forward Cmd+C to fullscreen applications using the Kitty keyboard protocol
  when Noa has no selection to copy.
- Identify fullscreen Output Snapshots as current-screen captures and document
  agent history, selection, and Antigravity SSH image workarounds.
- Include macOS microphone usage metadata and the audio-input entitlement in
  signed app bundles for terminal applications with voice input.
- Blank lines now count against `scrollback-limit`, so a flood of empty output
  can no longer grow history without bound (#98).
- Busy background tabs no longer re-title every hidden window on each redraw,
  which made the main thread slow down with many busy tabs (#98).
- Remote panes coalesce redraws like local panes, keep the final synchronized
  output batch painted, and retry missing scrollback with backoff instead of
  reconnecting in a tight loop (#98).

## [0.2.21] - 2026-10-10

### Added

- Program status from agent CLIs (OSC 7501). Claude Code 2.1.295 and later
  report whether they are working, waiting for you, or done. Codex will report
  this too from its next release. The state appears on the session card,
  alongside Noa's own agent status.
- Auto-approve: Codex's stdin approval prompt ("Would you like to send input
  to terminal N?") is recognized and answered like its command prompt.
- Pixel-precise mouse reporting (DEC 1016). Programs that ask for it receive
  every pixel move, and drags beyond the pane are reported as they are.
- Pointer shapes requested by programs (OSC 22), such as a hand over links,
  including in client-mode and remote panes.
- OSC 8 `file://` links open on Cmd+click when they point at this machine.
  Links to executables, apps, scripts and Finder aliases are refused, because
  the target is hidden behind the link text (#95).

### Changed

- OSC 7 working-directory reports ignore a `?query` or `#fragment` after the
  path (#95).

## [0.2.20] - 2026-09-30

### Fixed

- Resizing no longer leaves stray blanks inside CJK text. When a wide glyph
  did not fit in the last column, the blank cell it left behind was treated as
  a real space, so reflowing to a new width inserted blanks mid-word at the old
  wrap points. That cell is now recognized as filler: reflow, copy, search,
  restored scrollback, and client-mode replicas all leave it out (#92).

## [0.2.19] - 2026-09-25

### Fixed

- Auto-approve no longer leaves Codex command-approval prompts unanswered.
  Codex ignores an Enter that arrives immediately after its approval modal
  first appears, and Noa could fire milliseconds after the first paint, then
  treat the ignored prompt as consumed. Codex prompts now wait until they have
  been on screen for 300ms before Enter is sent (#90).

## [0.2.18] - 2026-09-15

### Fixed

- Auto-approve resumes after IME composition ends. A recognized approval
  dialog that arrived during composition could lose its rescan deadline and
  stay pending once composition finished. The dialog now stays tracked while
  approval is suppressed, two unsuppressed stable scans are still required
  before Enter is sent, and detection resumes even when ending composition
  produces no PTY output. The agy log-search dialog is recognized through
  both text and VT/grid detection (#88).

## [0.2.17] - 2026-09-11

### Fixed

- Auto-approve now handles agent prompts that appear while the viewport is
  scrolled back. The prompt was dropped by the not-live suppression, and
  scrolling back to the live rows produced no output to rescan on, so Codex
  prompts stayed unapproved until the agent redrew. Detection scans the live
  tail and keeps the prompt tracked until the viewport is live again; two
  unsuppressed matches at the live bottom are still required before the
  approval is sent. The Codex `Environment:` row is optional and the
  cross-thread footer is recognized. `NOA_AUTO_APPROVE_TRACE=1` logs every
  decision and reject reason for diagnosis (#86).

## [0.2.16] - 2026-09-10

### Fixed

- New tabs, splits, and the scratch terminal inherit the focused shell's
  working directory again. The OSC 7 host check cached the hostname once per
  process, so after macOS renamed the host on a network change every cwd
  report was rejected as non-local; the check now matches every hostname the
  machine has gone by during the session (#84).
- Secure Keyboard Entry survives reordered focus events, mouse gestures stay
  routed to the pane that received the press, Option composition is preserved
  across key events, and IPC reports input-queue rejection and disconnected
  panes instead of success. Cursor motion, printing, and scrolling are
  correct around horizontal margins, and live Kitty image positions are kept
  when clearing history (#83).
- Panes no longer auto-attach to reused pane IDs after a server restart,
  SIXEL overdraw is bounded, configuration resets and concurrent persistence
  are reliable, font fallbacks and dangling symlinks are preserved, theme
  overrides are exclusive, and token recovery is serialized (#82).

## [0.2.15] - 2026-09-09

### Fixed

- Auto-approve recognizes agy's command approval footer with the
  `ctrl+r Review` shortcut, including when the footer wraps across rows in
  narrow panes. Approvals still apply to the current execution only and
  require a complete dialog with duplicate-suppression guards (#80).

## [0.2.14] - 2026-09-09

### Fixed

- Auto-approve recognizes agy's `Run this command?` dialog with the selected
  `1. Yes, run command` choice and final `No, cancel`, including multiline
  commands and wrapped choices. The older permission wording remains
  supported, and approvals still apply to the current execution only (#78).
- Auto-approve no longer stalls when displayed commands contain shell
  redirections such as `> output.log`, `>> output.log`, or `>| output.log`
  (#78).

## [0.2.13] - 2026-09-08

### Added

- Auto-approve: agy's `Command` permission dialog (`Requesting permission
  for:` … `Do you want to proceed?`) is recognized and answered with Enter on
  the plain `1. Yes` choice only; the conversation-wide and persisted "always
  allow" choices are never selected. agy's `TOOL USE | … | Context: n%` status
  row is accepted below the dialog alongside the existing cost row.

## [0.2.12] - 2026-09-06

### Fixed

- Config: an atomic save creates its temp file 0600 with a unique name and
  carries the existing mode over the rename, so a config holding
  `server-token` no longer widens to the umask default. A key shadowed by a
  trailing `config-file` include is appended after the include (scalar keys
  only, so repeatable keys such as `font-family` and `keybind` do not
  accumulate stale entries), and the watcher tracks transitive includes,
  re-deriving the list even when a reload fails (#73, #74).
- Sixel: geometric canvas growth for column-at-a-time streams; DEC HLS hue 0
  is blue; P2 0/2 fills with the terminal background, 1 is transparent.
  Kitty: `d=n/N` honors `p=`, and uppercase delete frees images that were
  transmitted but never placed (#73).
- IPC: the absolute hello deadline stays enforced at the stream level after
  the WebSocket handshake. Token provisioning publishes via temp file +
  `hard_link` so concurrent first-run servers converge on one token, and a
  stale staging file from a reused PID no longer blocks it (#73, #74).
- Paste: bracketed-frame bytes are excluded from the 8 MiB cap so a capped
  AppleScript/`sendText` payload is not rejected by the pty budget (#73).
- Grid keeps only tracked DEC modes in the mode set; session restore caps
  the file at 16 MiB / 128 JSON levels so a corrupt file fails as "no
  session" instead of overflowing the stack; `open` children for URIs are
  reaped on a detached thread (#74).

## [0.2.11] - 2026-09-06

### Changed

- Rendering reuses per-row build buffers: a full pane rebuild keeps each
  row's instance capacity, and segmentation, shape runs, and highlight
  buffers live on the renderer instead of being allocated for every dirty
  row. Auto-approve scans the viewport once per feed instead of twice (#71).

### Fixed

- IPC accepts a default-sized `getText` response and validates `#rrggbb`
  colors as ASCII hex before slicing. The legacy key encoder honors
  modifyOtherKeys=2 (`CSI 27;mods;cp~`) and keeps the Alt ESC prefix on
  Ctrl+Alt C0 bytes. DECSTR clears IRM; RIS keeps the configured default
  cursor style and resets modifyOtherKeys=2. Session restore saves each tab
  group's selected tab, not only the focused one (#70).

## [0.2.10] - 2026-09-06

### Added

- Native prompt composer with per-pane drafts, a read-only output reader with
  Find and fenced-code copying, and a bundled Agent Workflows guide (#66).
- Optional lifecycle hooks display running, approval-needed, reply-needed,
  response-ended, and error states. Source links retain line/column information
  and can open a configured editor or a local UTF-8 preview (#66).
- Opt-in auto-approve recognizes Codex command dialogs and agy's first
  recommended answer. It handles hidden cursors, static prompts after input
  cooldowns, and wrapped rejection labels in 48-column panes. Partial cost-line
  redraws preserve accepted questions without sending duplicate Enter keys (#68).

### Fixed

- Nested bracketed-paste markers cannot reconstruct a paste terminator and
  expose the remaining pasted text as normal input. Resizing columns and rows
  together preserves populated rows below the cursor, including soft wraps (#64).
- Unread notifications remain visible until their own pane is selected.
  Cmd+Shift+J can navigate to unread panes hidden behind a zoomed pane (#66).
- Kitty temporary-file transfers require both an approved temporary directory
  and the protocol filename marker. Shared-memory transfers validate the whole
  requested range and copy through the kernel; `S` is a byte count independent
  of `O`. Failed placements still enforce the image storage quota.
- PNG decoding expands packed grayscale, palette colors and transparency, and
  checks decoded size before allocating pixel buffers. GPU uploads respect the
  device dimension limit; deleting and recreating an image cannot reuse stale
  texture contents.
- PTY exit waits for the reader's final output, with a two-second drain deadline
  for descendants retaining the slave. User input and terminal replies share a
  nonblocking byte budget; shutdown cancels writes waiting for PTY capacity.
- Search finds text across soft wraps and highlights every matching row. CSI
  requests exceeding the parameter limit are ignored without changing accepted
  parameter values. Panes sharing a redraw deadline emit one redraw notification.

### Changed

- Scrollback search reuses query scratch space, partial redraws retain unchanged
  pane instances, and synchronized output shares snapshot rows to reduce
  repeated allocation and copying (#65).
- Search runs on immutable snapshots in a worker with 35 ms debounce and
  cancellation of superseded queries, moving history scans outside the UI
  thread and terminal lock.
- Image storage uses ID/number/age indexes and caps image/frame metadata counts.
  Static image placements reuse GPU uniform buffers and bind groups.

## [0.2.9] - 2026-09-05

### Fixed

- Claude Code installed through npm is recognized as an agent. The tty's
  foreground process for an npm install is the `node` wrapper, and the
  wrapper's argv was only inspected for Codex, so Claude Code panes showed
  "node", BEL never promoted to attention, and the auto-approve fire gate
  rejected every candidate. Wrapper canonicalization now covers Claude Code as
  well, including the common `bin/claude` symlink launch whose argv carries no
  package name, and an explicit npm package reference takes precedence over
  the executable-basename heuristic so a Claude Code launch mentioning a
  `codex` path is not branded Codex (#62)
- Raw C1 bytes in ground state decode as invalid UTF-8 instead of opening a
  control string, so one stray byte from damaged multi-byte text can no longer
  swallow the visible output that follows (#61)
- Colon-form SGR subparameter groups stop at the first semicolon and no longer
  borrow the following attribute (#61)
- DECOM origin-relative cursor addressing is applied to CUP/CHA/VPA, margin
  homing, CPR, and saved-cursor replay; IRM insert mode shifts existing cells;
  ICH/DCH/IL/DL/SU/SD and TAB/CBT are confined to DECSLRM margins; images
  outside the margins survive rectangle scrolls (#61)
- Shrinking the row count keeps populated rows below the cursor and counts
  erased rows as disposable (#61)
- `noa.getText` IPC responses are capped to the WebSocket write buffer so a
  large read cannot disconnect the control client (#61)

## [0.2.8] - 2026-08-24

### Fixed

- Modifier keys remain synchronized with the native window that originated
  each input event. Queued events, native-tab switches, occlusion changes, and
  focus transitions could previously make the shared modifier cache diverge
  from winit's per-view state, intermittently turning Shift+Arrow into a plain
  Arrow or a normal key into a Cmd shortcut. Modifier snapshots are now kept
  per window and loaded before keyboard, pointer, and Overview dispatch, while
  unrelated windows can no longer clear or overwrite the active input state
  (#59)

## [0.2.7] - 2026-08-24

### Fixed

- Shell integration survives the OS temp reaper. The integration scripts were
  materialized once into `$TMPDIR/noa-shell-integration-<pid>` and the path
  then cached in a `OnceLock` and handed out unchecked forever, so once that
  tree was removed under a running noa every later pane still got the stale
  path — and because `ZDOTDIR` (zsh) and `--rcfile` (bash) suppress the
  shell's normal startup lookup, the shell came up with no configuration at
  all, not even the user's own. The scripts are re-verified on every handout
  and rewritten when any went missing, so an unusable directory degrades to
  "no integration" rather than to a dangling path, and materialization failure
  is no longer cached. Per-launch directories left behind by earlier runs are
  swept as well (#57)

## [0.2.6] - 2026-07-31

### Added

- Scrollback persistence: with `scrollback-persist = tail` each pane's
  scrollback tail is captured on clean quit and on idle checkpoints, then
  restored above the live shell on the next launch — separated by a labeled
  boundary row and marked with a gutter, so recovered history can never be
  read as this session's output. Restored rows are ordinary scrollback, so
  selection, copy and search work on them unchanged. Off by default
  (`never`, matching Ghostty, which restores window topology but never
  terminal contents); `scrollback-persist-limit`,
  `scrollback-persist-total-limit` and `scrollback-persist-max-age-days`
  bound per-pane bytes, total store size and record age. The on-disk NOASB
  format works at the materialized row level rather than serializing the
  paged scrollback, because grapheme and hyperlink ids are process-scoped
  and would decode to different text in the next process; restore rewraps
  to the current grid width, so a snapshot taken in a narrow window does not
  come back with its soft-wraps frozen (#52)
- bench: latency-under-load axis (`latload`) measuring DSR round-trip while
  the terminal is under a heavy write flood, with a `bulk_produce` helper,
  a wrapper mode, `run_all.sh` integration, and its methodology written down
  in `bench/METHODOLOGY.md` (#53)
- bench: the repository's first font benchmarks — `bench_size_change`
  (font-stack discovery, `FontGrid` construction and prewarm, split by
  stage) and `bench_atlas_sync` (the GPU half: atlas texture recreation,
  full re-upload and bind-group rebuild). Together they quantify what a font
  size or DPI change actually costs, which nothing in the repo had measured
  before (#55)

### Changed

- A font size or DPI change costs ~58% less main-thread time (63 → 27 ms per
  step on an M-series Mac, 3.8 → 1.6 frames of stall at 60 Hz). Nerd Font
  family-name resolution walked every installed family through CoreText on
  every rebuild — ~16 ms, 78% of a whole font-stack load — despite depending
  on neither the config nor the pixel size; it is resolved once per process
  now. Declared trade-off: a Nerd Font installed while noa is running is not
  picked up until restart, bounded by Symbols Nerd Font Mono shipping inside
  the binary (#55)
- Each window now uses the font grid for its own scale factor instead of one
  app-wide grid rebuilt at whichever window last reported a change, so on a
  mixed-DPI setup windows no longer rasterize at a size that is not theirs.
  Grids are kept in a live map keyed by pixel size (bounded at 6 per role,
  LRU-evicted, never the primary), so a size already visited comes back
  instead of being rebuilt — 14 → 15 → 14, or dragging a window between a 1x
  and a 2x display, re-rasterizes nothing. Glyph atlases are keyed by
  `(format, ppem)` to match (#55)
- Frame snapshots reuse clean rows across pure vertical scroll instead of
  rebuilding from scratch: the recycle key included the row base, so a
  scrolling viewport (a `cat` flood, build logs) invalidated it every frame
  even though nearly every visible row was unchanged content that had merely
  moved. When the key mismatches only by row base and the viewport was
  auto-following in both frames, the recycled row buffer is rotated by the
  delta before the ordinary clean/dirty pass. Per-call
  `FrameSnapshot::from_terminal_recycle` on a pure-scroll flood drops from a
  ~3.3–5.3 µs median to ~0.5–0.9 µs (roughly 6–8x); pinned or
  history-scrolled viewports, and partial (DECSTBM) scroll regions, still
  fall back to a full rebuild (#54)
- Glassmorphism: the `glassmorphism` key now takes a 5-step level (`off` and
  `1`–`5`, higher = more transparent) instead of a plain on/off flag. `1` is
  byte-identical to what `true` has always resolved to (0.50 window opacity /
  64 blur radius); `2`–`5` push further (0.35 / 0.20 / 0.12 / 0.06) for more
  of the desktop to show through, with the chrome alphas (sidebar/overview
  backdrop, surface, pill, and the shared overlay cards) stepping down to
  match and the rim brightening to carry the edge a thinner face no longer
  draws — at `5` it reaches the foreground color, which is where the ladder
  stops. Existing `glassmorphism = true`/`false` configs keep working and
  resolve to `1`/`off` respectively; reading a config written for the old key
  is unaffected. Note that the *written* spelling changes: the Settings panel
  and `noa --config` now emit `off`/`1`…`5`, so saving or reverting from the
  panel rewrites a hand-written `glassmorphism = true` as `glassmorphism = 1`.
  The panel's Glassmorphism row cycles through all six steps instead of
  flipping a toggle

### Fixed

- A pane restored with no scrollback record now says so, in a row naming the
  key that would change it, instead of coming back silently empty. Restoring
  the tabs and splits is itself a promise an empty pane breaks, and the
  previous behavior left it ambiguous whether the output had been lost or
  merely never kept. Ships regardless of whether persistence is enabled (#52)

## [0.2.5] - 2026-07-27

### Added

- Glassmorphism: the `glassmorphism` key renders noa's own chrome — the session
  sidebar, the tab overview, the modal cards — as frosted glass over a
  see-through window. Off by default. When on it takes `background-opacity` and
  `background-blur-radius` over outright rather than composing with them (a
  frosted panel over an opaque window is a no-op), and hands the configured pair
  back when turned off again. Exposed in the Settings panel and applied live,
  both on a config reload and on a toggle committed from the panel (#49)

### Changed

- Sidebar session cards render their relative timestamps and the attention label
  in English; they were the last Japanese strings left in the UI (#49)

### Fixed

- Oversized fallback glyphs are fit to their cell span instead of overlapping
  the neighboring cell. Circled digits (U+2460+, East-Asian-Ambiguous, width 1)
  resolve to macOS fallback faces whose glyphs advance ~2 cells; the
  fit-to-cell shrink existed but was gated to Nerd Font icon faces for Ghostty
  parity. A deliberate deviation from Ghostty in favor of readability (#48)

## [0.2.4] - 2026-07-24

### Added

- Scratch terminal: a disposable centered popup shell (cmd+shift+t) that spawns
  in the focused pane's OSC 7 cwd and is destroyed on toggle, focus loss, shell
  exit, cmd+w, config reload, or quit. Discoverable via the View menu and
  Settings; marked ephemeral with an accent ring and a persistent
  "Scratch Terminal — <cwd>" badge. Config: `scratch-terminal-key`,
  `scratch-terminal-size` (#45)

### Changed

- Legacy Japanese documentation (KEYBINDINGS, parity plan/README, feature
  specs) translated to English (#45)

### Fixed

- Native tab reordering no longer breaks the window↔tab-item association:
  AppKit auto-appends new native tabs before Noa repositions them, so an
  existing member is now detached before reinsertion, keeping window order and
  tab labels in sync (#46)

## [0.2.3] - 2026-07-23

### Added

- Sidebar session cards report categorical shell activity (via OSC 133) through
  status rails and surface task progress (determinate, indeterminate, paused,
  and error states) on cards and in the Tab Overview, with repeated attention
  blinking replaced by a bounded one-shot emphasis (#42)

### Changed

- Full pane rebuilds (e.g. tab-switch reveals that miss the warm-cache fast
  path) memoize per-(char, style) font/glyph resolution instead of rescanning
  the whole font stack per cell: warm-atlas full rebuild 38ms -> 14ms (-63%),
  cold-atlas 76ms -> 53ms (-30%) (#43)

### Fixed

- Native tab labels no longer regress to stale cached values after a relayout
  (pane split/close, font size change, sidebar toggle, fullscreen): AppKit
  re-derives tab labels from window titles on tab-group layout passes, so a
  debounced all-window title re-assert now runs once the relayout burst goes
  quiet (#41)

## [0.2.2] - 2026-07-22

### Added

- File paths in terminal output (absolute, `~/`, `./`, `../`, and bare
  relative tokens, with rustc/grep-style `:LINE[:COL]` suffixes) become
  Cmd+click links on local panes: hover resolves the text against the
  pane's cwd and linkifies only if the target exists on disk, probed on a
  worker thread through a TTL'd cache so a wedged network volume never
  stalls rendering (#38)
- Panes can be rearranged and moved across tabs by dragging them in the
  Tab Overview, which now renders each tab as a layout minimap compositing
  its panes at their split-tree positions: dragging within a tile swaps or
  split-inserts (center/edge zones), dropping onto another tab's tile
  moves the pane there with position targeting, and the running process is
  carried alive across the move (#39)

## [0.2.1] - 2026-07-21

### Fixed

- Shell- and tool-driven OSC 0/2 titles (Claude Code task names, ssh, tmux,
  REPLs) win over the dynamic process/cwd title again; staleness is judged by
  a cwd fingerprint captured when the title is set, so stale startup titles
  still fall back to the dynamic title. The rebind window is
  hook-order-independent and closes at OSC 133;A / 133;C or an executed
  LF/CR, and the XTWINOPS title stack (CSI 22/23) saves and restores the
  fingerprint alongside the title (#36)
- Closing the focused native tab no longer leaves the shared titlebar
  showing the closed tab's title: the promoted window's applied-title mirror
  is cleared so the next refresh re-asserts unconditionally (#36)
- Occluded native tabs keep their labels fresh: the lightweight title
  re-assert is decoupled from the throttled background pane-cache refresh,
  so idle or occlusion-flapped background tabs no longer freeze at an old
  title (#36)
- Tab-bar buttons repaint on every title change: the resolved title is now
  explicitly mirrored onto the NSWindowTab, so a spawn-inherited startup
  title no longer bakes into the button while the titlebar moves on (#36)

### Changed

- Local tab titles hide the `user@host:` prefix emitted by shell title
  hooks when the user and short hostname match the local machine; remote
  sessions (ssh) keep the full identity (#36)

## [0.2.0] - 2026-07-21

### Fixed

- Local tab titles now keep an explicitly assigned title authoritative;
  without one, they prefer the live foreground process or current working
  directory and use OSC 0/2 titles only as a fallback, preventing shell
  startup titles from pinning the tab to its launch directory (#34)

## [0.1.9] - 2026-07-20

### Added

- bench: fixed-168x36 region mode for the fire benchmark, enabling
  geometry-independent runs that approximate fullscreen sizes (scored
  upstream DOOM-fire runs still default to 80x24)

### Changed

- Release binaries are PGO-optimized: profiles are collected headlessly via
  the noa-grid ingest benches, merged with llvm-profdata, and the release
  bundle rebuilds with `-Cprofile-use` (+6% ascii / +4% synthetic ingest
  throughput on M4; `NOA_PGO=0` opts out) (#30)
- DSR/DA report replies flush per parsed chunk instead of at the drain-batch
  tail, so a loaded latency probe's round-trip is no longer bounded by the
  remaining parse time of an up-to-1MiB batch (#33)
- bench: fire producer v2 overlaps frame compose with the pty write
  (two-buffer ping-pong; identical byte stream, but v1/v2 fps are not
  comparable), and fire results rank by geometry-fair Mcells/s instead of
  raw fps; raw.tsv records the producer version so aggregations refuse to
  mix v1/v2 (#31)

### Fixed

- Background-tab window titles no longer freeze at their last-foreground
  value: title resolution moved ahead of the occlusion early-return, so
  closing a tab promotes the next tab with its correct title (#32)

## [0.1.8] - 2026-07-19

### Added

- bench: the fire axis, multi-terminal support (Alacritty, iTerm2, Warp,
  Terminal.app, Rio), fullscreen render-path measurement, HTML reports, and
  `docs/positioning.md` first ship in this tag — they were described in the
  0.1.7 notes but merged after the v0.1.7 tag was cut (#23)
- bench: `ghostty-nightly` terminal entry for a frozen-build baseline, a
  headless `cell_bandwidth` probe (consume/frames/store), the in-tree
  drain-staircase probe harness (S1 read / S2 parse / S3–S4 apply lenses),
  and a single-run `--real-one` mode for pipeline iteration

### Changed

- PTY drain ingest overhaul: complete plain and edge-SGR styled line floods
  are now recognized in the VT ground scan and applied as amortized line
  batches (`print_ascii_lines` / `print_sgr_ascii_lines`) with one grid
  rotation per batch; the screen grid became a base-offset ring so the
  full-height LF scroll is an O(1) base bump instead of an O(rows) rotate;
  batched rows seal to scrollback as raw byte spans packed straight to
  pages, skipping Cell-row materialization. ansi staircase real S3
  326→416 MB/s, proc S4 480→661 MB/s (#29)
- PTY reader: the master is O_NONBLOCK and drains the whole tty queue per
  wakeup; the refill bridge spins instead of yielding mid-flood and the
  reader declares USER_INTERACTIVE QoS, keeping the kernel tty queue from
  brimming while pipeline threads are runnable (S4 plain 292→360 MB/s) (#29)
- Scrollback sealing is truly asynchronous under sustained floods: seal
  batches scale with width to a ~1MiB raw-byte target (capped by the
  over-limit estimate allowance), a row-occupancy watermark skips
  blank-tail loads, and the packed store emits one u64 per cell with
  immediate span pack — feed_bench ascii 410→~500 MiB/s, in-app `time cat`
  0.472→0.455s (parity with ghostty nightly's 0.454s)
- `Cell` redesigned as a 24-byte POD with interned grapheme tails
- VT parser: whole in-chunk CSI sequences bypass the per-byte DFA, ground
  state C0 controls dispatch without it, pre-verified ASCII runs skip
  `print_str`'s re-scan, and the fire-shape micro path adds stack SGR
  dispatch plus a narrow print fast path

## [0.1.7] - 2026-07-17

### Added

- Dynamic tab titles: when the shell has not set an OSC 0/2 title and the tab
  has not been renamed, the title is derived live from the focused pane's
  foreground process and OSC 7 cwd tail (`cargo — noa`), matching the sidebar
  card naming; a plain interactive shell collapses to just the cwd tail (#22)
- bench: seventh harness axis "fire" (DOOM-fire IO stress, deterministic
  truecolor stream, producer-side fps), native-fullscreen measurement for all
  render-path axes on the launch display, five more terminals (Alacritty,
  iTerm2, Warp, Terminal.app, Rio — activate only when installed), and
  self-contained HTML reports; `docs/positioning.md` states the
  output-flood-first positioning (#23)

### Changed

- Keyboard/paste/IME input now bypasses the io thread's output-batch loop and
  writes straight to the pty writer thread, with the three keyboard-encoding
  modes read under a single terminal lock and echo-repaint debt tracked as a
  write-generation counter: loaded key-to-echo latency no longer degrades
  behind 1MiB output batches (#21)
- Switching to a tab with heavy output no longer stalls for a frame: occluded
  windows keep their pane cache warm via a globally throttled (250ms)
  background refresh, and the first frame after reveal presents the cached
  instances instantly, deferring the incremental rebuild to an immediately
  scheduled follow-up frame (was ~93ms cold / ~38ms warm full rebuild at
  200x60) (#24)

### Fixed

- `sidebar-hotkey` is no longer registered as a system-wide Carbon global
  hotkey (it grabbed cmd+shift+s — "Save As…" — from every application); it
  is now an in-app rebind of `ToggleSidebar` through the keybind engine, with
  explicit `keybind` entries still winning, conflict diagnostics, and the
  Sidebar menu accelerator tracking the effective chord (#25)
- Closing a native macOS tab left the surviving tab unable to receive
  keyboard input: AppKit moves first responder off winit's content view
  during tab teardown; the deferred focus-restore path now reassigns first
  responder to the content view and re-arms IME (#26)
- After closing a tab with cmd+w, the next plain keypress could resolve as a
  chord (e.g. `f` opening Search): stored modifiers are now reset on focus
  loss, and the synchronous focus-restore block that raced AppKit teardown
  (intermittent crash) is removed in favor of the deferred path (#27)

## [0.1.6] - 2026-07-16

### Changed

- Idle memory: the ~18 curated CJK fallback fonts are no longer resolved
  eagerly at startup (which faulted whole `.ttc` files into the page cache);
  they resolve lazily on the first CJK glyph miss via the same
  priority-ordered, cmap-gated lookup, so glyph selection is unchanged.
  Measured idle RSS: 239MB → 133MB (#20)
- Shell integration prompt marks (OSC 133 D/A/B + OSC 7) are now emitted as a
  single builtin `printf` per prompt, with OSC 7 switched to the
  `kitty-shell-cwd://` scheme (raw path, no per-character percent-encoding):
  ~60µs → ~7µs per prompt in zsh, ~3.7ms → ~7µs on non-ASCII paths (#19)

### Fixed

- Shell integration no longer leaks noa-only bookkeeping into the session
  environment: `ZDOTDIR` is unset after startup when the user never had one
  (Ghostty parity), and `USER_ZDOTDIR` is a plain unexported variable (#19)

## [0.1.5] - 2026-07-16

### Added

- Remote App QR pairing: a settings-panel row renders the noa-server
  connection payload (URL + token) as a QR code for one-scan pairing from a
  remote app (#15)
- Client mode: attach a pane to a remote noa-server as a raw VT stream, with
  parser-state seeding, scrollback history backfill, and client connection
  config keys (#12)
- Keyboard-only copy mode: grid-owned selection with character/word/line
  motions, rendered selection and hollow cursor, plus keybindings and command
  palette entries (#11)
- `send-selection-send-enter` config key (default off): the send-selection
  picker follows the paste with an Enter, queued atomically with the paste so
  a dropped paste never submits a stale prompt line (#10)
- `-e <command...>` CLI flag: run a command instead of the login shell in the
  first window (Ghostty `initial-command` parity — first surface only;
  suppresses session restore)
- `bench/`: reproducible 4-axis cross-terminal benchmark harness
  (`bench/run_all.sh` — throughput, scroll, DSR latency, dual-sentinel
  startup) with methodology and recorded results
- Env-gated performance instrumentation: `NOA_LATENCY_TRACE=1`
  (key→present timing) and `NOA_STARTUP_TRACE=1` (startup stage breakdown)
- `cursor-stop-blinking-after` config key (default `10` seconds): the cursor
  settles solid after that long with no input/output on the focused pane, so
  an idle noa schedules no blink wake-ups. **Intentional default deviation
  from Ghostty** (which blinks forever), benchmark/idle-power motivated —
  `0` restores Ghostty-parity eternal blink (see CONFIGURATION.md
  "Deviations from Ghostty defaults")

### Changed

- New tabs are inserted after the current tab instead of at the end, with
  native and internal tab order kept aligned for navigation, closing, and
  session persistence (#14)
- Config live-reload cadence: the idle file poll slowed from 500ms to 3s;
  window focus gain and settings-panel commits now expedite an immediate
  check instead. Net effect: edits made in another app apply on refocus
  (faster than before), while a save from *inside a focused noa pane* (e.g.
  `vim` editing the config in that window) applies within ≤3s (was ≤500ms) —
  refocus the window or use the settings UI to apply instantly
- Query-only pty batches (DSR/DA/DECRQM/XTVERSION/Kitty-keyboard reports —
  e.g. a TUI capability poll or latency probe) no longer wake the renderer:
  nothing visible changed, and skipping the snapshot pass removes the main
  contributor to the DSR round-trip p99 tail

- Bulk-output throughput: scrollback rows are now sealed in deferred batches
  and packed off-thread; pty reads are flow-controlled by a byte budget with
  congestion read-coalescing (ASCII +22%, Unicode +38% on the reference M4)
- Input latency: swapchain depth lowered to 1, keystroke echo bypasses the
  redraw floor, and pipeline threads use a traffic-gated bounded spin before
  parking (DSR round-trip 16µs median / 51µs p99 on the reference M4)
- Warm startup: the pty is pre-spawned, the primary font face loads before
  the full fallback stack, the GPU is prewarmed, and the window shows with a
  pre-painted theme-background frame before font/renderer init completes
  (window-visible + prompt-ready in ~143ms on the reference M4)
- Unicode print path: SIMD UTF-8 validation, BMP-indexed width table, and
  unified decode (no re-decoding between parser and grid)

### Fixed

- Child processes now see `TERM_PROGRAM=Noa`, so shells and TUIs can identify
  the hosting terminal (#17)
- `noa-ipc` grid coordinates are stable session-absolute row coordinates:
  `getGrid` and output notifications survive scrollback eviction, coordinate
  generations are versioned, and copy-mode indexing is translated once at the
  IPC boundary (#13)
- Keystroke echo could be delayed up to one redraw-floor interval (~8ms)
  while cursor-blink repaints were active
- IME composition (`Preedit`/`Commit`) now counts as typing for
  `cursor-stop-blinking-after`: a CJK composition paused longer than the
  idle window no longer freezes the cursor solid mid-preedit
- `noa-ipc`: a server shutdown whose loopback wake connection failed used to
  leak the accept thread parked in `accept()` forever; it now force-closes
  the listening socket (fd-reuse-safe dup2-over) and joins the thread with a
  bounded timeout

## [0.1.4] - 2026-07-13

### Fixed

- Closing a native tab no longer leaves the newly selected tab unable to
  receive input: focus is restored after AppKit finishes its own tab
  selection instead of racing it

## [0.1.3] - 2026-07-13

### Added

- `noa-server`: JSON-RPC over WebSocket control server (new `noa-ipc` crate)
  with token auth, read/input/manage scopes, pane output subscriptions,
  configurable bind address for LAN access, and settings-panel rows for
  enable/port/scopes/bind, server status, and one-click token copy (#2)
- Process monitor overlay listing per-pane foreground process, CPU, and
  memory, backed by foreground-process-tree metrics collection (#2)
- JPEG and WebP background images (magic-byte dispatch, decode capped at
  64 MiB RGBA), including slideshow support (#4)
- Configurable sidebar width (`sidebar-width`, 200-600 pt) and font size
  (`sidebar-font-size`, 8-20 pt) with live Settings rows (#9)
- Embedded Symbols Nerd Font Mono fallback so Nerd Font private-use-area
  icons render without a locally installed Nerd Font (#8)

### Changed

- Hot-path performance: combining-buffer and row-instance-buffer reuse,
  cached cursor blink state, terminal lock split across PTY chunk
  boundaries, linear-scan mode storage, SWAR printable-run scanning, and
  in-place cell erase/shift (#5)
- Documentation (specs, user guide, runbooks, protocol references,
  benchmark README) translated to English

### Fixed

- Cmd+K clear repaints the shell prompt instead of leaving a blank screen,
  matching Ghostty's clear semantics (prompt-aware via OSC 133, no-op on
  the alternate screen) (#7)
- Fallback glyph styling and sizing aligned with Ghostty: no synthetic
  bold/italic on fallback faces, natural-size rasterization for ordinary
  text, cell-fit only for Nerd Font icons (#6)
- IME preedit and OS composition are discarded on window focus loss, so
  refocusing no longer swallows keypresses (#3)
- Redraws during synchronized output reuse the pre-sync snapshot (#5)

## [0.1.2] - 2026-07-11

### Added

- Theme & Settings overlay v2: favorites, attribute filtering (cycle with Tab,
  hop back with Shift+Tab), undo toast, and mouse-wheel scrolling, with the
  overlay split into dedicated Theme and Settings modes
- Settings panel enrichment: search, category badges, per-key descriptions,
  and reset-to-default, plus newly exposed `scrollback-limit`,
  `cursor-style-blink`, `minimum-contrast`, and `macos-option-as-alt` keys
- `Cmd+,` opens the settings overlay, and Tab reopens the last-used mode
- Mode-specific native macOS overlay view rendering with dedicated TUI text
  rendering for the theme settings overlay

### Changed

- Grid reflow is throttled during interactive resize
- Render and PTY locks use `parking_lot` mutexes, avoiding poison cascades
- Shape cache returns shaped runs as shared `Rc` slices; the VT parser reuses
  its SGR attribute buffer and pre-seeds OSC collection capacity
- Theme catalog data is `Arc`-shared, idempotent ViewModel rebuilds are
  skipped, and fuzzy rescans are narrowed

### Fixed

- PTY spawn failures are surfaced instead of silently closing, and io threads
  are reaped off the main thread
- OSC 52 clipboard writes are coalesced to the last write per feed batch
- Oversized kitty raw images are rejected before size arithmetic can overflow
- Light/dark pair theme configs are no longer silently overwritten
- Settings badge classification, font-family reset, no-op reset flash, and the
  scrollback-limit increase clamping bug
- Undo no longer reverts commit-only rows in the theme settings overlay
- Overview layout respects titlebar and content insets, and the overview
  search bar no longer hides under the tab bar
- Favorites chip no longer overlaps the cycle hint; overlay text widths are
  measured dynamically
- Command palette no longer shows a redundant Preferences item

## [0.1.1] - 2026-07-11

### Added

- AppleScript integration: sdef dictionary, Apple Event handler, app state
  snapshot, text input conversion, event-loop bridge, `macos-applescript`
  config key, and a smoke test script
- Kitty graphics: animation frames, shared-memory transfer, and a configurable
  image size limit
- Ghostty config compatibility: config-file includes, light/dark theme pairs,
  palette overrides, and the `block_hollow` cursor style
- Alpha-blending modes: `native` / `linear` / `linear-corrected`
- Quick terminal layouts, and appearance-driven theme switching with live
  palette reload
- Session overview paging so every session is reachable, with all pages live
- macOS titlebar proxy icon and force-click Quick Look
- Fallback glyphs are scaled to fit their cell span, preventing overshoot
- `NOA_PTY_CAPTURE` debug capture of raw PTY bytes
- Sidebar preview raised to a maximum of 20 lines

### Changed

- Scrollback rows are packed as style runs directly into the page arena
- Overview pill textures are cached and card GPU resources pooled
- Redraws are paced to the monitor refresh rate; idle kitty lock scans are
  skipped
- PTY writes no longer double-copy; the IME trace env check is cached
- io thread and sidebar band rendering split into focused modules, with new
  behavior tests and a cached-render-path equivalence test

### Fixed

- Quick terminal show/hide flicker, and quick terminal opening on a stale
  window's screen instead of the configured one
- Native overlay cards are kept alive across content syncs
- Overflowing kitty graphics geometry is rejected
- Total config-file includes are capped

## [0.1.0] - 2026-07-10

### Added

- Initial release: a faithful Rust clone of the Ghostty terminal emulator for
  macOS (Apple Silicon), built on `winit` + `wgpu`
- From-scratch VT parser (`noa-vt`) and terminal state model (`noa-grid`) with
  conformance tests
- GPU instanced-cell renderer, font discovery/rasterization/atlas pipeline,
  and the vendored Ghostty-compatible theme catalog (574 themes)
- Ghostty-compatible configuration discovery, parsing, and precedence
- Session sidebar, session overview, quick terminal, command palette, native
  tabs, and macOS app bundle packaging with signing/notarization CI

[0.1.6]: https://github.com/simota/noa/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/simota/noa/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/simota/noa/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/simota/noa/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/simota/noa/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/simota/noa/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/simota/noa/releases/tag/v0.1.0
