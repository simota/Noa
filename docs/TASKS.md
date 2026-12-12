# Move a task through its related widgets

Tasks keeps local tasks, GitHub issues, and code markers in one workspace.
Choose a task to see its description, personal properties, agent runs, and
related results. `tasks --repo=/path/to/project --select=t-123` opens a
specific local task; issue numbers use `--select=#12`.

## Choose the next step

**着手可能** lists Todo and Backlog tasks whose prerequisites are resolved
and whose current task/run state allows a start. **依存待ち** lists
unfinished tasks with unresolved prerequisites. Both use all available
local tasks, GitHub issues and code markers, including tasks hidden by the
current project, source or search filter. A missing prerequisite remains
unresolved; use **再取得** or edit the relationship to resolve it.

The detail panel's **タスクのつながり** shows prerequisites, dependents,
the parent and children with their current work states. **開く** follows
an available task across filters; **元のタスクへ戻る** or `Esc` returns to
the previous view. If the original task no longer belongs to that view,
Tasks explains why and clears its detail and selection. Child progress
counts Done, unfinished, Canceled and unavailable tasks separately.
An unreadable source shows its cause and remains unresolved even if its
old personal state was Done. It can still be opened to inspect the problem.
Completing a parent does not complete its children.

Use **今日が期限**, **期限超過**, or **期限順** to choose work by its due
date. Pins remain first, and undated tasks sort after dated tasks within
each pin group. Search and saved views can combine these conditions:

```text
is:ready project:"設定の改善"
is:waiting -source:code
due:today priority:high
due:overdue -is:done
due:>=2026-12-01 due:<=2026-12-07
due:none has:dependencies
```

`due:today`, `due:overdue` and `due:upcoming` use the local calendar day
and exclude Done/Canceled work. Exact dates and date ranges also find
finished work. Existing `blocked:` / `is:blocked` searches still mean
that a dependency relationship exists; use `waiting:` / `is:waiting`
for unresolved prerequisites, or `has:dependencies` for explicit wording.

Before creating a worktree, brief or agent run, the worker rereads the
saved plan and local task files, and rescans code markers when relevant.
A newly reopened prerequisite, newly completed plan, unavailable source
or damaged plan refuses the start with an explanation. GitHub checks use
the latest fetched listing supplied on submission; they do not perform
an additional remote request. **再取得** updates that listing. A ready
task still needs an installed agent and a working Noa control connection.

## Review and verify a recorded change

The current change version in **関連成果** offers **この版をレビュー** and
**この版を検証** when that kind of session is not registered for the version.
Each button opens the corresponding setup form with the task's repository,
the run's recorded starting commit, the selected full commit ID, and the
original task/run filled in. Review the setup before starting an agent.

The button checks the recorded version again before opening the form. If a
new version has arrived, the starting commit is unknown, or a commit has been
removed from the repository, it shows an explanation instead of silently
checking another target. A session that belongs to an older version remains
visible as historical evidence.

## Hand work to Workflow

**Workflow で進める** opens Workflow's setup form with the selected task's
title and full loaded description. The handoff does not create a run until
the user starts one there. The objective is an immutable, private JSON file
under the Tasks data folder. Titles are limited to 4 KiB and objectives to
64 KiB; an oversized instruction produces an explanation rather than being
truncated.

Workflow records the original task and publishes bounded result summaries
back to **関連成果**. Its run can be reopened from there, and Workflow offers
a link back to the selected task. These entries are explicitly labeled as
Workflow agent reports. They do not register a Review or Verify session and
do not stand in for those widgets' decisions.

## Start factory tasks without the window

`tasks-intake` hands ready local tasks to Workflow from a script or the
software factory. It is built from source with the widget
(`cargo build --manifest-path widgets/tasks/Cargo.toml --bin tasks-intake`)
and is not part of the app bundle.

```text
tasks-intake run  --repo PATH --workflow-control PATH --max-per-day N [--max-effort E]
tasks-intake list --repo PATH
```

A local task is taken in when it carries the label `factory` (exact,
case-sensitive) and is ready: Backlog or To do, no unfinished prerequisite,
and no Tasks agent run left open. GitHub issues and code markers are never
taken in. A prerequisite on a code marker, or on an issue missing from the
saved GitHub listing, stays unfinished, so the task waits. A task that
already has a Workflow result in **関連成果** is never taken in, including
one started from the Workflow window.

