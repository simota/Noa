---
name: noa-agent-usage
description: Report coding-agent usage, cost and rate limits from the shell. Use when asked how much an agent has been used, what it cost, which skills or tools ran most, or how much of a limit is left (使用量, どれくらい使った, コスト, レート制限, 残り, あと何%). Read-only. Not for live limit polling with credentials (open the widget), orchestrating workers (noa-orchestration) or listing tasks (noa-tasks). As the Noa Agent Usage widget does, it gives tokens, estimated cost, sessions, turns, active time, tools and skills per agent (claude, codex, agy), model and project for today/7d/30d/all with the change against the previous period, plus the last recorded 5-hour/7-day rate-limit windows and how stale they are.
---

# Agent usage from the shell

The Agent Usage widget (`docs/AGENT_USAGE.md`) has a headless export that
reads the same local logs as its Statistics tab. Its Limits tab polls
provider endpoints with stored credentials; this skill never does that and
reads only the samples the widget already recorded.

## Helper script

Run `scripts/usage.sh` directly (path relative to this `SKILL.md`, symlinks
are fine); do not read its source, run `--help` instead.

```sh
u="<skill-dir>/scripts/usage.sh"
"$u" summary --period 7d                 # compact JSON: totals, per agent/model/project, top tools/skills, % change
"$u" summary --period today --agent claude
"$u" summary --project "~/repos/github/Noa"   # exact project label as listed in per_project[].name
"$u" export --period 30d > "$d/usage.json"     # full report (JSON); --format csv for CSV
"$u" limits                               # last sample per rate-limit window, with age
```

- `--period today|7d|30d|all` (default 7d), `--agent all|claude|codex|agy`
  (default all). `all` has no previous-period comparison.
- `--demo` uses the widget's canned data: use it to check the pipeline, never
  to answer a question about real usage.
- The binary is found automatically (`widgets/agent-usage/target/*`, the app
  bundle's `Noa Agent Usage`, `$PATH`; `AGENT_USAGE_BIN` overrides). If it is
  missing, build it with
  `cargo build --manifest-path widgets/agent-usage/Cargo.toml` (in the Noa
  repo) or say it is not installed.

## Reading the numbers

- Every metric in `export` is `{status, value}`; `summary` flattens it to the
  value. `null` means unavailable, unpriced or not attributable — not zero.
  `partial` means only the measured part. Say so when you quote such a value.
- `estimated_cost_usd` is an API list-price equivalent, not an invoice; Codex
  tokens are unpriced and counted in `unpriced_tokens`.
- `active_seconds` sums gaps of ≤5 minutes per session, so parallel sessions
  can exceed wall-clock time.
- `coverage.incomplete` or `lines_bad > 0` means some logs could not be read;
  report it alongside the totals.
- agy logs have no tokens, models or tools; only turns and sessions.
- Exports contain no prompts, messages, tool output or credentials.

## Limits

`limits` prints, per agent and window (`claude-5h`, `claude-7d`,
`codex-primary`, agy's windows …): `used_percent`, `resets_in_minutes`,
`age_minutes`, `stale` (older than 15 minutes) and `reset_since_sample` (the
window has reset since the sample, so the percentage no longer applies).

- Samples exist only while the Agent Usage widget runs (it polls every 5
  minutes). If they are stale, say how old they are and suggest opening the
  widget; do not present an old percentage as current.
- Never fetch `api.anthropic.com/api/oauth/usage`, read the keychain or
  `~/.claude/.credentials.json`, or start `codex app-server` to get fresher
  numbers: that needs the human's credentials, which the widget handles.

## Answering

Lead with the figure asked for, its period and scope (agent, project), then
qualifiers (partial, unpriced, stale). For a comparison, quote
`change_vs_previous_percent` and both periods' totals from `export` when the
human wants absolute numbers.
