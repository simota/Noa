//! A re-review keeps the previous findings as data, not as a mutable path
//! to an older log. Only the current round's explicit assessments count:
//! a missing finding, an unanswered round or a narrowed target never
//! proves that a defect was fixed.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::types::{
    Confidence, Decision, FileStatus, Finding, FindingStatus, Location, Millis, RoundNo, Session,
    SessionId, Severity, Target, TargetKind, TargetManifest, Verdict,
};

/// The previous review as it was when the person chose to review again.
/// It is embedded in the new review's Created event and needs no later
/// reads of the previous session or its snapshot directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recheck {
    pub parent: SessionId,
    pub parent_rev: u64,
    pub reviewed_at: Millis,
    pub target: Target,
    pub manifest: TargetManifest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    pub findings: Vec<PreviousFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviousFinding {
    /// Scoped across generations; a new review's F1 is not an older F1.
    pub id: String,
    pub source_session: SessionId,
    pub finding_id: String,
    /// Display identity of the snapshot which produced this finding.
    /// Kept with inherited findings when the immediate parent changes.
    #[serde(default)]
    pub source_version: String,
    pub source: TargetIdentity,
    pub claim: String,
    pub location: Option<Location>,
    pub severity: Severity,
    pub category: String,
    pub confidence: Confidence,
    pub status: FindingStatus,
    pub rationale: String,
    pub fix: Option<String>,
    /// Every source's evidence, retained even after the old log is removed.
    pub evidence: Vec<String>,
    pub must_fix: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetIdentity {
    pub kind: TargetKind,
    pub root: Option<std::path::PathBuf>,
    pub document: Option<std::path::PathBuf>,
}

impl TargetIdentity {
    fn of(target: &Target, manifest: &TargetManifest) -> Self {
        Self {
            kind: target.kind,
            root: manifest.repo.clone(),
            document: manifest.document_name.as_ref().and(target.path.clone()),
        }
    }

    pub fn matches(&self, target: &Target, manifest: &TargetManifest) -> bool {
        self == &Self::of(target, manifest)
            && (self.kind == TargetKind::Document || self.root.is_some())
    }
}

/// A compact identity for a stored snapshot: head (when known), capture
/// time, and a stable FNV-1a fingerprint of its manifest content. This is
/// for display and provenance, not a cryptographic integrity guarantee.
/// Capture time distinguishes two captures of identical bytes; the last
/// component distinguishes worktree content even when HEAD is unchanged.
pub fn snapshot_version(manifest: &TargetManifest) -> String {
    let mut files: Vec<_> = manifest.files.iter().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut omitted: Vec<_> = manifest
        .omitted
        .iter()
        .map(|file| (file.path.as_str(), file.reason.as_str()))
        .collect();
    omitted.sort_unstable();
    let bytes = serde_json::to_vec(&(
        &manifest.base_sha,
        &manifest.head_sha,
        &manifest.merge_base,
        manifest.diff_bytes,
        manifest.diff_digest,
        files,
        omitted,
    ))
    .expect("snapshot metadata contains only strings and integers");
    let fingerprint = crate::capture::digest_bytes(&bytes);
    let head = manifest.head_sha.as_deref().map_or_else(
        || "snapshot".to_owned(),
        |sha| super::types::short_id(sha, 10),
    );
    format!("{head}@{}-{fingerprint:016x}", manifest.captured_at)
}

impl Recheck {
    pub fn from_session(session: &Session) -> Self {
        let verdict = session.verdict().cloned();
        let source = TargetIdentity::of(&session.target, &session.manifest);
        let source_version = snapshot_version(&session.manifest);
        let mut findings: Vec<PreviousFinding> = session
            .ranked()
            .into_iter()
            .filter(|f| f.status.is_live())
            .map(|f| PreviousFinding {
                id: format!("{}/{}", session.id, f.id),
                source_session: session.id.clone(),
                finding_id: f.id.clone(),
                source_version: source_version.clone(),
                source: source.clone(),
                claim: f.claim.clone(),
                location: f.location.clone(),
                severity: f.severity,
                category: f.category.clone(),
                confidence: f.confidence,
                status: f.status,
                rationale: f.rationale.clone(),
                fix: f.fix.clone(),
                evidence: f
                    .sources
                    .iter()
                    .filter_map(|key| session.raw_finding(key))
                    .map(|raw| format!("{}: {}", raw.key, raw.evidence))
                    .collect(),
                must_fix: verdict.as_ref().is_some_and(|v| v.must_fix.contains(&f.id)),
            })
            .collect();
        if let Some(comparison) = compare(session) {
            for entry in comparison.findings {
                if entry.outcome() == Outcome::Resolved {
                    continue;
                }
                let linked: Vec<_> = entry
                    .assessment
                    .filter(|a| a.outcome == Outcome::Persists)
                    .into_iter()
                    .flat_map(|a| &a.current_findings)
                    .filter(|id| session.finding(id).is_some_and(|f| f.status.is_live()))
                    .collect();
                if linked.is_empty() {
                    findings.push(entry.previous.clone());
                } else if entry.previous.must_fix {
                    for finding in &mut findings {
                        if finding.source_session == session.id
                            && linked.contains(&&finding.finding_id)
                        {
                            finding.must_fix = true;
                        }
                    }
                }
            }
        }
        Self {
            parent: session.id.clone(),
            parent_rev: session.rev,
            reviewed_at: session.manifest.captured_at,
            target: session.target.clone(),
            manifest: session.manifest.clone(),
            findings,
            verdict,
        }
    }

    pub fn finding(&self, id: &str) -> Option<&PreviousFinding> {
        self.findings.iter().find(|f| f.id == id)
    }

    /// A different repository or kind can be reviewed using the same
    /// panel, but cannot establish that the original target was fixed.
    pub fn same_source(&self, target: &Target, manifest: &TargetManifest) -> bool {
        TargetIdentity::of(&self.target, &self.manifest).matches(target, manifest)
    }

    pub(crate) fn check(&self, session_id: &SessionId) -> Result<(), String> {
        if self.parent == *session_id {
            return Err("recheck: the previous review cannot be this review".into());
        }
        if !valid_session_id(&self.parent) {
            return Err("recheck: invalid previous review id".into());
        }
        let mut ids = BTreeSet::new();
        for f in &self.findings {
            if !super::validate::is_valid_id(&f.finding_id)
                || !valid_session_id(&f.source_session)
                || f.source_session == *session_id
                || f.id != format!("{}/{}", f.source_session, f.finding_id)
                || !ids.insert(f.id.as_str())
            {
                return Err(format!(
                    "recheck: invalid or duplicate previous finding {}",
                    f.id
                ));
            }
            if !f.status.is_live() || f.claim.trim().is_empty() {
                return Err(format!(
                    "recheck: {} is not a live finding with a claim",
                    f.id
                ));
            }
        }
        if let Some(verdict) = &self.verdict {
            for id in &verdict.must_fix {
                if !self
                    .findings
                    .iter()
                    .any(|f| f.source_session == self.parent && f.finding_id == *id && f.must_fix)
                {
                    return Err(format!("recheck: previous must_fix {id} is missing"));
                }
            }
        }
        Ok(())
    }
}

fn valid_session_id(id: &SessionId) -> bool {
    !id.as_str().is_empty()
        && !id.as_str().contains(['/', '\\'])
        && !matches!(id.as_str(), "." | "..")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Resolved,
    Persists,
    Unverified,
    OutOfScope,
}

impl Outcome {
    pub const ALL: [Self; 4] = [
        Self::Resolved,
        Self::Persists,
        Self::Unverified,
        Self::OutOfScope,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::Persists => "persists",
            Self::Unverified => "unverified",
            Self::OutOfScope => "out_of_scope",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Resolved => "解消確認",
            Self::Persists => "残存",
            Self::Unverified => "未確認",
            Self::OutOfScope => "今回の対象外",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|outcome| outcome.name() == name)
    }
}

