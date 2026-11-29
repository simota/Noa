//! Shareable statistics, derived only from the aggregate report. No raw log,
//! credential, prompt or limit-provider process is part of this format.
//!
//! Every measurement carries its availability. In particular, an agent that
//! does not record tokens is not exported as having used zero tokens.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

use crate::model::{Agent, Unix};
use crate::stats::types::{
    AgentFilter, Availability, Counts, KeyRow, StatsAnalysis, StatsQuery, StatsReport,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Json,
    Csv,
}

impl Format {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "json" => Some(Self::Json),
            "csv" => Some(Self::Csv),
            _ => None,
        }
    }
}

const NOTES: [&str; 9] = [
    "Estimated cost is an API list-price equivalent, not a subscription invoice or actual charge. Unpriced tokens are reported separately.",
    "null means unavailable, unpriced or not attributable; it is not zero. partial values contain only the measured contribution.",
    "Statistics use UTC-hour buckets and local calendar periods. A bucket overlapping a boundary is included in full; sub-hour time-zone boundaries are approximate.",
    "Comparison excludes the unfinished UTC hour and uses the corresponding elapsed interval 1, 7 or 30 local calendar days earlier. All-time reports have no comparison.",
    "Comparisons cover records retained in the local index, including cached records from deleted logs; they do not guarantee complete historical usage.",
    "Active seconds sum gaps of at most five minutes within each session; parallel sessions can exceed elapsed wall-clock time.",
    "Reasoning tokens are part of output tokens; one-hour cache writes are part of cache-write tokens. Neither is added again to total tokens.",
    "Project-scoped reports cannot attribute Noa worker launches or named tool breakdowns. Model rows cannot attribute distinct session counts. These are null with not_attributed status.",
    "Project, model, tool and skill names are metadata. Exports contain no prompt, message body, tool output, credential or account email. Coverage describes the complete index scan, not only the selected project.",
];

#[derive(Clone, Copy)]
struct Known {
    logs: bool,
    tokens: bool,
    partial_logs: bool,
    partial_tokens: bool,
}

impl Known {
    fn source(availability: &Availability, incomplete: bool) -> Self {
        let logs = !matches!(availability, Availability::Missing(_));
        let tokens = matches!(availability, Availability::Full);
        Self {
            logs,
            tokens,
            partial_logs: incomplete,
            partial_tokens: incomplete,
        }
    }

    fn report(report: &StatsReport) -> Self {
        let incomplete = incomplete(report);
        Self {
            logs: report
                .per_agent
                .iter()
                .any(|(_, _, a)| !matches!(a, Availability::Missing(_))),
            tokens: report
                .per_agent
                .iter()
                .any(|(_, _, a)| matches!(a, Availability::Full)),
            partial_logs: incomplete
                || report
                    .per_agent
                    .iter()
                    .any(|(_, _, a)| matches!(a, Availability::Missing(_))),
            partial_tokens: incomplete
                || report
                    .per_agent
                    .iter()
                    .any(|(_, _, a)| !matches!(a, Availability::Full)),
        }
    }

    fn project(row: &KeyRow, incomplete: bool) -> Self {
        Self {
            logs: true,
            tokens: row.measured,
            partial_logs: incomplete,
            partial_tokens: incomplete || row.unmeasured,
        }
    }
}

fn incomplete(report: &StatsReport) -> bool {
    let c = &report.coverage;
    c.running || c.files_done < c.files_total || c.lines_bad > 0 || c.lines_skipped > 0
}

fn status(known: bool, partial: bool) -> &'static str {
    if !known {
        "unavailable"
    } else if partial {
        "partial"
    } else {
        "full"
    }
}

fn measurement(value: impl Into<Value>, known: bool, partial: bool) -> Value {
    json!({
        "value": if known { value.into() } else { Value::Null },
        "status": status(known, partial),
    })
}

fn not_attributed() -> Value {
    json!({"value": null, "status": "not_attributed"})
}

