# Agent skills

`skills/` holds agent skills that teach Claude Code, Codex and agy how to use
Noa: orchestrate worker panes, run a goal unattended, drive Workflow, work with
repository tasks, open or build repository widgets, and do from the shell what
the Tasks, Review, Verify, Competition, Discussion, Repo Browser, Web Preview,
Mobile Preview, Agent Usage and Scaffold widgets do. Each skill is a
directory with a `SKILL.md`, whose `description` tells the agent when to load
it, and the reference files it reads on demand.

## Installing

The skills are built into the Noa executable. Install them, and run `update`
after each Noa upgrade:

```sh
noa() { /Applications/Noa.app/Contents/MacOS/Noa "$@"; }   # in a Noa pane: "$NOA_BIN" "$@"
noa +skills install                 # every agent found on this machine
noa +skills update                  # bring installed copies to this Noa's version
noa +skills status                  # what is installed, outdated or edited
noa +skills uninstall
```

| Agent | Skills directory |
|---|---|
| Claude Code | `~/.claude/skills` |
| Codex | `~/.codex/skills` |
| agy | `~/.gemini/antigravity-cli/skills` |

`--agent NAME` and `--dir DIR` select the targets; `noa +skills --help` lists
every option and what is left alone. If an agent session that was already
running does not list a new skill, start a new session.

### From a checkout

To develop the skills, link them to a checkout instead, so edits and `git pull`
take effect at once:

```sh
scripts/install-agent-skill.sh                 # same --agent and --dir options
scripts/install-agent-skill.sh --uninstall     # remove the links
```

Each installer leaves the other's skills alone: to switch, uninstall with the
one that installed them, then install with the other.

### Setting up Noa for the skills

Most skills drive Noa through `Noa +ctl`, which needs the control server. It
is off by default; add this to `~/.config/noa/config`:

```conf
server-enable = true
server-scopes = read,control,input
```

Run the agent inside a Noa pane: Noa sets `NOA_BIN` there, and the skills that
need a live Noa stop outside one. codex and agy run their shells in a sandbox
that blocks `+ctl`, so they ask you to approve running it outside.

## The skills

In Claude Code, type `/<name>` to load a skill directly; every agent also
loads one on its own when a request matches its description (Japanese phrasings
are listed there too, e.g. 並列で or タスクに積んで).

The helper scripts need bash and [jq](https://jqlang.org) 1.6 or later.

| Skill | What it does | Needs |
|---|---|---|
| `noa-orchestration` | Delegates work to worker panes running Claude Code, Codex, agy or a plain command, each on a model tier sized to its task, optionally in its own git worktree, and checks their reports. The workers appear on the board, most urgent first | A Noa pane with the control server |
| `noa-factory` | Runs a goal to completion as a design → implement → review → verify loop, delegating every step to [Workflow](WORKFLOW.md) runs driven by `workflow-control` and merging only what passes. Can run unattended | `workflow-control` ([BOT.md](BOT.md)), Noa's server, a signed-in agent CLI, and `noa-workflow` installed |
| `noa-workflow` | Starts and follows a [Workflow](WORKFLOW.md) run (plan → implement → review → verify → approval → draft PR) through the headless `workflow-control` CLI. Acting as the bot, it approves the draft-PR gate and answers agent waits itself | `workflow-control` ([BOT.md](BOT.md)), Noa's server, a signed-in agent CLI and an authenticated `gh` |
| `noa-tasks` | Lists, creates, edits, closes, reopens and runs a repository's tasks: local tasks in `.noa/tasks/*.md` together with its GitHub issues, as the Tasks widget shows them ([TASKS.md](TASKS.md)). Starts an agent on a task in its own worktree as the widget's 実行 does, hands a task to Workflow, drives `tasks-intake`, and breaks a goal into tasks. GitHub is read only | `gh` for issues; `python3` for `start`, `handoff` and `props`; a Noa pane for `start` |
| `noa-review` | Runs a multi-agent code review as the Review widget does: reviewer workers with lenses, a lead that consolidates rounds into a verdict and `report.md`, re-review of earlier findings, and a fix request | A Noa pane with the control server |
| `noa-verify` | Verifies a change against acceptance criteria as the Verify widget does: a judge drafts criteria, verifier workers collect evidence in their own worktrees, the judge rules under the evidence standard, and a fix request follows failures | A Noa pane with the control server; `web-preview-control` for criteria about web pages |
| `noa-competition` | Runs a multi-round competition as the Competition widget does: contestants build the same deliverable, 1–3 judges score each round, a panel combines scores, and the winner can be adopted | A Noa pane with the control server; the `competition` helper for snapshot checks; `web-preview-control` for live page checks |
| `noa-discussion` | Runs a moderated discussion as the Discussion widget does: panelists answer the moderator round by round, issues, stances, minutes and debates are tracked, and the conclusion can be implemented or saved as tasks | A Noa pane with the control server |
| `noa-repo-browser` | Shows worktrees, changed files, diffs, commits not in the base, files edited in two worktrees at once and predicted merge conflicts as the Repo Browser does, and quotes lines into a prompt for a worker | `git` (2.38 or later for conflicts); a Noa pane only to send the quote |
| `noa-web-preview` | Opens a page on the Web Preview's live session, looks at it and lists what can be operated, clicks, types and presses keys in it and waits for what follows, uploads files to it, takes plain and annotated screenshots and videos and before/after comparisons, reads its console, failed requests, the bodies of their answers and elements, looks at it over a slow or missing connection, in dark or light colours and with reduced motion, repeats the steps a person or it took and compares the failures, and works through the annotations a person left on it: waits for them, asks, offers proposals that the person tries and adjusts on the live page, and reports each one with a picture for the person to accept or send back, and puts what it noticed itself on the page for the person to decide, treating everything from the page as untrusted | `web-preview-control` (macOS, in `Noa.app` or a build); Chrome, Chromium, Edge or Brave; no server |
| `noa-mobile-preview` | Boots an iOS simulator or Android emulator, installs and launches an app on it, looks at its screen and elements, taps, swipes and types, waits for what follows, reads its log and what it printed, and works through the annotations sent from the Mobile Preview | `mobile-preview-control`; Xcode for iOS, the Android SDK for Android; no server |
| `noa-agent-usage` | Reports agent usage (tokens, cost, sessions, turns, tools, skills) per agent, model and project with the change against the previous period, and the last recorded rate-limit windows, as the Agent Usage widget does | The `agent-usage` helper; no server |
| `noa-scaffold` | Checks a repository's six setup areas, registers assets and records lifecycle decisions in `dev/scaffold/registry.json`, runs the widget-registration checker, and creates a setup task, as the Scaffold widget does | `python3`; no server |
| `noa-widgets` | Opens, updates and closes [repository widgets](REPOSITORY_WIDGETS.md) and handles their button events through `Noa +ctl widget` | The control server for live widgets; schema, validate and preview work offline |
| `noa-widget-creator` | Creates or edits a repository widget's `widget.json`, data schema, fixtures and action docs, then validates and previews it offline | A `Noa` executable; no server |

`noa-orchestration` and `noa-factory` are described further in
[AGENT_WORKFLOW.md](AGENT_WORKFLOW.md#orchestrating-worker-panes).