/// Evidence always names the current immutable snapshot, never a live
/// working tree or a file that the capture omitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub location: Location,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assessment {
    pub previous_id: String,
    pub outcome: Outcome,
    pub rationale: String,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    #[serde(default)]
    pub current_findings: Vec<String>,
}

/// Shared by external-reply validation and event replay. A log cannot
/// acquire a more permissive meaning than the reply which produced it.
pub(crate) fn assessment_problems(
    session: &Session,
    assessments: &[Assessment],
    statuses: &BTreeMap<String, FindingStatus>,
    verdict: Option<&Verdict>,
    complete: bool,
) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(baseline) = &session.recheck else {
        if !assessments.is_empty() {
            problems.push("rechecks: this review has no previous findings to assess".into());
        }
        return problems;
    };
    let mut seen = BTreeSet::new();
    for (i, assessment) in assessments.iter().enumerate() {
        let at = format!("rechecks[{i}] ({})", assessment.previous_id);
        let previous = baseline.finding(&assessment.previous_id);
        if previous.is_none() {
            problems.push(format!("{at}.previous_id: unknown previous finding"));
        }
        if !seen.insert(assessment.previous_id.as_str()) {
            problems.push(format!("{at}.previous_id: duplicate previous finding"));
        }
        if assessment.rationale.trim().is_empty() {
            problems.push(format!("{at}.rationale is empty"));
        }
        if matches!(assessment.outcome, Outcome::Resolved | Outcome::Persists)
            && previous.is_some_and(|f| !f.source.matches(&session.target, &session.manifest))
        {
            problems.push(format!(
                "{at}: the original target is different; use unverified or out_of_scope"
            ));
        }
        if assessment.outcome == Outcome::Resolved && assessment.evidence.is_empty() {
            problems.push(format!(
                "{at}.evidence: resolved requires evidence in the current snapshot; absence of a finding is not proof"
            ));
        }
        if assessment.outcome == Outcome::Resolved
            && let Some(location) = previous.and_then(|f| f.location.as_ref())
        {
            let paths: Vec<&str> = session
                .manifest
                .files
                .iter()
                .filter(|file| {
                    file.path == location.path
                        || matches!(&file.status, FileStatus::Renamed { from } if from == &location.path)
                })
                .map(|file| file.path.as_str())
                .collect();
            if paths.is_empty() {
                problems.push(format!("{at}: the previous location is outside the current snapshot; use unverified or out_of_scope, not resolved"));
            } else if !assessment
                .evidence
                .iter()
                .any(|e| paths.contains(&e.location.path.as_str()))
            {
                problems.push(format!("{at}.evidence: resolved must cite the previous file or its captured rename/deletion"));
            }
        }
        for (n, evidence) in assessment.evidence.iter().enumerate() {
            let loc = &evidence.location;
            let at = format!("{at}.evidence[{n}]");
            if evidence.note.trim().is_empty() {
                problems.push(format!("{at}.note is empty"));
            }
            if loc.path.starts_with('/')
                || loc.path.split('/').any(|part| part == "..")
                || loc.path.is_empty()
            {
                problems.push(format!("{at}.location must be relative without '..'"));
            }
            match session.manifest.file(&loc.path) {
                None => problems.push(format!(
                    "{at}.location: {} is not a captured file (omitted and context files cannot prove a fix)",
                    loc.path
                )),
                Some(file) => {
                    if file.lines > 0 && loc.line.is_none() {
                        problems.push(format!("{at}.location.line is required for a non-empty file"));
                    }
                    if loc.line.is_some_and(|line| line == 0 || line > file.lines)
                        || loc.end_line.is_some_and(|end| {
                            loc.line.is_none_or(|line| end < line) || end > file.lines
                        })
                    {
                        problems.push(format!("{at}.location: invalid current snapshot line range"));
                    }
                }
            }
        }
        let mut linked = BTreeSet::new();
        for id in &assessment.current_findings {
            if !linked.insert(id.as_str()) {
                problems.push(format!("{at}.current_findings: duplicate {id}"));
            }
            if !statuses.get(id).is_some_and(|s| s.is_live()) {
                problems.push(format!(
                    "{at}.current_findings: {id} is not a live current finding"
                ));
            }
        }
        if assessment.outcome == Outcome::Persists {
            if linked.is_empty() {
                problems.push(format!(
                    "{at}.current_findings: persists requires a live current finding"
                ));
            }
        } else if !linked.is_empty() {
            problems.push(format!(
                "{at}.current_findings: only persists may link current findings"
            ));
        }
        if previous.is_some_and(|p| p.must_fix)
            && let Some(verdict) = verdict
        {
            match (verdict.decision, assessment.outcome) {
                (Decision::Approve, outcome) if outcome != Outcome::Resolved => {
                    problems.push(format!(
                        "verdict: approve requires previous must_fix {} to be resolved",
                        assessment.previous_id
                    ));
                }
                (Decision::ApproveWithFixes, Outcome::Unverified | Outcome::OutOfScope) => {
                    problems.push(format!("verdict: approve_with_fixes cannot leave previous must_fix {} unverified or out_of_scope", assessment.previous_id));
                }
                _ => {}
            }
            if assessment.outcome == Outcome::Persists && verdict.decision != Decision::Reject {
                for id in &assessment.current_findings {
                    if !verdict.must_fix.contains(id) {
                        problems.push(format!(
                            "verdict.must_fix: include {id}, which carries previous must_fix {}",
                            assessment.previous_id
                        ));
                    }
                }
            }
        }
    }
    if complete {
        let missing: Vec<&str> = baseline
            .findings
            .iter()
            .filter(|f| !seen.contains(f.id.as_str()))
            .map(|f| f.id.as_str())
            .collect();
        if !missing.is_empty() {
            problems.push(format!(
                "rechecks: missing {} (assess every previous finding before a verdict)",
                missing.join(", ")
            ));
        }
    }
    problems
}