fn counts(counts: &Counts, known: Known, scoped: bool, model: bool) -> Value {
    let c = &counts.c;
    let t = &c.tokens;
    let cost_status = if !known.tokens {
        "unavailable"
    } else if counts.cost_usd.is_none() && counts.unpriced_tokens > 0 {
        "unpriced"
    } else if counts.cost_usd.is_none() {
        "unavailable"
    } else if known.partial_tokens || counts.unpriced_tokens > 0 {
        "partial"
    } else {
        "full"
    };
    json!({
        "sessions": if model { not_attributed() } else { measurement(counts.sessions, known.logs, known.partial_logs) },
        "turns": measurement(c.turns, known.logs, known.partial_logs),
        "messages": measurement(c.messages, known.tokens, known.partial_tokens),
        "tool_calls": measurement(c.tool_calls, known.tokens, known.partial_tokens),
        "skill_uses": measurement(c.skills, known.tokens, known.partial_tokens),
        "active_seconds": measurement(c.active_secs, known.logs, known.partial_logs),
        "tokens_total": measurement(t.total(), known.tokens, known.partial_tokens),
        "tokens_input": measurement(t.input, known.tokens, known.partial_tokens),
        "tokens_output": measurement(t.output, known.tokens, known.partial_tokens),
        "tokens_cache_read": measurement(t.cache_read, known.tokens, known.partial_tokens),
        "tokens_cache_write": measurement(t.cache_write, known.tokens, known.partial_tokens),
        "tokens_cache_write_1h": measurement(t.cache_write_1h, known.tokens, known.partial_tokens),
        "tokens_reasoning": measurement(t.reasoning, known.tokens, known.partial_tokens),
        "estimated_cost_usd": {
            "value": if known.tokens { json!(counts.cost_usd) } else { Value::Null },
            "status": cost_status,
        },
        "unpriced_tokens": measurement(counts.unpriced_tokens, known.tokens, known.partial_tokens),
        "workers": if scoped || model { not_attributed() } else {
            json!({"value": counts.workers, "status": "recorded_only"})
        },
    })
}

fn source_known(report: &StatsReport, agent: Agent) -> Known {
    report
        .per_agent
        .iter()
        .find(|(a, _, _)| *a == agent)
        .map(|(_, _, a)| Known::source(a, incomplete(report)))
        .unwrap_or(Known {
            logs: false,
            tokens: false,
            partial_logs: false,
            partial_tokens: false,
        })
}

fn series(report: &StatsReport, values: &[(String, [u64; 3])]) -> Vec<Value> {
    values
        .iter()
        .map(|(label, tokens)| {
            let metrics: serde_json::Map<String, Value> = report
                .per_agent
                .iter()
                .map(|(agent, _, _)| {
                    let known = source_known(report, *agent);
                    (
                        agent.id().to_owned(),
                        measurement(tokens[agent.index()], known.tokens, known.partial_tokens),
                    )
                })
                .collect();
            json!({"label": label, "tokens": metrics})
        })
        .collect()
}

