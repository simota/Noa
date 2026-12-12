# Widget navigation and display

The standalone widgets share display preferences and task handoffs while keeping
their own stored sessions. Task handoffs prefill start forms or open selected
tasks and saved runs. Prefilling a form does not start agents.

## Find a widget by its purpose

The command palette searches Japanese purpose words as well as the existing
English names and descriptions:

| Search | Opens |
| --- | --- |
| 準備, 開発環境 | Scaffold |
| タスク, 期限 | Tasks |
| レビュー, 指摘 | Review |
| 検証, 動作確認, 証跡 | Verify |
| ワークフロー, 工程 | Workflow |
| 使用量, 利用量, 残量 | Agent Usage |
| ウィジェット, カタログ | Repository Widgets |
| 表示設定, 文字サイズ, 密度 | Widget Appearance Settings |

`widget-settings.open` opens the common preferences through the installed widget
host. Every widget also accepts `--widget-settings` by itself, before backend or
repository initialization.

The preferences offer system, light and dark appearance, body and input text at
100%, 115%, 130% or 150%, and standard or compact spacing. **文字サイズ**
scales labels, buttons, editable text and tags (state, severity, verdict, counts and
the デモ badge). Menus, segmented controls and steppers grow in the toolkit's
control-size steps, which stop at 115%; number inputs keep their default size,
because the toolkit offers no size for them. Compact spacing changes whitespace
without reducing the text scale or the minimum pointer targets. Save, then
reopen an already open widget to apply the saved settings. The settings window
previews the selected appearance and text size before saving.

Preferences are stored in `noa/widget-appearance.json` under the platform's data
directory. `NOA_WIDGET_APPEARANCE_FILE` can select an absolute file path for a
reproducible display. Demo and snapshot runs use their default appearance unless
this override is supplied, so a user's preferences do not silently change
reference screenshots. A damaged settings file does not prevent opening a
widget; the settings window reports the problem and can replace it on Save.

## UI rules

Every widget and the settings window follow these rules.

1. A state that waits on a person (approval, question, failure, conflict, an
   unresolved required item) and its next action are visible, or one obvious click
   away, at the minimum window of 720 × 640 and at 150% text.
2. One primary (accent-filled) action per region, on the subject it acts on.
   Irreversible actions use the destructive emphasis, name their consequence in the
   label, need an explicit confirmation and are never bound to Return. At most one
   Return default per screen, never on a history row.
3. One word per state across a screen and across widgets. States that need a
   person are tags in warning or critical tone; other states are muted text. Colour
   is never the only cue.
4. Type roles come from `chrome::text` (Screen 16, Body 14, Heading 13 strong,
   Note 12 muted). Nothing is smaller than 12 at 100%, and everything a person
   reads follows the text scale.
5. Colours come from theme roles, `chrome::look::tone_ink` or the shared series
   colours; no fixed colour for text or marks. Text reaches 4.5:1 and marks 3:1 in
   light and dark.
6. Layout runs header band → view bar → content → status bar. When space runs out,
   the chrome compresses and panes switch before content is clipped; nothing is
   drawn outside the window or over other text.
7. An action's result shows where it was taken; counts and selection agree
   between views; the selected item is drawn as selected.
8. Every control has an accessible name that includes its subject; focus is
   visible (3:1) and returns where it came from when a dialog or menu closes.

Confirmations follow from rules 2 and 8. A review of the first pass found each
of these broken in at least one widget, so check them whenever a confirmation is
added:

- While a confirmation shows inside the window (an armed or asking state), no
  Return default elsewhere in the window fires. Return does nothing or cancels.
- Arming moves the focus to the cancelling control, so a held key or a repeated
  Space alternates between arming and cancelling and never confirms. The
  platform reports neither key releases nor repeats: a second press of the same
  key is never a confirmation.
- The count, the names in the confirmation text and the targets sent come from
  one list, and the armed state is dropped when the person changes selection,
  round, tab, filter or pane, and consumed when the command is sent.
