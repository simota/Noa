use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::adapters::{fs, git};
use crate::model::{Artifact, NodeKind};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const INDEX: &str = "bundle.json";
pub const REPORT: &str = "result.json";
pub const REQUEST: &str = "request.md";
pub const CAPTURED_DIFF: &str = "captured_git_diff";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub schema_version: u32,
    pub run_id: String,
    pub node_id: String,
    pub attempt: u32,
    pub kind: NodeKind,
    pub passed: bool,
    pub report_sha256: String,
    pub files: Vec<BundleFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleFile {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

pub struct Attempt<'a> {
    pub run_id: &'a str,
    pub node_id: &'a str,
    pub attempt: u32,
    pub kind: NodeKind,
}

pub fn state_root(repository: &Path) -> Result<PathBuf, String> {
    crate::runner::data_root(&git::repository(repository)?)
}

pub fn run_dir(runs: &Path, run_id: &str) -> Result<PathBuf, String> {
    if !fs::valid_id(run_id) {
        return Err("実行IDが不正です".into());
    }
    Ok(runs.join(run_id))
}

pub fn directory(
    runs: &Path,
    run_id: &str,
    node_id: &str,
    attempt: u32,
) -> Result<PathBuf, String> {
    if !fs::valid_id(node_id) || attempt == 0 {
        return Err("工程・試行の識別子が不正です".into());
    }
    Ok(run_dir(runs, run_id)?
        .join("evidence")
        .join(format!("{node_id}-{attempt}")))
}

pub fn write_bundle(
    runs: &Path,
    attempt: &Attempt,
    request: &Path,
    report: &Artifact,
) -> Result<Bundle, String> {
    let directory = directory(runs, attempt.run_id, attempt.node_id, attempt.attempt)?;
    let report_path = report.path.as_deref().ok_or("報告書のパスがありません")?;
    let report_sha256 = report.data["report_sha256"]
        .as_str()
        .ok_or("報告書の識別子がありません")?;
    let index = directory.join(INDEX);
    if let Some(existing) = read_index(&index)?
        && existing.report_sha256 == report_sha256
    {
        return Ok(existing);
    }
    let passed = report.data["passed"]
        .as_bool()
        .ok_or("報告書の合否がありません")?;
    let results = report_path.parent().ok_or("結果ディレクトリがありません")?;
    let jobs = run_dir(runs, attempt.run_id)?.join("jobs");
    let mut files = vec![
        copy(
            &directory,
            REPORT,
            report_path,
            Some(report_sha256),
            "structured_agent_report",
        )?,
        copy(&directory, REQUEST, request, None, "workflow_request")?,
    ];
    let evidence = report.data["evidence"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for item in evidence {
        let path = Path::new(item["path"].as_str().ok_or("証跡のパスが不正です")?);
        let sha256 = item["sha256"].as_str().ok_or("証跡の識別子がありません")?;
        let source = item["source"].as_str().unwrap_or("agent_report");
        let mut file = if source == CAPTURED_DIFF {
            let inside = plain_relative(
                path.strip_prefix(&jobs)
                    .map_err(|_| "取得した差分が実行のjobsの外にあります")?,
            )?;
            let bytes = read_matching(path, sha256)?;
            entry(format!("../../jobs/{inside}"), &bytes, source)
        } else {
            let inside = plain_relative(
                path.strip_prefix(results)
                    .map_err(|_| "証跡が結果ディレクトリの外にあります")?,
            )?;
            copy(
                &directory,
                &format!("files/{inside}"),
                path,
                Some(sha256),
                source,
            )?
        };
        file.criterion = field(item, "criterion")?;
        file.argv = field(item, "argv")?;
        file.exit_code = field(item, "exit_code")?;
        files.push(file);
    }
    let bundle = Bundle {
        schema_version: SCHEMA_VERSION,
        run_id: attempt.run_id.into(),
        node_id: attempt.node_id.into(),
        attempt: attempt.attempt,
        kind: attempt.kind,
        passed,
        report_sha256: report_sha256.into(),
        files,
    };
    let bytes = serde_json::to_vec_pretty(&bundle).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("証跡の索引が上限を超えます: {}", index.display()));
    }
    fs::atomic_write(&index, &bytes)?;
    Ok(bundle)
}