fn report_value(report: &StatsReport, scoped: bool) -> Value {
    let known = Known::report(report);
    let agents: Vec<Value> = report
        .per_agent
        .iter()
        .map(|(agent, c, a)| {
            let (availability, reason) = match a {
                Availability::Full => ("full", None),
                Availability::NoTokens => ("no_tokens", None),
                Availability::Missing(reason) => ("missing", Some(reason)),
            };
            json!({
                "agent": agent.id(),
                "availability": availability,
                "reason": reason,
                "metrics": counts(c, Known::source(a, incomplete(report)), scoped, false),
            })
        })
        .collect();
    let models: Vec<Value> = report
        .per_model
        .iter()
        .map(|r| {
            json!({
                "agent": r.agent.id(),
                "name": r.model,
                "metrics": counts(&r.counts, source_known(report, r.agent), true, true),
            })
        })
        .collect();
    let projects: Vec<Value> = report
        .per_project
        .iter()
        .map(|r| {
            json!({
                "name": r.key,
                "metrics": counts(&r.counts, Known::project(r, known.partial_logs), true, false),
            })
        })
        .collect();
    let tools: Vec<Value> = if scoped {
        Vec::new()
    } else {
        report
            .tools
            .iter()
            .map(|(name, calls)| {
                json!({"name": name, "calls": measurement(*calls, known.tokens, known.partial_tokens)})
            })
            .collect()
    };
    let skills: Vec<Value> = report
        .skills
        .iter()
        .map(|r| {
            let k = source_known(report, r.agent);
            json!({
                "name": r.skill,
                "agent": r.agent.id(),
                "uses": measurement(r.uses, k.tokens, k.partial_tokens),
                "sessions": measurement(r.sessions, k.tokens, k.partial_tokens),
                "projects": measurement(r.projects, k.tokens, k.partial_tokens),
                "last_used_at": r.last,
                "last_used_local_label": r.last_label,
            })
        })
        .collect();
    let heatmap: Vec<Value> = report
        .heatmap
        .iter()
        .enumerate()
        .flat_map(|(weekday, hours)| {
            hours.iter().enumerate().map(move |(hour, events)| {
                json!({
                    "weekday_monday_zero": weekday,
                    "hour": hour,
                    "events": measurement(*events, known.logs, known.partial_logs || known.partial_tokens),
                })
            })
        })
        .collect();
    let c = &report.coverage;
    json!({
        "project": report.project,
        "range": {"start": report.range.0, "end": report.range.1, "end_inclusive": true},
        "coverage": {
            "files_total": c.files_total,
            "files_done": c.files_done,
            "lines_bad": c.lines_bad,
            "lines_skipped": c.lines_skipped,
            "running": c.running,
            "incomplete": incomplete(report),
        },
        "totals": counts(&report.total, known, scoped, false),
        "per_agent": agents,
        "per_model": models,
        "per_project": projects,
        "other_projects": report.other_projects,
        "tools": {"status": if scoped { "not_attributed" } else { status(known.tokens, known.partial_tokens) }, "rows": tools},
        "skills": {"status": status(known.tokens, known.partial_tokens), "rows": skills},
        "daily_tokens": series(report, &report.days),
        "cumulative_tokens": series(report, &report.cumulative),
        "activity_heatmap": heatmap,
    })
}

fn validate(report: &StatsReport, query: &StatsQuery) -> Result<(), String> {
    if report.project != query.project
        || report
            .per_agent
            .iter()
            .any(|(agent, _, _)| !query.agent.matches(*agent))
        || query
            .project
            .as_ref()
            .is_some_and(|project| report.per_project.iter().any(|row| &row.key != project))
    {
        return Err(
            "The statistics report does not match the selected scope; refresh it before exporting"
                .to_owned(),
        );
    }
    let all_counts = std::iter::once(&report.total)
        .chain(report.per_agent.iter().map(|(_, c, _)| c))
        .chain(report.per_model.iter().map(|r| &r.counts))
        .chain(report.per_project.iter().map(|r| &r.counts));
    for c in all_counts {
        if c.cost_usd.is_some_and(|v| !v.is_finite() || v < 0.0) {
            return Err("Cannot export an invalid estimated cost".to_owned());
        }
        let t = &c.c.tokens;
        if t.input
            .checked_add(t.output)
            .and_then(|n| n.checked_add(t.cache_read))
            .and_then(|n| n.checked_add(t.cache_write))
            .is_none()
        {
            return Err("Cannot export an overflowing token count".to_owned());
        }
    }
    Ok(())
}

/// Renders exactly the selected report, never the unfiltered project picker
/// catalog in `analysis.projects`. All report rows are retained.
pub fn render(
    analysis: &StatsAnalysis,
    query: &StatsQuery,
    generated_at: Unix,
    format: Format,
) -> Result<String, String> {
    validate(&analysis.report, query)?;
    let scoped = query.project.is_some();
    let comparison = if let Some(c) = &analysis.comparison {
        validate(&c.current, query)?;
        validate(&c.previous, query)?;
        json!({
            "current": report_value(&c.current, scoped),
            "previous": report_value(&c.previous, scoped),
        })
    } else {
        Value::Null
    };
    let agent = match query.agent {
        AgentFilter::All => "all",
        AgentFilter::One(a) => a.id(),
    };
    let document = json!({
        "version": 1,
        "generated_at": generated_at,
        "selection": {"period": query.period.id(), "agent": agent, "project": query.project},
        "notes": NOTES,
        "report": report_value(&analysis.report, scoped),
        "comparison": comparison,
    });
    match format {
        Format::Json => serde_json::to_string_pretty(&document)
            .map(|s| s + "\n")
            .map_err(|_| "Could not encode the statistics report".to_owned()),
        Format::Csv => Ok(csv(&document)),
    }
}