- Closing every agent pane is one operation everywhere: 「ペインをすべて閉じる…」
  with the destructive look, then a Critical dialog whose Cancel takes Return
  and Esc.
- A window rebuilds what fixed its colours at build time (destructive buttons,
  series colours, state ink) when the system appearance changes, keeping drafts,
  selection, scroll and focus.

A test for a confirmation asserts that no command at all is sent on Return while
it shows, with a draft in the composer and while paused, not only that the
confirmed command is absent.

The shared chrome (`widgets/shared/chrome`) carries these rules:

- `header`: the context gives way first, then the title; the actions and tags wrap
  onto further lines instead of leaving the window, so each stays a real button.
- `status`: one line. The presence sentence shrinks to its floor (normally 0)
  before the notice, which carries the current state, is cut; the whole sentence
  stays in the badge's accessible name.
- `tag::Tag`: the toolkit tag's look per tone, sized by the text scale. Use it for
  any tag a person reads; `look::state_mark` and the status badge use it.
- `controls::control_size`: the control size for menus, segments and steppers at
  the saved scale.
- `destructive`: the irreversible-action button, critical at rest and filled while
  armed for its confirming press.
- `series`: distinguishable colours for chart series and agent names, readable on
  every ground; `series::of_agent` gives each agent the same colour everywhere.

## Follow a task through its next step

Scaffold's task-creation result includes **作成したタスクを開く**, which opens Tasks
with the created task selected. Existing tasks retain the same navigation action.
In folders without Git, creating setup tasks remains available, but the Tasks
shortcut explains its Git requirement and stays disabled until a rescan finds a
Git repository.

Tasks offers **この版をレビュー** and **この版を検証** for a recorded change that
has no corresponding session. The launch carries the repository, recorded base,
full target commit, task selector and run ID. The action checks that the displayed
revision is still the run's current recorded revision before it launches the
other helper. Opening the form runs no agents.

Review and Verify accept the handoff as:

```text
--repo=ABSOLUTE_DIR --base=FULL_SHA --revision=FULL_SHA
--origin-repo=ABSOLUTE_DIR --origin-task=TASK_SELECTOR --origin-run=RUN_ID
```

Both commits must be full hexadecimal object IDs. The origin arguments are
all-or-none and require the repository and both commits. Demo and stored-session
modes cannot be combined with a task handoff.

When the person starts the session, the runner compares the captured repository
and both commits against the explicitly requested task/run, its `ChangeBase`
and `ChangeSeen` records, and the exact originating Tasks workspace.
A stale or mismatched handoff is refused. It never silently chooses a different,
newer task run just because that run has the same commit. The resulting session
is linked to the original task; the existing **元のタスクを開く** action returns to it.
A new Review or Verify form clears the previous handoff's explicit identity.

Tasks can also open Workflow with the selected task's title and objective.
Workflow records the origin and publishes bounded result references for Tasks to
show, including its run, state, target digest and PR when present. Those results
remain Workflow agent reports; they are not presented as Review or Verify widget
sessions, and do not satisfy those widgets' evidence contracts. See
[Workflow](WORKFLOW.md) for assignment presets, immutable runs and result details.

## Use smaller windows

Tasks and Review can be narrowed to 720 logical pixels. Tasks switches between
its list and selected detail. Review shows one of its existing panes at a time:
**対象・パネル**, **指摘・結果**, and a third pane named by what it shows:
**指摘 F2 の詳細** with a finding selected, **取りまとめ・修正依頼** when the lead's
summary holds a fix request, else **取りまとめ**. Selecting a finding reveals its
detail; choosing a center tab returns to the findings/results pane. Widening the
window restores the split panes and their prior sizes. A Review window shorter
than 720 points at 100% text (taller at larger text) folds the instruction
composer to one **追加指示を書く…** line; opening it keeps the draft.

Changing the layout reuses the existing editor widgets. Resizing or changing
panes does not recreate a search field, discard a draft, or change the selected
item. Review's initial form and past-session cards stack vertically at a narrow
width; when an interrupted review can be resumed, a line atop the form says so
and **過去のレビューへ** brings the list into view. Verify retains its existing
compact pane navigation.

