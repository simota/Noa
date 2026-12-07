# Noa Positioning: The Terminal for Running Coding Agents in Parallel

> Status: revised 2026-12-07, replacing "The Fastest Terminal" (ratified in
> #23, 2026-07-17). Source of truth for what Noa leads with, what it claims,
> and how the performance figures it cites are measured. Benchmarks live in
> `bench/` (see `bench/METHODOLOGY.md`).

## One-line definition

**Noa is the terminal for developers who run several coding agents at once:
run a dozen of them, and merge only what's verified.**

## Who it is for

Individual developers who already use Claude Code, Codex or agy and run
several of them in parallel, on macOS or Linux, and want to keep their own
terminal while they do it.

## What Noa leads with

Every claim below is backed by the document it names.

| Claim | Backing |
|---|---|
| An agent or script spawns up to 20 workers per orchestrator, optionally each in its own git worktree | `docs/AGENT_WORKFLOW.md` |
| The board puts the workers waiting on a person (an approval or a question) above the work under way | `docs/AGENT_WORKFLOW.md` |
| Workflow takes a change through plan, implementation, review and verification by separate agents, a person's approval and a draft PR; agents cannot complete the approval | `docs/WORKFLOW.md` |
| Claude Code, Codex and agy mix in one run, each on a model tier sized to its task | `docs/AGENT_WORKFLOW.md`, `docs/WORKFLOW.md` |
| The agents run on the user's own CLIs and accounts; Noa sends no prompts to a model provider itself | `docs/EMBER.md`, `docs/WORKFLOW.md` |
| Underneath is a full, fast terminal on macOS and Linux | Performance below, `docs/FEATURES.md` |

Ghostty configuration import and VT compatibility stay documented in the
README and `docs/FEATURES.md`, but they are not part of the lead.

## What Noa does not claim

- That it is the only tool that reviews agents' changes before a merge.
  Conductor, for one, has a diff review and merge flow. Noa's claim is the
  separate reviewing and verifying agents, the recorded evidence and the
  approval bound to the exact target.
- That running agents in parallel git worktrees is unique. It is common now
  (see below).
- That Noa is the fastest terminal overall. The speed figures are supporting
  proof that the terminal underneath holds up, scoped to the axes below.

## Landscape (December 2026)

Checked against public pages and reviews at the time of writing; re-check
before quoting any of it.

| Tool | Shape | Overlap with Noa | Where Noa differs |
|---|---|---|---|
| cmux | Terminal built on libghostty: vertical tabs, agent notifications, socket API | Agent-aware terminal driven by a CLI | Official builds are macOS-only (Linux only through a community port); no review/verify/approval cycle |
| Conductor | Chat-first Mac app, a worktree per agent, diff review and merge | Parallel agents in worktrees, review before merge | Mac-only; an app, not your terminal |
| Warp | AI-native terminal ("agentic development environment") | Agents in the terminal | Noa calls no model itself and stays agent-agnostic |
| Claude Code Desktop, Codex app | Vendor apps with parallel sessions in worktrees | Parallel sessions | One vendor each; Noa mixes claude, codex and agy |

## Performance: the supporting proof

"Fast" means sustained output throughput and bulk scroll, with no
wide-character (CJK) penalty. Every number is reproducible with
`bench/run_all.sh`; results are machine-scoped.

| Axis | Measurement | Source |
|---|---|---|
| render.throughput (plain/ansi/cjk) | 220–233 MB/s; CJK fastest at 233 MB/s | 2026-07-17, 5-run median |
| scroll proxy | 54 ms | 2026-07-17, 5-run median |
| cmd.overhead (zsh) | 1336 µs | 2026-07-17, 5-run median |
| input latency, DSR round-trip proxy | median 25 µs, p95 63 µs, p99 152 µs | 2026-07-29, Apple M1 Pro, 10 launches × 1000 samples (README, Performance) |

The input-latency figure of 1.2–1.3 ms cited here before does not match
the harness's measured 25 µs median and is withdrawn. The 52 MB settled idle RSS
figure from 2026-07-17 predates the current release and is not cited until
idle memory is measured again.

Noa buys throughput with parallelism: parse and render scale across cores
under load. This is a deliberate desktop-first choice.

## Guardrails (what keeps the performance claim honest)

A headline metric may never be bought by regressing elsewhere. Tracked on
every perf PR via `bench/run_all.sh`:

- input latency under load: keep tightening toward the idle-level figure.
- CPU under load: stay within the current envelope.
- idle memory: no regression against main.

A regression in any guardrail metric blocks the merge regardless of
headline gains.

## Elevator pitch

> Run a dozen coding agents from one terminal — Claude Code, Codex and agy
> side by side, the ones waiting on you on top — and merge only what separate
> agents reviewed and verified and you approved.

## What this positioning demands next

1. Measure idle memory again and cite it with its method.
2. Comparison pages (Noa vs cmux, Conductor, Warp) built from the landscape
   table, each claim checked again before publishing.
3. Power: the harness records it as N/A (`bench/METHODOLOGY.md`); measure it
   before making any battery claim.