/// Long-form CSV with independent dimensions for spreadsheet filtering and
/// pivot tables. Position retains distinct chart bins with repeated local
/// date labels; value_type distinguishes a null from an empty text value.
fn csv(document: &Value) -> String {
    let mut out = String::from(
        "section,scope,agent,project,name,metric,value,status,range_start,range_end,position,value_type\r\n",
    );
    let selection = &document["selection"];
    let context = CsvContext {
        section: "metadata",
        scope: "metadata",
        agent: selection["agent"].as_str().unwrap_or("all"),
        project: selection["project"].as_str().unwrap_or(""),
        ..CsvContext::default()
    };
    for metric in ["version", "generated_at"] {
        csv_metric(&context, metric, &document[metric], &mut out);
    }
    for metric in ["period", "agent", "project"] {
        csv_metric(&context, metric, &selection[metric], &mut out);
    }
    csv_metric(
        &context,
        "comparison_available",
        &json!(!document["comparison"].is_null()),
        &mut out,
    );
    for (i, note) in rows(&document["notes"]).iter().enumerate() {
        csv_metric(
            &CsvContext {
                position: Some(i),
                ..context
            },
            "note",
            note,
            &mut out,
        );
    }
    csv_report(&document["report"], "current", context, &mut out);
    if !document["comparison"].is_null() {
        csv_report(
            &document["comparison"]["current"],
            "comparison_current",
            context,
            &mut out,
        );
        csv_report(
            &document["comparison"]["previous"],
            "comparison_previous",
            context,
            &mut out,
        );
    }
    out
}

#[derive(Clone, Copy, Default)]
struct CsvContext<'a> {
    section: &'a str,
    scope: &'a str,
    agent: &'a str,
    project: &'a str,
    name: &'a str,
    range_start: Option<Unix>,
    range_end: Option<Unix>,
    position: Option<usize>,
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn csv_metrics(context: &CsvContext, metrics: &Value, out: &mut String) {
    if let Some(metrics) = metrics.as_object() {
        for (name, value) in metrics {
            csv_metric(context, name, value, out);
        }
    }
}

fn csv_report<'a>(report: &'a Value, scope: &'a str, selection: CsvContext<'a>, out: &mut String) {
    let base = CsvContext {
        scope,
        project: report["project"].as_str().unwrap_or(""),
        range_start: report["range"]["start"].as_i64(),
        range_end: report["range"]["end"].as_i64(),
        ..selection
    };
    csv_metric(
        &base,
        "range_end_inclusive",
        &report["range"]["end_inclusive"],
        out,
    );
    csv_metric(&base, "other_projects", &report["other_projects"], out);
    csv_metrics(
        &CsvContext {
            section: "coverage",
            ..base
        },
        &report["coverage"],
        out,
    );
    csv_metrics(
        &CsvContext {
            section: "totals",
            ..base
        },
        &report["totals"],
        out,
    );
    for (key, section) in [
        ("per_agent", "agent"),
        ("per_model", "model"),
        ("per_project", "project"),
    ] {
        let section_context = CsvContext { section, ..base };
        csv_metric(
            &section_context,
            "row_count",
            &json!(rows(&report[key]).len()),
            out,
        );
        for (position, row) in rows(&report[key]).iter().enumerate() {
            let name = row["name"].as_str().unwrap_or("");
            let context = CsvContext {
                agent: row["agent"].as_str().unwrap_or(base.agent),
                project: if section == "project" {
                    name
                } else {
                    base.project
                },
                name: if section == "project" { "" } else { name },
                position: Some(position),
                ..section_context
            };
            csv_metrics(&context, &row["metrics"], out);
            if section == "agent" {
                csv_metric(&context, "source_availability", &row["availability"], out);
                csv_metric(&context, "source_reason", &row["reason"], out);
            }
        }
    }
    for (key, section) in [("tools", "tool"), ("skills", "skill")] {
        let section_context = CsvContext { section, ..base };
        csv_metric(
            &section_context,
            "availability",
            &report[key]["status"],
            out,
        );
        csv_metric(
            &section_context,
            "row_count",
            &json!(rows(&report[key]["rows"]).len()),
            out,
        );
        for (position, row) in rows(&report[key]["rows"]).iter().enumerate() {
            let context = CsvContext {
                agent: row["agent"].as_str().unwrap_or(base.agent),
                name: row["name"].as_str().unwrap_or(""),
                position: Some(position),
                ..section_context
            };
            if let Some(metrics) = row.as_object() {
                for (metric, value) in metrics {
                    if metric != "name" && metric != "agent" {
                        csv_metric(&context, metric, value, out);
                    }
                }
            }
        }
    }
    for section in ["daily_tokens", "cumulative_tokens"] {
        let section_context = CsvContext { section, ..base };
        csv_metric(
            &section_context,
            "bin_count",
            &json!(rows(&report[section]).len()),
            out,
        );
        for (position, row) in rows(&report[section]).iter().enumerate() {
            if let Some(metrics) = row["tokens"].as_object() {
                for (agent, value) in metrics {
                    csv_metric(
                        &CsvContext {
                            agent,
                            name: row["label"].as_str().unwrap_or(""),
                            position: Some(position),
                            ..section_context
                        },
                        "tokens_total",
                        value,
                        out,
                    );
                }
            }
        }
    }
    for (position, cell) in rows(&report["activity_heatmap"]).iter().enumerate() {
        let weekday = cell["weekday_monday_zero"].as_u64().unwrap_or(0) as usize;
        let hour = cell["hour"].as_u64().unwrap_or(0);
        let name = format!(
            "{} {hour:02}:00",
            ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
                .get(weekday)
                .unwrap_or(&"?")
        );
        let context = CsvContext {
            section: "activity_heatmap",
            name: &name,
            position: Some(position),
            ..base
        };
        // Separate numeric dimensions make weekday/hour pivots unambiguous.
        for metric in ["weekday_monday_zero", "hour", "events"] {
            csv_metric(&context, metric, &cell[metric], out);
        }
    }
}