Repository widget rows wrap when their contents no longer fit. Text input widths
follow their parent instead of retaining the old fixed 360-pixel width. A data
refresh that has no view change does not rebuild the body; updates retain live
text-input subtrees and restore action focus by stable component identity. See
[Repository widgets](REPOSITORY_WIDGETS.md) for action status, catalog diagnostics,
fixtures and image previews.

## Plan by due date

Tasks' calendar separates **予定**, **実績**, and **両方**. Planned entries come from
the task's due date; actual entries come from recorded run starts and finishes.
Both can be shown for the same day without treating a due date as an execution
record. Overdue unfinished tasks are marked, and selecting a calendar entry
opens its task detail. Dense days expose the remaining entries rather than
silently dropping them.

## Inspect saved images

Verify's gallery and criterion details show native PNG, JPEG and WebP thumbnails.
A single worker verifies the saved file and digest before bounded decoding; the
UI reuses a limited cache. Select an image to open a native window with image
metadata and fit/original-size controls. Unsupported media and unavailable or
invalid images retain their existing open/compare routes. The thumbnail is a
reduced sample; inspect the original-size view for pixel-level comparisons.
See [Verify image previews](VERIFY.md) for the exact limits and fallback behavior.

## Validation scope

Layout and handoff tests cover narrow panes, preserved drafts, incomplete launch
arguments, and explicit task identity when more than one run records the same
commit. Catalog and lifecycle tests exercise malformed definitions, fixture
bounds, delayed reports, duplicate requests and recovery. Visual behavior on a
real macOS or Linux desktop still needs manual review, especially Japanese IME,
large text, and a mix of long labels and small windows. A successful compilation
or headless layout test is not a claim of manual visual verification.

## Check keyboard flows without a window

Every widget's headless snapshot takes scripted input, so focus and keyboard
paths can be checked through the real event path (the screen's own
`dispatch`, then layout and render) without a person at the window. The
parser is `widgets/shared/keys.rs`.

- `--keys=SEQ` and `--click=X,Y` (logical px) go with `--snapshot`; both may
  repeat and run in command-line order. `--click` sends a pointer move, press
  and release of the primary button.
- Scripted input needs demo data: a widget's `--demo` flags, or widget-host's
  offline `--manifest` / `--preview-id` preview. A snapshot of live or stored
  data (no demo flag, `--session=DIR`, `--repo=DIR`) refuses `--keys` and
  `--click` at startup, because a click there could reach a running Noa, an
  agent or your files.
- Plain characters are typed (`?` and capitals with Shift, as the platform
  reports them). Named keys: `<Enter> <Esc> <Space> <Tab> <S-Tab> <Up> <Down>
  <Left> <Right> <Backspace> <Delete> <Home> <End> <PageUp> <PageDown>`.
  Chords are modifiers (`Cmd`, `Ctrl`, `Alt`, `S` or `Shift`) and a key:
  `<Cmd-K> <Cmd-L> <Cmd-F> <Cmd-Enter> <Cmd-S-Z> <Alt-Left>`. A character with
  Shift types its shifted symbol, as the keyboard does (`<S-1>` types `!`).
  Any other `<` is typed, so `Vec<T>` types those characters. A control
  character anywhere, inside `<...>` included, is an error.

```sh
# Tab twice: the focus ring lands on "Noaに計画を依頼"
tasks --demo --layout=list --keys='<Tab><Tab>' --snapshot=tab.png --size=720x640
# ⌘F focuses the findings search; --click then switches the tab
review --demo --tab=findings --keys='<Cmd-F>' --click=420,107 --snapshot=find.png
```

Compare with the same command without `--keys`; look at the image, as with any
snapshot. widget-host takes the same flags on `--manifest` / `--preview-id`
snapshots (`--manifest=.noa-widgets/agent-request/widget.json --keys='<Tab>'`);
scaffold takes them as `--keys=SEQ` (not `--keys SEQ`).