pub fn read_bundles(runs: &Path, run_id: &str) -> Result<Vec<Bundle>, String> {
    let run = run_dir(runs, run_id)?;
    let evidence = run.join("evidence");
    for directory in [&run, &evidence] {
        match std::fs::symlink_metadata(directory) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "証跡の保存先が通常のディレクトリではありません: {}",
                    directory.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("{}: {error}", directory.display())),
        }
    }
    let entries =
        std::fs::read_dir(&evidence).map_err(|error| format!("{}: {error}", evidence.display()))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            return Err(format!(
                "証跡一覧に通常のディレクトリ以外があります: {}",
                entry.path().display()
            ));
        }
        names.push(entry.file_name());
    }
    names.sort();
    let mut bundles = Vec::new();
    for name in names {
        let directory = evidence.join(&name);
        let Some(mut bundle) = read_index(&directory.join(INDEX))? else {
            continue;
        };
        if bundle.schema_version != SCHEMA_VERSION
            || bundle.run_id != run_id
            || OsStr::new(&format!("{}-{}", bundle.node_id, bundle.attempt)) != name
        {
            return Err(format!(
                "証跡の索引が保存場所と一致しません: {}",
                directory.display()
            ));
        }
        if !bundle
            .files
            .iter()
            .any(|file| file.path == REPORT && file.sha256 == bundle.report_sha256)
        {
            return Err(format!(
                "証跡の索引に報告書がありません: {}",
                directory.display()
            ));
        }
        for file in &mut bundle.files {
            let path = resolve(&run, &directory, file)?;
            let bytes = read_matching(&path, &file.sha256)?;
            if bytes.len() as u64 != file.bytes {
                return Err(format!(
                    "証跡の大きさが索引と異なります: {}",
                    path.display()
                ));
            }
            file.path = path
                .to_str()
                .ok_or("証跡のパスがUTF-8ではありません")?
                .into();
        }
        bundles.push(bundle);
    }
    Ok(bundles)
}

fn read_index(path: &Path) -> Result<Option<Bundle>, String> {
    fs::read(path, MAX_FILE_BYTES)?
        .map(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|e| format!("{} のJSONが不正です: {e}", path.display()))
        })
        .transpose()
}

fn resolve(run: &Path, directory: &Path, file: &BundleFile) -> Result<PathBuf, String> {
    let path = Path::new(&file.path);
    let parts: Vec<Component> = path.components().collect();
    let normal = |part: &Component| matches!(part, Component::Normal(_));
    if !parts.is_empty() && parts.iter().all(normal) {
        return Ok(directory.join(path));
    }
    if file.source == CAPTURED_DIFF
        && parts.len() > 3
        && parts[..3]
            == [
                Component::ParentDir,
                Component::ParentDir,
                Component::Normal(OsStr::new("jobs")),
            ]
        && parts[3..].iter().all(normal)
    {
        return Ok(run.join(parts[2..].iter().collect::<PathBuf>()));
    }
    Err(format!("証跡の場所が束の外を指しています: {}", file.path))
}

fn plain_relative(path: &Path) -> Result<String, String> {
    if path.as_os_str().is_empty()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(format!("証跡の相対パスが不正です: {}", path.display()));
    }
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "証跡のパスがUTF-8ではありません".into())
}

fn read_matching(path: &Path, sha256: &str) -> Result<Vec<u8>, String> {
    let bytes = fs::read(path, MAX_FILE_BYTES)?
        .ok_or_else(|| format!("証跡がありません: {}", path.display()))?;
    if fs::hash(&bytes) != sha256 {
        return Err(format!(
            "証跡の内容が記録したハッシュと異なります: {}",
            path.display()
        ));
    }
    Ok(bytes)
}

fn copy(
    directory: &Path,
    relative: &str,
    from: &Path,
    sha256: Option<&str>,
    source: &str,
) -> Result<BundleFile, String> {
    let bytes = fs::read(from, MAX_FILE_BYTES)?
        .ok_or_else(|| format!("証跡がありません: {}", from.display()))?;
    let file = entry(relative.into(), &bytes, source);
    if sha256.is_some_and(|want| want != file.sha256) {
        return Err(format!(
            "証跡の内容が受領時から変わりました: {}",
            from.display()
        ));
    }
    let destination = directory.join(relative);
    fs::atomic_write(&destination, &bytes)?;
    read_matching(&destination, &file.sha256)?;
    Ok(file)
}

fn entry(path: String, bytes: &[u8], source: &str) -> BundleFile {
    BundleFile {
        path,
        sha256: fs::hash(bytes),
        bytes: bytes.len() as u64,
        source: source.into(),
        criterion: None,
        argv: None,
        exit_code: None,
    }
}