fn csv_metric(context: &CsvContext, metric: &str, value: &Value, out: &mut String) {
    let (value, status) = match (
        value.get("value"),
        value.get("status").and_then(Value::as_str),
    ) {
        (Some(value), Some(status)) => (value, status),
        _ => (value, "metadata"),
    };
    let (kind, text, numeric) = match value {
        Value::Null => ("null", String::new(), false),
        Value::Bool(v) => ("boolean", v.to_string(), false),
        Value::Number(v) => ("number", v.to_string(), true),
        Value::String(v) => ("string", v.clone(), false),
        Value::Array(_) => ("array", "[]".to_owned(), false),
        Value::Object(_) => ("object", "{}".to_owned(), false),
    };
    let start = context
        .range_start
        .map(|n| n.to_string())
        .unwrap_or_default();
    let end = context.range_end.map(|n| n.to_string()).unwrap_or_default();
    let position = context.position.map(|n| n.to_string()).unwrap_or_default();
    for (i, (cell, is_numeric)) in [
        (context.section, false),
        (context.scope, false),
        (context.agent, false),
        (context.project, false),
        (context.name, false),
        (metric, false),
        (&text, numeric),
        (status, false),
        (&start, true),
        (&end, true),
        (&position, true),
        (kind, false),
    ]
    .into_iter()
    .enumerate()
    {
        if i > 0 {
            out.push(',');
        }
        csv_cell(cell, is_numeric, out);
    }
    out.push_str("\r\n");
}

fn csv_cell(value: &str, numeric: bool, out: &mut String) {
    // Spreadsheet apps may treat a quoted cell as a formula too. Prefix only
    // text, including whitespace-led formulas; numeric negatives stay numeric.
    let dangerous = !numeric
        && (value.starts_with(['\t', '\r', '\n'])
            || value.trim_start().starts_with(['=', '+', '-', '@']));
    out.push('"');
    if dangerous {
        out.push('\'');
    }
    for ch in value.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
}

static TEMP_ID: AtomicU64 = AtomicU64::new(0);

struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Publishes a complete private file without replacing an existing path,
/// including a symlink. The caller's parent directory must already exist.
/// Hard-link publication is atomic and fails closed on unsupported filesystems.
pub fn write_new(path: &Path, contents: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if path.file_name().is_none() {
        return Err("Export destination must name a new file".to_owned());
    }
    for _ in 0..32 {
        let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            ".agent-usage-export-{}-{id}.tmp",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&temp) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Could not prepare export {}: {e}", path.display())),
        };
        let _cleanup = RemoveOnDrop(temp.clone());
        file.write_all(contents.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("Could not write export {}: {e}", path.display()))?;
        drop(file);
        std::fs::hard_link(&temp, path)
            .map_err(|e| format!("Could not create new export {}: {e}", path.display()))?;
        return Ok(());
    }
    Err("Could not create a private temporary export file".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export;
    use crate::stats::types::{ModelRow, Period, PeriodComparison, SkillRow};
    use std::fs;

    fn query() -> StatsQuery {
        StatsQuery {
            period: Period::Days7,
            agent: AgentFilter::All,
            project: None,
        }
    }

    fn analysis() -> StatsAnalysis {
        let mut claude = Counts::empty();
        claude.sessions = 2;
        claude.c.turns = 3;
        claude.c.messages = 4;
        claude.c.tokens.input = 100;
        claude.c.tokens.output = 10;
        claude.cost_usd = Some(0.25);
        claude.unpriced_tokens = 5;
        let mut agy = Counts::empty();
        agy.sessions = 1;
        agy.c.turns = 1;
        let mut missing = Counts::empty();
        missing.workers = 2;
        let mut report = StatsReport::empty((0, 3600));
        report.total = claude.clone();
        report.total.sessions += 1;
        report.total.c.turns += 1;
        report.total.workers = 2;
        report.per_agent = vec![
            (Agent::Claude, claude.clone(), Availability::Full),
            (
                Agent::Codex,
                missing,
                Availability::Missing("no logs found".to_owned()),
            ),
            (Agent::Agy, agy, Availability::NoTokens),
        ];
        report.per_project = (0..20)
            .map(|i| KeyRow {
                key: format!("~/project-{i}"),
                counts: claude.clone(),
                measured: true,
                unmeasured: i == 0,
            })
            .collect();
        report.days = vec![("01/01".to_owned(), [110, 0, 0])];
        report.cumulative = report.days.clone();
        report.per_model = vec![ModelRow {
            agent: Agent::Claude,
            model: "synthetic-model".to_owned(),
            counts: claude,
        }];
        report.tools = vec![("Read".to_owned(), 3)];
        report.skills = vec![SkillRow {
            skill: "review".to_owned(),
            agent: Agent::Claude,
            uses: 2,
            sessions: 1,
            projects: 1,
            last: 3000,
            last_label: "01/01 00:50".to_owned(),
        }];
        StatsAnalysis {
            projects: vec![KeyRow {
                key: "PRIVATE_UNSELECTED_PICKER_PROJECT".to_owned(),
                counts: Counts::empty(),
                measured: true,
                unmeasured: false,
            }],
            report,
            comparison: None,
        }
    }

    fn json_export(a: &StatsAnalysis, q: &StatsQuery) -> Value {
        serde_json::from_str(&export::render(a, q, 42, Format::Json).unwrap()).unwrap()
    }

    #[test]
    fn unknown_values_are_null_partial_measurements_are_labelled_and_all_rows_export() {
        let a = analysis();
        let document = json_export(&a, &query());
        assert_eq!(document["version"], 1);
        assert_eq!(document["generated_at"], 42);
        assert_eq!(document["report"]["totals"]["tokens_total"]["value"], 110);
        assert_eq!(
            document["report"]["totals"]["tokens_total"]["status"],
            "partial"
        );
        assert_eq!(
            document["report"]["totals"]["estimated_cost_usd"]["status"],
            "partial"
        );
        assert_eq!(document["report"]["totals"]["unpriced_tokens"]["value"], 5);
        assert!(document["report"]["per_agent"][1]["metrics"]["turns"]["value"].is_null());
        assert_eq!(
            document["report"]["per_agent"][1]["metrics"]["workers"]["value"],
            2
        );
        assert!(document["report"]["per_agent"][2]["metrics"]["tokens_total"]["value"].is_null());
        assert!(document["report"]["per_agent"][2]["metrics"]["messages"]["value"].is_null());
        assert_eq!(
            document["report"]["per_agent"][2]["metrics"]["turns"]["value"],
            1
        );
        assert!(document["report"]["daily_tokens"][0]["tokens"]["agy"]["value"].is_null());
        assert_eq!(
            document["report"]["per_project"].as_array().unwrap().len(),
            20
        );
        assert_eq!(
            document["report"]["per_project"][0]["metrics"]["tokens_total"]["status"],
            "partial"
        );
        assert!(
            !document
                .to_string()
                .contains("PRIVATE_UNSELECTED_PICKER_PROJECT")
        );
        assert!(
            document["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap().contains("not a subscription invoice"))
        );
    }

    #[test]
    fn scoped_exports_exclude_the_picker_catalog_and_unattributable_totals() {
        let mut a = analysis();
        a.report.project = Some("~/project-0".to_owned());
        a.report.per_project.truncate(1);
        a.report.tools.push(("UNSCOPED_TOOL".to_owned(), 10));
        let mut q = query();
        q.project = a.report.project.clone();
        let document = json_export(&a, &q);
        assert_eq!(document["selection"]["project"], "~/project-0");
        assert!(document["report"]["totals"]["workers"]["value"].is_null());
        assert_eq!(
            document["report"]["totals"]["workers"]["status"],
            "not_attributed"
        );
        assert_eq!(document["report"]["tools"]["status"], "not_attributed");
        assert!(
            document["report"]["tools"]["rows"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(!document.to_string().contains("UNSCOPED_TOOL"));
        assert!(
            !document
                .to_string()
                .contains("PRIVATE_UNSELECTED_PICKER_PROJECT")
        );
    }

    #[test]
    fn stale_analysis_is_rejected_when_the_selection_changed() {
        let a = analysis();
        let mut q = query();
        q.project = Some("~/project-0".to_owned());
        assert!(export::render(&a, &q, 42, Format::Json).is_err());
        q.project = None;
        q.agent = AgentFilter::One(Agent::Claude);
        assert!(export::render(&a, &q, 42, Format::Csv).is_err());
    }

    #[test]
    fn comparison_ranges_and_incomplete_coverage_survive_export() {
        let mut a = analysis();
        let mut previous = a.report.clone();
        previous.range = (-7 * 86_400, -7 * 86_400 + 3600);
        previous.coverage.lines_bad = 2;
        a.comparison = Some(PeriodComparison {
            current: a.report.clone(),
            previous,
        });
        let document = json_export(&a, &query());
        assert_eq!(
            document["comparison"]["previous"]["range"]["start"],
            -604800
        );
        assert_eq!(
            document["comparison"]["previous"]["range"]["end_inclusive"],
            true
        );
        assert_eq!(
            document["comparison"]["previous"]["coverage"]["lines_bad"],
            2
        );
        assert_eq!(
            document["comparison"]["previous"]["coverage"]["incomplete"],
            true
        );
        assert_eq!(
            document["comparison"]["previous"]["per_agent"][0]["metrics"]["turns"]["status"],
            "partial"
        );
        let csv = export::render(&a, &query(), 42, Format::Csv).unwrap();
        let rows = csv_rows(&csv);
        let previous = rows
            .iter()
            .find(|r| r[0] == "totals" && r[1] == "comparison_previous" && r[5] == "tokens_total")
            .unwrap();
        assert_eq!(previous[8], "-604800");
        assert_eq!(previous[9], "-601200");
        assert_eq!(previous[7], "partial");
        assert!(!csv.contains("\"'-604800\""));
    }

    /// A small RFC 4180 reader for validating embedded quotes, commas and newlines.
    fn csv_rows(text: &str) -> Vec<Vec<String>> {
        let mut rows = Vec::new();
        let mut row = Vec::new();
        let mut cell = String::new();
        let mut quoted = false;
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' if quoted && chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => quoted = !quoted,
                ',' if !quoted => row.push(std::mem::take(&mut cell)),
                '\r' if !quoted && chars.peek() == Some(&'\n') => {
                    chars.next();
                    row.push(std::mem::take(&mut cell));
                    rows.push(std::mem::take(&mut row));
                }
                c => cell.push(c),
            }
        }
        assert!(!quoted);
        assert!(row.is_empty() && cell.is_empty());
        rows
    }

    #[test]
    fn csv_preserves_names_and_neutralises_formula_text_without_changing_numbers() {
        let mut a = analysis();
        let names = [
            "=SUM(1,2)",
            "+danger",
            "-danger",
            "@danger",
            "\t=1",
            " \n=1",
            "a,\"b\"\nc",
        ];
        for (row, name) in a.report.per_project.iter_mut().zip(names) {
            row.key = name.to_owned();
        }
        let csv = export::render(&a, &query(), -1, Format::Csv).unwrap();
        let rows = csv_rows(&csv);
        assert_eq!(
            rows[0],
            [
                "section",
                "scope",
                "agent",
                "project",
                "name",
                "metric",
                "value",
                "status",
                "range_start",
                "range_end",
                "position",
                "value_type"
            ]
        );
        for (i, name) in names.iter().enumerate() {
            let row = rows
                .iter()
                .find(|r| r[0] == "project" && r[5] == "tokens_total" && r[10] == i.to_string())
                .unwrap();
            assert_eq!(
                row[3],
                if i < 6 {
                    format!("'{name}")
                } else {
                    (*name).to_owned()
                }
            );
        }
        assert_eq!(
            rows.iter()
                .find(|r| r[0] == "metadata" && r[5] == "generated_at")
                .unwrap()[6],
            "-1"
        );
        assert!(
            rows.iter()
                .any(|r| r[0] == "project" && r[3] == "~/project-19")
        );
        let null = rows
            .iter()
            .find(|r| r[0] == "agent" && r[2] == "agy" && r[5] == "tokens_total")
            .unwrap();
        assert_eq!(null[6], "");
        assert_eq!(null[7], "unavailable");
        assert_eq!(null[11], "null");
    }

    #[test]
    fn csv_dimensions_support_filtering_without_joining_json_paths() {
        let a = analysis();
        let csv = export::render(&a, &query(), 42, Format::Csv).unwrap();
        let rows = csv_rows(&csv);
        for (section, agent, name, metric, value) in [
            ("model", "claude", "synthetic-model", "tokens_total", "110"),
            ("tool", "all", "Read", "calls", "3"),
            ("skill", "claude", "review", "uses", "2"),
            ("daily_tokens", "claude", "01/01", "tokens_total", "110"),
            ("activity_heatmap", "all", "Mon 00:00", "events", "0"),
        ] {
            let row = rows
                .iter()
                .find(|r| {
                    r[0] == section
                        && r[1] == "current"
                        && r[2] == agent
                        && r[4] == name
                        && r[5] == metric
                })
                .unwrap();
            assert_eq!(row[6], value);
            assert_eq!(row[8], "0");
            assert_eq!(row[9], "3600");
            assert_eq!(row[11], "number");
        }
        assert!(
            rows.iter()
                .any(|r| r[0] == "coverage" && r[5] == "files_total")
        );
        assert!(
            rows.iter()
                .any(|r| r[0] == "metadata" && r[5] == "period" && r[6] == "7d")
        );
        assert!(rows.iter().any(|r| r[0] == "metadata"
            && r[5] == "note"
            && r[6].contains("not a subscription invoice")));
        assert!(
            rows.iter()
                .any(|r| r[0] == "metadata" && r[5] == "comparison_available" && r[6] == "false")
        );
    }

    #[test]
    fn invalid_numeric_values_fail_explicitly() {
        let mut a = analysis();
        a.report.total.cost_usd = Some(f64::NAN);
        assert!(export::render(&a, &query(), 42, Format::Json).is_err());
        a.report.total.cost_usd = Some(0.0);
        a.report.total.c.tokens.input = u64::MAX;
        a.report.total.c.tokens.output = 1;
        assert!(export::render(&a, &query(), 42, Format::Csv).is_err());
    }

    #[test]
    fn output_is_private_complete_and_never_overwrites_or_creates_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.json");
        export::write_new(&path, "complete\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "complete\n");
        assert!(export::write_new(&path, "replacement").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "complete\n");
        assert!(export::write_new(&dir.path().join("absent/report.json"), "data").is_err());
        assert!(!dir.path().join("absent").exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let link = dir.path().join("link.json");
            symlink(&path, &link).unwrap();
            assert!(export::write_new(&link, "replacement").is_err());
            let dangling = dir.path().join("dangling.json");
            symlink(dir.path().join("not-created"), &dangling).unwrap();
            assert!(export::write_new(&dangling, "replacement").is_err());
            assert!(!dir.path().join("not-created").exists());
            assert_eq!(fs::read_to_string(&path).unwrap(), "complete\n");
        }
    }
}
