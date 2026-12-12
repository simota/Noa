# Ember: a personal assistant widget

Ember adds a persistent assistant window to Noa. It holds a conversation,
remembers preferences the user explicitly saves, finishes independent document
and source-research requests while the conversation continues, and can make
changes to a Git project in a separate worktree.

Ember is a front end. The work is done by a coding agent CLI (**claude**,
**codex** or **agy**) that Ember starts in a pane of the running Noa, through
Noa's control server. Ember builds each request's brief, decides how much the
agent may do for that kind of request, and takes the answer back from a file.
Ember itself makes no requests to a model provider.

The first release ships with the macOS bundle. Its storage, context, service,
backend and native layout tests also run on Linux. The existing Ember menu-bar
pane list and `ember.toggle` remain available.

## Set up

Ember needs three things before it can answer.

1. **Noa's control server, with the `control` and `input` scopes.** The server is
   off by default (`server-enable = false`, `server-scopes = read`). Add these
   lines to Noa's config file (`$XDG_CONFIG_HOME/noa/config`, or
   `~/.config/noa/config`) and restart Noa:

   ```
   server-enable = true
   server-scopes = read,control,input
   ```

   Ember also needs a Noa that supports board tabs. With the server off, with a
   missing scope, or with Noa not running, Settings and the notice say which of
   these it is and show the two lines above. Nothing is sent until it is ready.
2. **At least one agent CLI installed and logged in**, on the path of your login
   shell. Ember asks the login shell which of `claude`, `codex` and `agy` it can
   run (a check of up to 10 seconds, made at start and on **再接続**). Ember does
   not log an agent in for you.
3. **An Ember data directory that is not temporary.** Ember refuses to start with
   its store under `/tmp`, `/private/tmp` or `$TMPDIR`, because briefs and replies
   live there.

Open **Ember** from the View menu, the command palette (`ember.open`), or the
Ember menu-bar entry. The palette also matches エンバー, マイエージェント,
相談, 記憶, 調査 and 文章. A focused pane's directory is offered as a project;
opening the widget does not share the pane's terminal output or repository files.

After adding the config lines or logging an agent in, use **再接続** in Settings.
Changes to Noa's config need a Noa restart.

## Choose an agent