#[derive(Debug, Clone)]
pub struct ComparedFinding<'a> {
    pub previous: &'a PreviousFinding,
    pub assessment: Option<&'a Assessment>,
}

impl ComparedFinding<'_> {
    pub fn outcome(&self) -> Outcome {
        self.assessment.map_or(Outcome::Unverified, |a| a.outcome)
    }
}

#[derive(Debug, Clone)]
pub struct Comparison<'a> {
    pub baseline: &'a Recheck,
    /// None while this round has no accepted assessment, including after
    /// a finished review was extended and its old verdict was invalidated.
    pub round: Option<RoundNo>,
    pub findings: Vec<ComparedFinding<'a>>,
    /// Current findings not linked to the previous review. This does not
    /// claim they are new defects: absence of a link is not proof.
    pub unlinked_findings: Vec<&'a Finding>,
}

impl Comparison<'_> {
    pub fn count(&self, outcome: Outcome) -> usize {
        self.findings
            .iter()
            .filter(|f| f.outcome() == outcome)
            .count()
    }
}

pub fn compare(session: &Session) -> Option<Comparison<'_>> {
    let baseline = session.recheck.as_ref()?;
    let current = session.current_round().and_then(|round| {
        let output = round.outcome.as_ref()?;
        // Extending clears verdict_round before the next RoundStarted.
        if output.verdict.is_some() && session.verdict_round != Some(round.no) {
            return None;
        }
        Some((round.no, output))
    });
    let assessments = current.map_or(&[][..], |(_, output)| output.rechecks.as_slice());
    let linked: BTreeSet<&str> = assessments
        .iter()
        .flat_map(|a| a.current_findings.iter().map(String::as_str))
        .collect();
    Some(Comparison {
        baseline,
        round: current.map(|(round, _)| round),
        findings: baseline
            .findings
            .iter()
            .map(|previous| ComparedFinding {
                previous,
                assessment: assessments.iter().find(|a| a.previous_id == previous.id),
            })
            .collect(),
        unlinked_findings: session
            .ranked()
            .into_iter()
            .filter(|f| f.status.is_live() && !linked.contains(f.id.as_str()))
            .collect(),
    })
}

#[cfg(test)]
#[path = "recheck_tests.rs"]
mod tests;