fn field<T: serde::de::DeserializeOwned>(
    item: &serde_json::Value,
    key: &str,
) -> Result<Option<T>, String> {
    serde_json::from_value(item[key].clone()).map_err(|e| format!("証跡の{key}が不正です: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ArtifactKind;

    struct Fixture {
        runs: PathBuf,
        worktree: PathBuf,
        request: PathBuf,
        report: Artifact,
    }

    fn write(path: &Path, bytes: &[u8]) {
        fs::atomic_write(path, bytes).unwrap();
    }

    fn fixture(root: &Path) -> Fixture {
        let runs = root.join("runs");
        let worktree = runs.join("run/verify-1");
        let results = worktree.join(".noa/workflow/verify-1");
        let patch = runs.join("run/jobs/implement-1/changes.patch");
        write(&results.join("result.json"), b"{\"passed\":true}");
        write(&results.join("request.md"), b"# request\n");
        write(&results.join("report.md"), b"verified\n");
        write(&results.join("logs/test.txt"), b"test result: ok\n");
        write(&patch, b"+implemented\n");
        let mut report = Artifact::new(ArtifactKind::Evidence, "target", "verified");
        report.path = Some(results.join("result.json"));
        report.data = serde_json::json!({
            "passed": true,
            "report_sha256": fs::hash(b"{\"passed\":true}"),
            "evidence": [
                {"path": results.join("report.md"), "sha256": fs::hash(b"verified\n")},
                {
                    "path": results.join("logs/test.txt"),
                    "sha256": fs::hash(b"test result: ok\n"),
                    "criterion": "tests pass",
                    "argv": ["cargo", "test"],
                    "exit_code": 0,
                    "source": "agent_report"
                },
                {"path": patch, "sha256": fs::hash(b"+implemented\n"), "source": CAPTURED_DIFF}
            ]
        });
        Fixture {
            runs,
            worktree,
            request: results.join("request.md"),
            report,
        }
    }

    fn written(root: &Path) -> Fixture {
        let fixture = fixture(root);
        write_bundle(
            &fixture.runs,
            &Attempt {
                run_id: "run",
                node_id: "verify",
                attempt: 1,
                kind: NodeKind::Verify,
            },
            &fixture.request,
            &fixture.report,
        )
        .unwrap();
        fixture
    }

    fn canonical_tempdir() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        (directory, root)
    }

    #[test]
    fn a_bundle_survives_removal_of_the_stage_worktree() {
        let (_directory, root) = canonical_tempdir();
        let fixture = written(&root);
        std::fs::remove_dir_all(&fixture.worktree).unwrap();
        fs::plain_dirs(&fixture.runs.join("run/evidence/implement-1")).unwrap();

        let bundles = read_bundles(&fixture.runs, "run").unwrap();
        assert_eq!(bundles.len(), 1);
        let bundle = &bundles[0];
        assert_eq!(
            (bundle.node_id.as_str(), bundle.attempt, bundle.kind),
            ("verify", 1, NodeKind::Verify)
        );
        assert!(bundle.passed);
        let evidence = fixture.runs.join("run/evidence/verify-1");
        let expected = [
            evidence.join("result.json"),
            evidence.join("request.md"),
            evidence.join("files/report.md"),
            evidence.join("files/logs/test.txt"),
            fixture.runs.join("run/jobs/implement-1/changes.patch"),
        ];
        let listed: Vec<PathBuf> = bundle
            .files
            .iter()
            .map(|f| PathBuf::from(&f.path))
            .collect();
        assert_eq!(listed, expected);
        for file in &bundle.files {
            let bytes = std::fs::read(&file.path).unwrap();
            assert_eq!(fs::hash(&bytes), file.sha256, "{}", file.path);
            assert_eq!(bytes.len() as u64, file.bytes);
            assert!(!Path::new(&file.path).starts_with(&fixture.worktree));
        }
        assert_eq!(bundle.files[0].sha256, bundle.report_sha256);
        assert_eq!(bundle.files[3].criterion.as_deref(), Some("tests pass"));
        assert_eq!(
            bundle.files[3].argv,
            Some(vec!["cargo".to_owned(), "test".to_owned()])
        );
        assert_eq!(bundle.files[3].exit_code, Some(0));
    }

    #[test]
    fn bundle_listing_refuses_links_traversal_and_changed_files() {
        let (_directory, root) = canonical_tempdir();
        let fixture = written(&root);
        let evidence = fixture.runs.join("run/evidence/verify-1");
        let report = evidence.join("files/report.md");
        let index = evidence.join(INDEX);
        let saved: Bundle = fs::read_json(&index).unwrap().unwrap();
        read_bundles(&fixture.runs, "run").unwrap();

        let outside = root.join("report.md");
        std::fs::write(&outside, b"verified\n").unwrap();
        std::fs::remove_file(&report).unwrap();
        std::os::unix::fs::symlink(&outside, &report).unwrap();
        assert!(read_bundles(&fixture.runs, "run").is_err());
        std::fs::remove_file(&report).unwrap();
        write(&report, b"verified\n");
        read_bundles(&fixture.runs, "run").unwrap();

        write(&fixture.runs.join("run/other/report.md"), b"verified\n");
        write(&fixture.runs.join("run/jobs/report.md"), b"verified\n");
        for (path, source) in [
            ("../../other/report.md", "agent_report"),
            ("../../other/report.md", CAPTURED_DIFF),
            ("../../jobs/report.md", "agent_report"),
            ("files/../../../other/report.md", "agent_report"),
            (outside.to_str().unwrap(), "agent_report"),
        ] {
            let mut escaping = saved.clone();
            escaping.files[2].path = path.into();
            escaping.files[2].source = source.into();
            fs::write_json(&index, &escaping).unwrap();
            assert!(
                read_bundles(&fixture.runs, "run").is_err(),
                "{path} {source}"
            );
        }
        fs::write_json(&index, &saved).unwrap();
        read_bundles(&fixture.runs, "run").unwrap();

        write(
            &evidence.join("files/logs/test.txt"),
            b"test result: FAILED\n",
        );
        assert!(read_bundles(&fixture.runs, "run").is_err());
    }

    #[test]
    fn bundle_listing_refuses_linked_run_and_evidence_directories() {
        let (_directory, root) = canonical_tempdir();
        let runs = root.join("runs");
        let empty = root.join("empty");
        std::fs::create_dir_all(runs.join("run")).unwrap();
        std::fs::create_dir(&empty).unwrap();
        assert_eq!(read_bundles(&runs, "run").unwrap(), Vec::new());
        let evidence = runs.join("run/evidence");
        for target in [root.join("missing"), empty.clone()] {
            std::os::unix::fs::symlink(&target, &evidence).unwrap();
            assert!(read_bundles(&runs, "run").is_err(), "{}", target.display());
            std::fs::remove_file(&evidence).unwrap();
        }
        std::fs::remove_dir(runs.join("run")).unwrap();
        for target in [root.join("missing"), empty] {
            std::os::unix::fs::symlink(&target, runs.join("run")).unwrap();
            assert!(read_bundles(&runs, "run").is_err(), "{}", target.display());
            std::fs::remove_file(runs.join("run")).unwrap();
        }
        assert_eq!(read_bundles(&runs, "run").unwrap(), Vec::new());
    }

    #[test]
    fn an_index_over_a_mebibyte_round_trips_and_one_over_the_bound_is_refused() {
        let (_directory, root) = canonical_tempdir();
        let mut fixture = fixture(&root);
        let attempt = Attempt {
            run_id: "run",
            node_id: "verify",
            attempt: 1,
            kind: NodeKind::Verify,
        };
        let index = fixture.runs.join("run/evidence/verify-1").join(INDEX);
        fixture.report.data["evidence"][1]["criterion"] =
            serde_json::json!("c".repeat(3 * 1024 * 1024 / 2));
        let first =
            write_bundle(&fixture.runs, &attempt, &fixture.request, &fixture.report).unwrap();
        let size = std::fs::metadata(&index).unwrap().len();
        assert!(
            size > fs::MAX_REPORT_BYTES && size < MAX_FILE_BYTES,
            "{size}"
        );
        let again =
            write_bundle(&fixture.runs, &attempt, &fixture.request, &fixture.report).unwrap();
        assert_eq!(again, first);
        let bundles = read_bundles(&fixture.runs, "run").unwrap();
        assert_eq!(bundles.len(), 1);
        assert_eq!(bundles[0].report_sha256, first.report_sha256);
        assert_eq!(bundles[0].files[3].criterion, first.files[3].criterion);

        std::fs::remove_file(&index).unwrap();
        fixture.report.data["evidence"][1]["criterion"] =
            serde_json::json!("c".repeat(MAX_FILE_BYTES as usize));
        assert!(write_bundle(&fixture.runs, &attempt, &fixture.request, &fixture.report).is_err());
        assert!(!index.exists());
        assert_eq!(read_bundles(&fixture.runs, "run").unwrap(), Vec::new());
    }

    #[test]
    fn a_kept_bundle_is_not_rewritten_and_a_changed_source_is_refused() {
        let (_directory, root) = canonical_tempdir();
        let fixture = written(&root);
        let index = fixture.runs.join("run/evidence/verify-1").join(INDEX);
        let before = std::fs::read(&index).unwrap();
        let attempt = Attempt {
            run_id: "run",
            node_id: "verify",
            attempt: 1,
            kind: NodeKind::Verify,
        };
        write_bundle(&fixture.runs, &attempt, &fixture.request, &fixture.report).unwrap();
        assert_eq!(std::fs::read(&index).unwrap(), before);

        let mut changed = fixture.report.clone();
        changed.data["report_sha256"] = serde_json::json!(fs::hash(b"another report"));
        assert!(write_bundle(&fixture.runs, &attempt, &fixture.request, &changed).is_err());
        assert_eq!(std::fs::read(&index).unwrap(), before);
    }
}