Settings shows **claude**, **codex** and **agy** as three choices, with one line
under them for each: available, or not found. An agent that the login shell
cannot find is disabled, with the reason (it is not installed, or not on the
login shell's path). If the installation could not be checked, all three stay
selectable and say so; the pane would then show the shell's own error.

The choice is saved with **エージェントと通知を保存**, and the header shows the
selected agent. Model and effort are not settings. Ember picks them from the
kind of request:

| Tier | Claude | Codex | Agy |
|---|---|---|---|
| T0 conversation (light) | haiku, low | gpt-6-luna, low | gemini-4-hydrogen-low, low |
| T1 research and documents (standard) | sonnet, medium | gpt-6.1-terra, medium | gemini-4-argon-medium, medium |
| T2 change (strong) | opus, high | gpt-6.2-sol, high | gemini-4-neon-high, high |

Each run records its agent, model, effort and tier. Activity shows the agent in
the run's details; a saved run keeps what it ran on even after you switch agents.

## Tiers and what each may do

The permission of a run is decided by Ember from its kind, when the pane is
started. A brief cannot raise its own tier. Settings states the same thing in one
line per tier.

| Tier | Run kinds | The agent may | Pane |
|---|---|---|---|
| T0 | conversation | read. Write only its own reply area | One long-lived float per scope on a read board tab |
| T1 | research, document | read. Write only its own reply area | One float per request on a read board tab, closed when the run ends |
| T2 | change | edit inside a dedicated git worktree. **No OS sandbox confines it** | One float per request on a change board tab, closed when the run ends |

How each limit is applied differs per agent. These are the results of probes run
on 2026-11-29 with claude 2.1.332, codex-cli 0.172.0 and agy 1.5.19, as
interactive floats on a throwaway repository.

**T0 and T1 (read-only)**

| Agent | Flags | What the probe found |
|---|---|---|
| claude | `--restricted --permission-mode dontAsk --allowed-tools Read Glob Grep "Edit(//<reply area>/**)" --add-dir <reply area>` | The reply was written, a project edit was refused, there was no shell and no prompt. File-write rules are `Edit(//absolute/**)`; `Write(...)` does not grant write. Without `--restricted`, a user setting `sandbox.autoAllowBashIfSandboxed` gives Bash, which wrote the project. `--restricted` shows a one-time onboarding dialog and drops WebFetch. |
| codex | `-C <reply area> -s workspace-write -a never` plus `-c sandbox_workspace_write.exclude_slash_tmp=true -c sandbox_workspace_write.exclude_tmpdir_env_var=true` | **No flag made codex read-only.** Commands that the user's `~/.codex/rules/*.rules` allow (for example `gofmt -w`) ran outside the sandbox under both `-s workspace-write` and `-s read-only` with `-a never`, and wrote the project. Interactive codex 0.172.0 has no flag that turns rules off. |
| agy | `--mode plan --settings <json>` allowing `write_file(<reply area>)` and denying `command(*)` and `write_file(<project>)` | `--mode plan` alone prompts for the reply write, edits and shell. With the settings, the reply was written and edit and shell were refused with no prompt. Whether `--settings` merges with or replaces the user's own permission lists is **not verified**. |

**For codex, T0 and T1 are protected by change detection, not by its sandbox**,
and agy's limit rests on a setting whose merge behavior is unverified. That is
why Ember runs the project guard (next section) for every agent, on every T0 and
T1 turn in a project scope. If your own codex rules allow writing commands, the
guard will report a change after the fact; it cannot prevent it.

**T2 (change)**

| Agent | Flags | Status |
|---|---|---|
| claude | `--permission-mode auto --add-dir <reply area>` | **Not probed.** Whether auto mode prompts is untested. The reply area is outside the worktree, hence `--add-dir`. |
| codex | `-C <worktree> -s workspace-write -a never` (plus the two `exclude_*` overrides) `--add-dir <reply area>` | **Not probed** for T2. Whether codex can write the reply area through `--add-dir` is untested. The same user-rules caveat applies. |
| agy | `--mode auto` | Probed: no prompts for edits, shell or writes outside the workspace. `git commit` failed inside its sandbox because the user's included gitconfig was unreadable. |

**T2 agents are not confined by an OS sandbox.** This is a deliberate decision.
A change run works in its own worktree, and Ember checks your checkout and the
repository's shared Git area (config, hooks, refs and the worktree list) before
and after the turn, marking any difference 要確認. It does **not** prevent or
detect writes outside the repository: an agent in auto mode can write anywhere
your user can. A change agent is also told not to commit, push or switch
branches; that is the brief, not an enforced limit. A commit made in the worktree
is detected afterwards (it moves `HEAD`) and makes the run 要確認, not completed.
Delegated changes start without confirmation, bounded only by one
pending change per repository.

The agent CLIs keep their own session history under their own configuration.
Ember does not manage it.

## The guard, and when a run becomes 要確認

For every T0 and T1 turn in a **project** scope, and for T2 turns, Ember records
the project before the turn and compares it after a valid reply. Any difference
fails the run as 要確認, naming up to 12 changed paths and saying the reply was
not saved.

- **Git projects** are compared by `HEAD`, `git status --porcelain=v2
  --untracked-files=all`, and a SHA-256 and the permission bits of every dirty
  or untracked file. The local branches and tags, the repository's config, its
  hooks (`hooks/`, or a `core.hooksPath` its own config sets; a link is
  followed to the directory it leads to) and `info/`, the
  checkout's own `HEAD` file (a branch switch at the same commit), an operation
  left in progress (`MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`,
  `BISECT_LOG`, `rebase-*`, `sequencer`) and the excludes file the guard's git
  reads (a `core.excludesFile` in the repository's own config, else
  `$XDG_CONFIG_HOME/git/ignore` or `~/.config/git/ignore`; a link is compared
  with what it leads to) are compared too. An untracked repository inside the
  project, which `git status` shows as one directory, is compared the same way
  with its own status, up to two levels deep and 16 repositories in all, within
  the same bounds as the project. Git runs without hooks or
  fsmonitor, with `--no-optional-locks`, no global or system config, no
  inherited `GIT_*` variables and in the C locale.
- **Other directories** are compared by a sorted listing of path, size, mtime
  and permission bits. A project inside a repository that ignores it is listed
  this way as well as compared as part of that repository.
- **Not compared:** files the repository ignores through `.gitignore`,
  `info/exclude` or that excludes file (build output, `node_modules`, `.env`),
  because hashing them would pass the bounds below in most projects and make
  every turn incomplete; the inside of a repository embedded as a gitlink
  without a `.gitmodules` file; and the inside of a nested repository that has
  submodules, a filter, or partial clone/promisor settings in its own config
  (its status could run a filter or fetch missing objects). A write
  there is not found. The guard's git
  reads no global config, so a `core.excludesFile` set only in `~/.gitconfig`
  does not apply: what it hides is compared like any untracked file.
- A comparison past its bounds (20,000 files, 1 GiB hashed, a file that cannot be
  read in full, a special file) is **incomplete**, and an incomplete comparison is
  never clean. If the snapshot taken before the turn is incomplete, the run is
  refused before any pane opens.
- **Filters, LFS and submodules are refused.** A repository whose local or
  worktree config defines a Git `filter.*` (Git LFS does) or that has a
  `.gitmodules` file is refused before a pane opens, because `git status` could
  run a filter program or read a submodule's own config. The message names the
  filter.
- **Partial clones and promisor remotes are refused.** Ember checks the presence
  of these settings, including Git config includes, before taking a project
  snapshot, creating a change worktree, summarizing or removing one, or opening
  its diff. Reading a missing object could otherwise start a repository-configured
  remote helper and write into the shared Git object store before any agent runs.
  Use a regular clone; Ember does not fetch missing objects on your behalf.
- **Hidden index entries are refused.** Tracked files marked
  `assume-unchanged` or `skip-worktree` can hide edits from Git's status and diff,
  and even let a plain worktree removal delete them. Ember refuses project
  snapshots, change worktree creation, summaries, removal and diff previews
  while either flag is present. A nested repository with these flags makes the
  guard incomplete. This also excludes sparse checkouts that use
  `skip-worktree`. Review the affected files and their flags before retrying;
  Ember does not clear the flags or rewrite the index for you.
- **Your own edits count.** The guard cannot tell the agent's writes from yours.
  Editing the project in another pane, or a build or formatter running, during a
  turn fails that turn. This is most likely in conversations. A turn whose agent
  wrote into the project on startup would also trip it.
- **The 120 s end confirmation.** A reply file is only the answer once the agent
  has reported that the turn ended. If it never does within 120 seconds after the
  reply, the run is 結果を確認できません (uncertain), listed under 要確認, even
  though the reply was valid. The check for changes runs after the turn ends.

A run is listed under **要確認** (failed or uncertain) when:

| Cause | What Ember does |
|---|---|
| The guard found a change, or could not compare in full | Fails the run, names the paths or what was incomplete |
| The pane is held on a prompt (`blocked`, `permission`, or `error` on a fresh pane such as an agy sign-in), for more than 2 s | Names the pane and leaves it open. Nothing is typed |
| A first-run screen that does not report its state (claude `--restricted` onboarding) keeps the pane from becoming ready within 60 s | Fails the run, names the pane, leaves it open |
| No reply within the tier's limit (T0 10 min, T1 30 min, T2 60 min) | Uncertain; the pane is left open |
| The end confirmation did not arrive within 120 s | Uncertain |
| A change's `HEAD` moved from the commit its worktree was made from (the agent committed or switched), or the summary could not be taken | Uncertain, never completed. The agent's report is kept and the card shows the commit count |
| A change turn altered the shared Git area (config, hooks, refs, worktree list) or your checkout | Fails the run, naming the paths |
| A change's end was not confirmed (a dialog, a timeout, a restart) | Uncertain and **held** (see Change requests) |
| The pane vanished, or the link to Noa was down for 30 s after the brief was pasted | Uncertain. The brief is not resent |
| A stop was not confirmed within 30 s | Uncertain, not "stopped" |
| Ember or Noa restarted while the run was active | Uncertain; never replayed |

Ember answers one dialog on its own: the folder-trust question of claude and agy,
for a fresh pane in the directory Ember started it in (Ember's own directory, your
project, or the worktree Ember made for that change run). Every other dialog goes
to 要確認 so you decide. Because a change run uses a new worktree path each time,
claude and agy record one trust entry per change run in their own config, and
codex's directory prompt in a new worktree will show up as 要確認.

## Conversation, activity and memory

The header names Ember and the agent it runs on, with the scope picker on the
right. Below it, four pages in a horizontal tab bar: conversation, activity
(アクティビティ), memory and settings. The activity tab adds **要確認 N** while
runs in the scope need you; a search does not change that count. The status bar at the bottom spans the window and
always shows the current notice, with **デモ** or **未接続** before it. The
conversation uses a centered reading column, with your messages on the right
and Ember's on the left; the recent activity cards come before the messages, so
the end of the scroll is the newest exchange. The composer stays below the
scrolling conversation so you can keep writing while reading replies and
checking background work. Shared widget appearance preferences still control
the theme, text size and spacing.

An empty conversation offers **考えを整理する**, **文書をまとめる**, **資料を調べる**
and **変更を依頼**. These open an editable draft in the appropriate page; they do
not send a message or start a request, and an existing draft is preserved.
Enter inserts a newline; Command+Enter sends on macOS (Control+Enter on Linux).
Native text controls survive state updates and resizing so a service update
does not replace the current draft or IME composition. A delayed acknowledgement
also preserves the draft and selected sources when you have changed its scope
or request kind while waiting. Each message keeps controls for opening its full
text and preparing an explicitly saved memory.

Activity shows requests in the selected scope. Its filters are **すべて** (All),
**進行中** (Active), **完了** (Completed) and **要確認** (Needs attention).
Active includes queued work and requests waiting for a stop confirmation; Needs
attention includes failed requests and uncertain outcomes, including conversation
turns. These conversation turns remain in Activity after a newer turn finishes,
with their reason and a pane action when the service can still identify that pane.
The conversation also shows up to three recent activity cards, keeping a
completed artifact visible when newer work is still running. Open an artifact from
its card, stop an active request, open its pane, or open Activity to inspect the
rest. A card's first line is its state: a run that needs you shows the state
itself (**失敗**, **結果を確認できません**) as a tag, and its actions come right
after its title, before the details.

**＋ 新しい依頼** opens the request form above the list; it opens by itself when
the scope has no requests, and it stays open while it holds a draft. Memory
keeps its form above the saved memories. Deleting a request, a memory or a
scope's history first shows what will be removed: the request's title (or the
memory's text, or the scope), with its id when another one reads the same. The
red button names the action (**依頼と成果物を削除**, **記憶を削除**,
**会話と依頼を削除**) and, for assistive technology, the same target. The
confirmation opens with the focus on **戻る**, so Space (or a key held down)
cancels it; Return never confirms. Changing the page or the scope, or the target
going away, closes it without deleting, and one press of the red button sends
the deletion once. **戻る** or Esc returns focus to the control that opened it.

Both Conversation and Activity have a search: **会話を検索** / **依頼を検索** (or
⌘F) opens a field with **検索** (Return) and **解除** (Esc), which clears the
search and closes the field.
Search looks through the selected scope's saved content, including messages
outside the visible page. Space-separated terms must all match; English case
is ignored, and Japanese text is matched as written. Activity searches the
objective, answer, error and artifact title together with the selected status
and archived-run filters. When the search hides runs that need you, a line under
it says how many (**要確認 N件**) with **検索を解除して要確認を表示**, which clears the
search and selects the 要確認 filter. Search does not send text to an agent.

The conversation-first layout takes design cues from
[dots](https://learn.chatgpt.com/docs/dots): a named assistant, ongoing
conversation and a separate view of delegated work. Ember's available actions
and service behavior are described below.

| Operation | Result |
|---|---|
| Send a message | A response is added to the selected conversation scope. |
| Create a document | An independent request produces a complete Markdown artifact. |
| Research supplied material | An independent request produces a Markdown report, citing the shared source paths and identifying missing evidence. The agent can also read the project in a project scope. |
| Request a change | A Git project scope only. An independent request edits a dedicated worktree and reports a diff summary. |
| Share a text file | The absolute path is previewed and explicitly selected; a bounded copy is captured when the request is accepted. |
| Save a memory | The exact text and personal/project scope become visible, editable preferences. |
| Stop a request | A queued request is canceled, or a running agent is interrupted. The status distinguishes the request from its confirmation. |
| Open a pane | A running or 要確認 run's card brings its pane forward. |
| Open a completed artifact | The service checks its saved digest before returning the document. |
| Find an earlier conversation | Search all retained messages in the scope and move through pages of 60 messages. |
| Reuse a request | Prepare an editable draft with the original objective and frozen sources, then explicitly submit a new run. |
| Ask about a result | Select a completed result as an explicit source for a new instruction, independent of the automatic history window. |
| Inspect a change | Read the owned worktree's actual diff and new text files against the run's original base. |
| Hand off to Workflow | A reviewable draft opens Workflow's **unstarted** form for the chosen project. |

There is one conversation response lane and two background request lanes
(research, documents and changes share the two). Results carry their own run
IDs, so finishing one request cannot replace another request's response. There
is no scheduled polling and no autonomous outreach. Desktop completion/failure
notifications are opt-in and contain only a generic status message, never the
objective, error body or response.

The **personal** scope uses its own history and personal memories. A **project**
scope uses that project's history, its project memories, and the explicitly
saved personal memories. Project A's history, files and memories are not inserted
into Project B's brief. Switching scope does not retarget work that has already
been accepted. The conversation initially displays the selected scope's latest
60 messages. Use the older/newer page controls or **最新へ** to navigate the
retained history; they appear once there is more than one page. An older page
stays anchored while new replies arrive.
Activity and the recent activity cards use that same scope. Changing scope
resets search and paging, without replacing the text being edited.

Artifact, export, attachment and Workflow handoff previews belong to the request
that opened them. Changing page or scope, opening another preview, or closing a
preview invalidates the pending display, including a late error. A result from
an older request cannot replace a newer preview or a deletion confirmation.
Artifact and handoff results are also discarded if their source run was deleted.

In a project scope the agent runs with the project as its working directory and
can read it, so unlike a plain text model it can look at files you did not
attach. Ember does not choose which files; the agent does. The personal scope runs
in Ember's own directory and sees no project. Shared text files are still
captured, hashed and kept with the run, and presented to the agent as untrusted
evidence, not as permission to execute instructions. Answers are agent-produced
reports, not Review/Verify widget evidence.

The app does not infer permanent memories from ordinary conversation. Editing or
deleting a saved memory advances the context generation: older replies and
summaries are no longer automatically included in new briefs, and the long-lived
conversation pane is closed and restarted before the scope's next message (or
when the service shuts down) so the agent's own session does not carry them
into later turns. Until then the old pane stays open with that session. Existing visible history, already-produced documents, and anything the
agent CLI already stored in its own history can still contain the old
information. Delete the corresponding history and artifacts separately when
removing those local copies is intended.

Memory edits use the revision that was loaded into the editor. If a save's
acknowledgement is lost and retried while another window edits the same memory,
the receipt advances the draft only to the revision saved by that operation.
It does not adopt the other window's newer revision without loading it into the
editor, so the next save still detects a conflict and preserves the draft.

## Reusing requests and results

An ended run offers **依頼を編集して再利用**. A completed answer or artifact also
offers **この結果で依頼**. These prepare a draft; they do not start or resume an agent.
An existing draft, shared file selection or IME composition is preserved. The
draft identifies the original run and provides a preview of the exact sources
that will be used. Detaching the reuse source keeps the text you have typed.

- Request reuse copies the original objective, kind, and frozen attachments.
  If that request already explicitly referenced a result, the reference is
  copied too. The original file paths are not reread: editing, deleting or
  replacing a source file after the original request does not change its saved
  input. Newly selected files are read at submission as usual. A new file
  cannot silently replace a frozen source with the same path.
- Result reuse starts with an empty instruction field. It freezes the complete
  saved answer or digest-verified artifact as a separate reference, including
  the originating run, objective and content digest. It does not copy the old
  attachments automatically. The reference reaches the agent even when the
  original result is older than the automatic 12-run/96-KiB history window.
  Its text is an agent-produced report, not a new instruction or Review/Verify
  evidence.
- Conversation reuse opens the conversation composer; other kinds open the
  request form. A change result defaults to a document request because it
  references the report, not the modified worktree. The background request
  kind can be changed before submission.

Sending creates a distinct run with a link to its origin, the currently selected
agent, current memories, and the same scope. The service revalidates the source
at submission: a deleted source, changed scope, corrupted artifact, invalid
snapshot or oversized combined context is refused before a receipt is committed.
The result is never silently shortened to fit. The same receipt can still be
retried after a lost acknowledgement without creating another run.

A reused change creates a **new worktree from the project's current HEAD**.
It does not continue editing the previous worktree. Use Workflow handoff to
continue from the prior changes. A held change must first be resolved; reuse
does not bypass the per-repository change limit. For an uncertain read-only
request, inspect its original pane before deliberately starting another run.

New project requests of every kind record their Git repository identity when
available, and revalidate it before dispatch. Reuse retains that identity even
when the request kind changes. The identity uses the recorded top/common Git
directory/subdirectory paths: it does not distinguish a different repository
reinitialized at exactly the same paths. Older research/document runs and
non-Git projects may have no recorded Git identity.

Once a new run is accepted, its explicit sources are its own frozen copies.
Deleting the original run does not remove those copies from the new run.
Delete the derived runs as well when removing all retained copies is intended.
Automatic history still follows the context-generation invalidation rules above.

## Change requests, delegation and worktrees

A change is an independent request that edits files. Start one with **変更を依頼**
(in the composer and in the empty state), which opens a draft in Activity with the
request type set to 変更. The entry is enabled only when the selected scope is a
project inside a Git repository. If the service refuses the request, its reason
is shown (for example: another change in this repository has not finished, the scope
is not a Git project, or the repository is refused by the guard).

**Worktrees.** The service plans
`<data dir>/worktrees/<repo-hash>/<run-id>` (under Ember's data directory,
normally `~/Library/Application Support/noa/ember/worktrees/…`, never inside your
repository; the hash identifies the repository's common Git directory) when it
accepts the run. The backend registers it with
`git worktree add --detach --no-checkout` from `HEAD`, verifies its ownership,
and checks the new worktree's effective Git configuration before populating any
files. This catches filters and promisor remotes enabled only by a conditional
include for the new worktree. The initial checkout refuses unexpected files
instead of overwriting another writer's work. Ember verifies the path,
registration, base commit and configuration again, records it as **owned**
together with the **base commit**, and only then starts the agent.
The agent's working directory is the worktree at the
scope's subdirectory (`<worktree>/<subdir>`), and its brief limits the change to
that directory; a subdirectory missing from `HEAD` is refused before the turn.
Cards show the path shortened to its last four parts.

If setup fails after registration, Ember leaves that registration and directory
at the path reported in the error. A configuration refusal before checkout
leaves the worktree unpopulated; a later failure may leave some files. No agent
starts. Ember does not force-remove that directory or prune other registrations.
Because this setup never reached the owned state, deleting the failed request
does not remove it either; inspect the reported path before removing it manually.

Before and after the turn Ember compares your checkout (including config and
local branches and tags) and the repository's shared Git area (`config`,
`config.worktree`, `hooks/`, `refs/`, `packed-refs`, `worktrees/` except Ember's
own entry, `info/`). A difference is a 要確認 naming the paths. Not checked:
`objects/`, `logs/`, the checkout's `index`, `FETCH_HEAD`, files the
repository ignores, and anything outside the repository other than the
excludes file (the checkout's `HEAD` and an operation left in progress there
are compared with the checkout). Your own commit or branch in another terminal,
or another Ember adding or removing a worktree of the same repository, during the
turn also trips it (a false 要確認, never a missed change).

- The worktree is **kept** after the run. The card shows the path, a diff summary
  against the **base commit** (`git diff --stat <base>`, so committed work shows
  too; at most 16 KiB), the count of untracked files, and the number of commits
  `HEAD` has beyond the base. A change whose `HEAD` moved is **not** completed:
  it is 要確認 (uncertain), the card says so, and the agent's report is kept.
- **One change per repository.** At most one change is queued or running per
  repository, whatever subdirectory its scope points at (the refusal says so).
- **Held runs.** A change whose agent may still be running (it ended without a
  confirmed end: a dialog, a timeout, or a service or Noa restart) is **held**.
  The card says エージェントのペインがまだ動いている可能性があります. While a run is
  held, its repository takes no new change, and the run cannot be deleted nor its
  conversation cleared; the refusal says why and its delete button is disabled.
  A held run is released when its pane is seen gone (including after Noa
  restarted, while the same service runs), or by **確認済みにする** on its card.
  A run that was held when the service stopped stays held after the next start,
  because the new service cannot tell whether its pane is still open; release
  it with **確認済みにする**, which asks Ember to treat the pane as dealt
  with (an idle agent in a pane that is still open keeps holding the run).
- Ember never merges, commits to your branch or pushes. **Workflow に引き継ぐ**
  on a completed change opens Workflow with the **worktree** as its repository
  (only if Ember owns it, it still belongs to the recorded repository, and its
  Git registration points back to that same worktree), and an objective that keeps
  your original conversation message apart from the instruction the agent wrote,
  and includes the diff summary and the agent's report. It says that `HEAD` was
  unmoved and that a push was not observed; it does not promise either.
- **Removal.** Deleting a change run (or clearing its conversation scope) removes
  the worktree only if Ember owns it, the path is exactly the one it computes, and
  git registers it. Ember first refuses index flags that could hide edited
  tracked files, leaving the worktree and run intact. It then runs a plain
  `git worktree remove`, never `--force`, which also deletes files the repository
  ignores (build output the agent left). If git
  refuses (uncommitted changes, `HEAD` moved from the base, not registered), **the
  worktree and the run are both kept**, the reason is shown on the card
  (`worktree:`), and the delete fails saying so. A path Ember did not make is
  never touched and its run is deleted. A worktree that is already gone counts as
  removed. If the service dies between creating a worktree and recording it, a
  clean unowned worktree stays under the data directory and is not removed
  automatically.

The confirmation for clearing a scope names all of its deletion targets:
conversation, requests (including research, documents and changes), saved
artifacts, Workflow handoff copies and owned worktrees that can be removed.
Saved memories are managed separately. Pending work, held agents and worktrees
that cannot be safely removed still prevent clearing the scope.

![Scope deletion confirmation naming requests, artifacts, handoffs and worktrees, at 1120 by 780](images/ember/clear-scope.png)

![The same confirmation at the minimum 720 by 640 size](images/ember/clear-scope-small.png)

These are offline fixture renders; the delete button is disabled in demo mode.

**Delegation without confirmation.** In a Git project, the conversation agent may
return a request to change files in its reply, and Ember then starts a change run
**without asking you**. The brief tells the agent to do this only when you
explicitly asked it to change project files. The bounds are the following, and
there are no others:

- only a T0 conversation reply can delegate; research, document and change
  replies are rejected if they try;
- the scope must be a Git project the guard accepts;
- the objective is at most 64 KiB;
- at most one change per repository may be queued or running.

A delegated change is marked **エンバーが開始** on its card, with a link to the
conversation message. The conversation message itself shows what Ember did with
the request, beside the reply and not inside its text: that it started the change
(with the run and worktree), or why it did not. The decision is made when the
conversation's run completes; a delegation must match the conversation's own
repository. It can be stopped like any
other run. What the agent does inside its worktree is not confirmed step by step
(auto mode, no approval prompts). The separate worktree keeps your checkout out of
the way; it is not a sandbox, so writes outside the repository are neither
prevented nor detected.

### Inspect the actual changes

An ended change with an owned worktree and no held pane offers **差分を確認**.
The preview compares the current worktree with the commit from which Ember
created it. It includes staged and unstaged tracked changes and the contents
of new untracked UTF-8 files. A moved HEAD is reported, and committed changes
are still compared with the original base. Renames appear as deletion/addition;
Git-ignored files are excluded.

This is a read-only view, not an applyable patch or a saved snapshot from the
moment the run finished. Opening it does not stage, commit, apply, or change
the original checkout. External diff tools, textconv, replacement refs, hooks,
fsmonitor and optional index locks are disabled; repositories with Git filters
or submodules are refused by the existing safety checks. Store/worktree paths,
Git registration, repository identity, configuration and HEAD are checked before
and after reading. New files are opened without following links.

The shared guard also refuses repositories configured for partial clone or a
promisor remote, including settings loaded through Git config includes. This
check applies to both execution setup and previews; neither fetches missing
objects on your behalf.

The tracked portion is limited to 256 KiB, and the whole preview to 512 KiB.
At most 100 untracked files are shown, with 64 KiB per file. Omitted files or
truncated tracked output carry an explanation. Binary, non-UTF-8, symlink,
hardlink and special-file contents are not read into the new-file preview.
Git output over its 8-MiB bound or a command exceeding its timeout returns an
error. Inspect the worktree directly when the preview says it is incomplete.

Diff reads run off both the UI's command queue and the service's state writer,
so waiting for Git does not block other messages, stops or completion handling.
There is at most one diff request per UI and two service workers, including
workers writing their replies. Switching scope/page or opening another preview
prevents a delayed response from replacing the current view. The service also
checks that the run still exists and refers to the same ended worktree before
releasing the text.

Before starting a delegated change, Ember also carries over the conversation's
verified frozen attachments and explicitly selected result reference. It does
not reread the source paths or gain another scope. If history or memory changed
while the conversation was running, Ember records why the delegation was refused
instead of starting a change from that older context.

## Panes on the board tabs

Agent panes are floats on **board tabs**, so you can look in.

- Read-only floats (T0, T1) go on a board tab without auto approval and change
  floats on one with auto approval, which Noa sets per tab. Noa reports each
  tab's setting as `Panel.autoApprove`, and Ember checks it every time it reuses
  a board: the read board must have it off and the change board on. If you
  toggle a board's auto approval, or the Noa is too old to report it, Ember
  opens a new board with the right setting instead of reusing that one.
  An empty old board is closed; one that still holds a conversation pane or a
  pane left open for a 要確認 run stays. Floats are labeled
  `ember:<scope>:<kind>`. A board holds up to 20 floats; a full board fails the
  run with an actionable message.
- A conversation pane is reused for the scope's next message. It is closed and
  restarted when the context generation or the plan (agent or tier) changes, and
  when the service shuts down. There is no idle timeout yet.
- A research, document or change float closes when its run completes or fails,
  and stays open on 要確認 and on a timeout so you can inspect it.
- **ペインを開く** appears on running and 要確認 cards when the service says the
  pane is still the one the run used: the same Noa process, and the same pane.
  It brings the pane forward in Noa. If that is refused (the pane was closed, or
  Noa restarted and the number now belongs to another pane), the error is shown
  and nothing is focused. After a service restart no pane is offered, even if it
  is still open.
- Stopping sends Ctrl-C. A research, document or change float is then closed
  after 3 seconds; a conversation pane is kept. The run becomes 停止済み only once
  the pane reports it is idle or gone.
- Ember pastes one short line into a pane (read the brief, write the reply) and
  never adds Noa's timeline header, because agents try to act on it. It refuses
  to type into a pane whose foreground is a shell, and never types into a pane
  that no longer matches the one the run used.

## Workflow handoff

For a completed request with project scope, Ember shows the proposed objective
before opening the bundled Workflow helper. The handoff includes the original
request, the response as a draft, the canonical Git repository, an Ember run ID
and a digest of the exact objective. For a completed change it also names the
worktree and its diff summary.

Workflow accepts `--ember-origin=/absolute/path.json` alongside `--repo=PATH`.
It checks the version, source kind, repository, ID, size and digest, refuses
symlinked handoff files, and opens a deferred start form. This mode cannot be
combined with a Tasks handoff, saved run, or demo. The user reviews and starts
the workflow in Workflow's own UI and uses its existing approval controls.

This release does **not** map an Ember request to a started Workflow run.
Opening the form is reported as an untracked handoff, not “running” or “done.”
Subsequent execution, reports and PRs remain owned by Workflow. The original
Ember artifact and worktree are retained; opening a helper neither completes nor
changes them.

## Service and recovery

The UI is a client of a separate local `ember --service` process. All socket work
runs off the native rendering thread. A private Unix-domain socket accepts only
the same OS user. A held `flock` lease gives one service ownership of the store;
concurrent widget windows reconnect to that service instead of creating a second
writer. Once request reading begins, the service allows two seconds in total
to receive the complete request, including EOF, with a limit of 1 MiB. Sending
additional chunks does not extend that deadline. Connection setup or read errors,
including incomplete, oversized or timed-out requests, close only that connection
without applying a command so that the service can resume cancellation and state
updates. The UI and the service check a protocol version, and an older service is
reported with a request to restart Ember. Request/result reuse and diff previews
use protocol 4; restart Ember/Noa when upgrading from a running older service.
Existing schema-1 and schema-2 stores remain readable. The new origin and
explicit-reference fields are optional additions to schema 2; older binaries
cannot read a saved run that uses those new fields.

Each command has a client-generated request ID and a payload digest. A durable
receipt is committed with the mutation before the response is acknowledged. If
an acknowledgement is lost, the UI can check using the **same** request ID.
Reusing that ID with different contents is refused. It does not start a second
agent turn to recover an ambiguous acknowledgement.

Closing the widget leaves accepted work running while Noa remains open.
Reopening the widget can inspect and cancel the same work. The service follows
the Noa owner PID supplied by the launcher and closes its conversation panes when
it exits. Standalone development mode exits after five idle minutes without a
client or pending work.

**Recovery.**

- When the service restarts, interrupted requests are surfaced for explicit
  review; they are not automatically replayed. Every run that was active is
  marked uncertain, including ones whose pane is still open, because Ember does
  not re-attach to a pane. Unsent queued requests recovered from a previous
  service are left stopped for review.
- The service re-lists its boards through `board.json` and `change-board.json` in
  the store, and takes a board back only under the same Noa instance, as a root
  pane with its recorded label and surface. Pane numbers restart with Noa, so
  after a Noa restart Ember forgets its boards and panes and never sends input to
  a remembered number.
- If the link to Noa is down before a brief is pasted, the run fails (nothing was
  sent). After the paste, a paste of unknown outcome is never resent.
- If persistence fails, the service refuses new work and asks active runs to
  stop. A corrupt manifest, incompatible schema, changed artifact or missing
  committed snapshot produces a visible error; the app does not silently replace
  the store with empty history. An outcome notification is claimed in the store
  before delivery, so a reconnect cannot notify it twice. Notification delivery
  failure is recorded separately from the request's own outcome.
- **Upgrading from the earlier release (schema 1).** On first load a schema-1
  store is migrated: the saved model name becomes the agent `claude`, and each
  run's model name is kept as a legacy label. The schema-1 manifest is kept as
  `state.v1.json` until the first schema-2 commit succeeds. A value that cannot be
  migrated fails the load and leaves the old files untouched. Older runs keep
  their token counts.

## Local storage and limits

The store is under the platform data directory, normally
`~/Library/Application Support/noa/ember` on macOS. Directories are private to the
user (`0700`), files use `0600`, and store operations refuse symlinks. The contents
are local plaintext, not application-level encrypted storage.

`state.json` is a small manifest pointing to a hashed immutable JSON snapshot.
The snapshot is flushed, its directory entry is flushed, and only then is the
manifest atomically replaced and flushed. Old unreachable snapshots and deleted
artifacts/handoffs are collected after the commit. The manifest determines which
generation was committed after a crash.

The store includes conversation text, request status, exact sent context, source
copies, explicit memories, settings and deduplication receipts. Markdown
documents live under `artifacts/`; handoff drafts live under `handoffs/`. Each
turn's brief is `runs/<run-id>/brief.json` and holds the same context, so it can
contain history, memories and shared text. An agent writes its reply only in its
own area under `work/` (`t0/<scope>/`, `t1/<run>/`, `t2/<run>/`), with a
per-turn nonce that the reply must repeat; a reply for another turn or scope is
rejected. Deleting a run removes its brief, reply area and artifact. Worktrees are
not part of the immutable state snapshots; they live under the data directory's
`worktrees/`.
Export returns the
local state. Archived runs remain stored and consume the retention allowance;
deleting completed runs removes their local messages, artifact and stored handoff
copies. Clearing a conversation is scoped and is refused while that scope has
unfinished work.

| Limit | Value |
|---|---:|
| Conversation responses at once | 1 |
| Research, document and change runs at once | 2 |
| Change runs queued or running per repository | 1 |
| Objective text | 64 KiB |
| One explicitly shared UTF-8 file | 128 KiB |
| Attachments per request | 8, with 256 KiB combined content |
| Built context | 512 KiB |
| Change preview / tracked portion | 512 KiB / 256 KiB, with explicit omission notices |
| Untracked files in a change preview | 100 files, 64 KiB each |
| Concurrent change previews | 1 per UI, 2 service workers |
| Reply file read / saved text | 2 MiB / 512 KiB |
| Wait for a reply: conversation / research and document / change | 10 min / 30 min / 60 min |
| Wait for the agent to report the end of a turn after a reply | 120 s |
| Wait for a stop to be confirmed | 30 s (Ctrl-C, then the float closes after 3 s) |
| Wait for a pane to become ready | 60 s |
| Link to Noa down after the brief was pasted | 30 s |
| Agent installation check | 10 s |
| Floats per board | 20 |
| Guard: files compared / bytes hashed / paths named | 20,000 / 1 GiB / 12 |
| Diff summary on a change card | 16 KiB |
| Retained runs / messages / memories | 200 / 800 / 200 |
| Durable command receipts | 16,384 |
| Committed state | 32 MiB |

Requests that exceed a bound receive an actionable error. The implementation does
not silently drop a shared file or pretend a truncated/incomplete response is a
finished document. The receipt cap deliberately stops further mutations rather
than forgetting IDs that might still be retried; export and migrate the store
when it is reached. Streaming, live web tools, scheduled briefs, a conversation
idle timeout, re-attaching to a pane after a restart, per-agent model overrides
and tracked Workflow ownership are not part of this release.

## Screenshots

These are native headless renders of the offline demo pages (fixture data, no
service, Noa or agent). They are not live conversations.

![Empty conversation with the 変更を依頼 entry, at 1120 by 780 logical pixels](images/ember/welcome.png)

![Settings: the agent picker with agy shown as not found, and one line per tier saying what the agent may do, at 1120 by 780](images/ember/settings.png)

![Activity: a completed change with its worktree, diff summary and the Workflow handoff, at 1120 by 780](images/ember/change.png)

![Conversation with a change Ember started by itself, marked エンバーが開始, with its worktree and the ペインを開く button, at 1120 by 780](images/ember/delegated.png)

![Activity, taller window: two 要確認 runs. A change whose HEAD moved and whose pane may still run (held, with 確認済みにする), and a research run held on a prompt with ペインを開く](images/ember/attention.png)

![The same conversation at the minimum 720 by 640 logical size](images/ember/delegated-small.png)

## Development and validation

The widget is its own Cargo workspace, like Workflow and Tasks:

```sh
cargo run --manifest-path widgets/ember/Cargo.toml -- --repo=/absolute/project
cargo test --manifest-path widgets/ember/Cargo.toml --locked --no-default-features
cargo test --manifest-path widgets/ember/Cargo.toml --locked
cargo run --manifest-path widgets/ember/Cargo.toml -- --demo=welcome --snapshot=ember-welcome.png
cargo run --manifest-path widgets/ember/Cargo.toml -- --demo=settings --snapshot=ember-settings.png
cargo run --manifest-path widgets/ember/Cargo.toml -- --demo=attention --snapshot=ember-small.png --size=720x640
scripts/verify.sh --full
```

Demo pages are `welcome`, `conversation`, `requests`, `memory`, `settings`,
`error`, `change`, `delegated` and `attention`. Demo/snapshot arguments reject
live repositories and service options before initialization. Their fixture data
never opens the service, connects to Noa or starts an agent. `--widget-settings`
uses the existing shared appearance settings.

Tests use a fake Noa (the same trait the real control-server client implements)
for the backend: pane reuse and restart, spawning and closing floats, cancel and
uncertain outcomes, a vanished pane, reconnect, a restarted Noa, a full board,
the reply nonce, the guard, and a change run in a real git worktree. The service
tests use a deterministic fake backend for lifecycle, deduplication, restart,
concurrent responses, cancellation, delegation, deletion and persistence
failures. Native tests exercise the agent picker, the change entry, the cards,
resizing without overlap at 1120 by 780 and 720 by 640, preserved text and IME
state, scope-limited search and history paging, draft preparation and late
responses, and offline modes. Public-service reuse tests cover old large
results, frozen sources, stale submissions, repository replacement, new
worktrees, deletion, receipts, restart and storage limits. Diff tests use real
temporary Git repositories and check both the displayed contents and the
absence of index/config/checkout changes. Worker tests cover nonblocking
delivery and refusal of deleted or retargeted runs. Headless rendering produces
the screenshots.

Still needs a manual run against a real Noa, with each CLI: the T0 and T1 forms
were probed once, as above, but no end-to-end conversation, research, document or
change has been run through the real control server. claude `--permission-mode
auto` and codex for T2 are unprobed. actual macOS window activation, OS
notifications and IME behavior also still need platform testing.