Each `run` starts at most one Workflow run. It writes the same handoff as
**Workflow で進める** and calls `workflow-control start --request FILE
--task-origin HANDOFF`, recording `FILE` before the call. A start whose
outcome is unknown is settled at the next `run` by sending the same file
again; until then nothing else starts. When `workflow-control receipt` does
not know the file's request ID, the file is sent again only while the day's
starts are under `N` and the task is still ready; otherwise it stays
submitted, because a request Workflow has queued but not yet answered has no
receipt. A refused start keeps its file as `<n>.refused.json`, and the task
goes back to the queue for the next start with a new file.
No start is made while Workflow's current run has a running, waiting or
uncertain stage, or once `N` starts are recorded for the local day.
`--max-effort` is passed to `workflow-control start` unchanged.

The ledger is under the Tasks data folder,
`<repo-key>/factory-intake/ledger.json`, with the request files in
`requests/`. `run` prints one JSON object: `queue` (submitted and queued
entries, head first), `recovered` and `started` (an entry or null),
`budget` (`day`, `used`, `max`), and `reason` and `detail` when nothing
started. `list` prints every entry. A task that stopped being ready while
queued is marked `withdrawn` and is not taken in again; one whose file
cannot be read stays queued, and an unreadable tasks folder fails `run`
before the ledger changes. Nothing calls
`run` on a schedule; the factory, a person or an external timer does.

## Plan with the calendar

The calendar has three modes: **予定** (personal due dates), **実績** (actual
run starts and task completions), and **両方**. The choice is saved with the
workspace preferences. Due dates use the local calendar day. An unfinished
task becomes **期限超過** after the end of that day; a task marked complete
or canceled does not become overdue. Editing a due date does not change any
recorded run or completion time.

Select an item to open its task. **+N 件を表示** opens the full list for a
crowded day above the grid; selecting it again closes that list. In planned
and combined modes, **期限なし N 件** in the heading lists the unfinished
tasks without a due date above the month; pressing it again hides them. A
month shown afresh opens on today's week when the window cannot show the
whole month. Marks name what they are (▶ agent, ✓, 期限, 期限超過) in
theme inks, and the selected task's items are drawn selected. Existing
source, text, label, and saved-view filters still apply.

## Counts, states and selection across layouts

The filter line counts the tasks the sidebar destination and the filters
let through, the same number in every layout. A layout that shows fewer
says **N 件中 M 件を表示** and which it shows: the board leaves source-closed
tasks older than seven days to the list (its 完了 column says how many), the
timeline shows the last fourteen days' runs and closes, the calendar the
month. A selected task that the layout leaves out is named under the
filters with **リストで表示**, and the next layout that shows it selects it
again; no shortcut acts on it meanwhile.

One word names a state everywhere: the board's columns use the work-state
words (未着手 / 進行中 / レビュー中 / 完了), and an agent's state (実行中,
承認待ち, 入力待ち, 失敗, 実行終了, 報告ありで終了, 報告なしで終了) is the
same on a list row, a timeline row, the detail and in search, and the same
as Agent Dashboard's. A search for a word earlier versions showed (許可待ち,
エラー, ペイン終了) still finds that state. A local task
shows its `t-…` id wherever an issue shows `#N`. The timeline draws a run
still going as a filled accent bar, one that ended with a report as a filled
warning bar, one without as an outlined bar, and a close as a dot; each row
also says its last run's state and its accessible name lists every run.

A run card's **エージェントを終了** (or **ペインを閉じる** once the agent
ended) closes the agent's pane in Noa: it sits apart from the buttons that
open things and acts on a second press. The first press moves the focus to
**取り消す** beside it, so a held Space cancels instead of confirming, and
Return never confirms; the second press is spent when the close is sent.
**取り消す**, Escape, any other control or a shortcut that changes the
selection, layout or filter takes the first press back.

## Use a smaller window without losing the current view

Tasks accepts a 720 × 640 window. Below 1120 pixels, the sidebar's smart
lists become a menu at the start of the count line, **その他 → サイドバー**
(⌘B) shows the sidebar in place of the tasks, and selecting a task opens a
full-width detail panel. On the board, the detail also takes the window's
width when, beside it, the four columns would be too narrow for their
cards' words at the current text size. **一覧へ戻る** (Esc) returns to the
current task view with the focus on the task's row. When the filter line is too narrow
for its text size, **取得元** and the label filter fold into one
**絞り込み** menu whose title names what is filtered. The header keeps
**Noaに計画を依頼**, **新規**, **再取得** and **その他** (the command
palette, the sidebar and the keys' help) on one line; keys are in their
tooltips and accessible names. Resizing keeps the chosen board, list,
timeline, or calendar layout.

Clock-only updates replace age labels in place. Content updates preserve
keyboard focus on the same task or action when it still exists. Open menus
defer structural rebuilding until they close. Scroll positions and editing
forms remain available across routine updates.
