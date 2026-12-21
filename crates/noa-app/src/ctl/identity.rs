//! Which pane this process runs in when its environment does not say.
//!
//! codex (0.179) runs the shell commands of every TUI in one background
//! server shared by all panes (`daemon_auto_start`). That server holds the
//! `NOA_SURFACE_ID` of the pane that first started it, and
//! `shell_environment_policy.inherit = "core"` drops the variable.

use std::path::{Path, PathBuf};

use noa_ipc::protocol::Panel;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ancestor {
    pub args: Vec<String>,
    pub surface_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Pane(String),
    CodexServer,
    Outside,
}

fn is_codex_server(args: &[String]) -> bool {
    ["app-server", "--managed-daemon"]
        .iter()
        .all(|wanted| args.iter().any(|arg| arg == wanted))
}

/// `ancestors` run from the parent up.
pub(crate) fn origin(
    surface_id: Option<String>,
    ancestors: impl IntoIterator<Item = Ancestor>,
) -> Origin {
    let mut inherited = surface_id;
    for ancestor in ancestors {
        if is_codex_server(&ancestor.args) {
            return match inherited {
                Some(id) if ancestor.surface_id.as_ref() != Some(&id) => Origin::Pane(id),
                _ => Origin::CodexServer,
            };
        }
        inherited = inherited.or(ancestor.surface_id);
    }
    inherited.map_or(Origin::Outside, Origin::Pane)
}

pub(crate) fn of_this_process() -> Origin {
    let procs = noa_pty::ProcSnapshot::capture().procs;
    let mut pid = std::process::id();
    let ancestors = std::iter::from_fn(|| {
        let record = procs
            .iter()
            .find(|record| u32::try_from(record.pid) == Ok(pid))?;
        pid = record.ppid;
        let start = noa_pty::ProcessStart::of(i32::try_from(pid).ok()?).unwrap_or_default();
        Some(Ancestor {
            surface_id: start.var(super::SURFACE_ID_ENV).map(str::to_string),
            args: start.args,
        })
    })
    .take(procs.len());
    origin(std::env::var(super::SURFACE_ID_ENV).ok(), ancestors)
}

const CALLER_ENV: &str = "NOA_CALLER";

fn codex_thread() -> Option<String> {
    std::env::var("CODEX_THREAD_ID").ok()
}

fn assignment(thread: &str) -> String {
    format!("{CALLER_ENV}={thread}")
}

/// What the caller's pane shows while it runs this command: codex shows a
/// command as written, so a command that sets [`CALLER_ENV`] to its session's
/// id in full marks its own pane, however many codex work at once.
pub(crate) fn marker() -> Option<String> {
    let thread = codex_thread()?;
    (std::env::var(CALLER_ENV).ok()? == thread).then(|| assignment(&thread))
}

/// Whether `screen` shows `marker`, which codex wraps at the pane's width.
fn shows(screen: &str, marker: &str) -> bool {
    screen
        .split_whitespace()
        .collect::<String>()
        .contains(marker)
}

/// The surface id of the codex pane whose screen shows `marker`; `None`
/// while none does.
pub(crate) fn marked_pane<E>(
    panels: &[Panel],
    marker: &str,
    mut screen: impl FnMut(u64) -> Result<Option<String>, E>,
) -> Result<Option<Result<String, String>>, E> {
    let mut marked = Vec::new();
    for panel in panels.iter().filter(|panel| runs_codex(panel)) {
        if screen(panel.pane_id.0)?.is_some_and(|text| shows(&text, marker)) {
            marked.push(panel);
        }
    }
    Ok(match marked.as_slice() {
        [] => None,
        [
            Panel {
                surface_id: Some(id),
                ..
            },
        ] => Some(Ok(id.clone())),
        several => {
            let panes: Vec<u64> = several.iter().map(|panel| panel.pane_id.0).collect();
            Some(Err(unclear_message(&candidates_text(&panes), None)))
        }
    })
}

pub(crate) fn unmarked_message() -> String {
    unclear_message("no codex pane shows this command", None)
}

fn runs_codex(panel: &Panel) -> bool {
    let kind = panel.agent.as_ref().and_then(|agent| agent.kind.as_deref());
    kind == Some("codex")
}

/// Where the codex session that runs this process works, from the rollout
/// file codex keeps for it. The process's own directory is the command's,
/// which can be anywhere.
pub(crate) fn codex_session_cwd() -> Option<PathBuf> {
    let thread = codex_thread()?;
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".codex")))?;
    let rollout = find_rollout(&home.join("sessions"), &format!("-{thread}.jsonl"), 3)?;
    rollout_cwd(std::io::BufReader::new(std::fs::File::open(rollout).ok()?))
}

fn find_rollout(dir: &Path, suffix: &str, levels: usize) -> Option<PathBuf> {
    let mut entries = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path());
    if levels == 0 {
        return entries.find(|path| path.to_string_lossy().ends_with(suffix));
    }
    entries.find_map(|path| find_rollout(&path, suffix, levels - 1))
}

fn rollout_cwd(rollout: impl std::io::BufRead) -> Option<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Line {
        #[serde(rename = "type")]
        kind: String,
        payload: Payload,
    }
    #[derive(serde::Deserialize)]
    struct Payload {
        cwd: Option<PathBuf>,
    }
    rollout
        .lines()
        .map_while(Result::ok)
        .filter(|line| line.contains("\"session_meta\"") || line.contains("\"turn_context\""))
        .filter_map(|line| serde_json::from_str::<Line>(&line).ok())
        .filter(|line| matches!(line.kind.as_str(), "session_meta" | "turn_context"))
        .filter_map(|line| line.payload.cwd)
        .last()
}

/// codex started with `-c` or `--no-daemon` runs without the shared server.
fn runs_without_the_server(panel: &Panel) -> bool {
    let argv = panel.spawn.as_ref().map(|spawn| spawn.argv.as_slice());
    let Some([program, args @ ..]) = argv else {
        return false;
    };
    Path::new(program).file_name() == Some("codex".as_ref())
        && args.iter().any(|arg| arg == "-c" || arg == "--no-daemon")
}

/// The surface id of the one codex pane at work, when it is on
/// `session_cwd` (`None`: unknown), or every codex pane that is at work or on
/// that directory. codex's session records name no pane, and a pane's `cwd`
/// is its shell's, so another pane at work can be the caller wherever it is.
pub(crate) fn codex_pane(panels: &[Panel], session_cwd: Option<&Path>) -> Result<String, Vec<u64>> {
    let canonical = |dir: &Path| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.into());
    let session_cwd = session_cwd.map(canonical);
    let on_directory = |panel: &Panel| {
        session_cwd
            .as_ref()
            .is_none_or(|cwd| panel.cwd.is_empty() || canonical(Path::new(&panel.cwd)) == *cwd)
    };
    let idle = |panel: &Panel| {
        let state = panel
            .agent
            .as_ref()
            .and_then(|agent| agent.state.as_deref());
        matches!(state, Some("finished" | "input" | "error"))
    };
    let codex: Vec<&Panel> = panels
        .iter()
        .filter(|panel| runs_codex(panel) && !runs_without_the_server(panel))
        .collect();
    let mut working = codex.iter().filter(|panel| !idle(panel));
    match (working.next(), working.next()) {
        (
            Some(
                panel @ Panel {
                    surface_id: Some(id),
                    ..
                },
            ),
            None,
        ) if on_directory(panel) => Ok(id.clone()),
        _ => Err(codex
            .iter()
            .filter(|panel| !idle(panel) || on_directory(panel))
            .map(|panel| panel.pane_id.0)
            .collect()),
    }
}

/// A codex in a terminal that is not Noa's, which can share the server.
fn is_client_outside_noa(start: &noa_pty::ProcessStart) -> bool {
    let Some((program, args)) = start.args.split_first() else {
        return false;
    };
    let never_a_client = ["app-server", "mcp-server", "-c", "--no-daemon"];
    Path::new(program).file_name() == Some("codex".as_ref())
        && !args
            .iter()
            .any(|arg| never_a_client.contains(&arg.as_str()))
        && start.var(super::SURFACE_ID_ENV).is_none()
}

/// The surface id of the codex pane this process belongs to, or why it
/// cannot be told.
pub(crate) fn own_codex_pane(panels: &[Panel]) -> Result<String, String> {
    let found = codex_pane(panels, codex_session_cwd().as_deref());
    let outside = noa_pty::ProcSnapshot::capture()
        .procs
        .iter()
        .filter_map(|record| noa_pty::ProcessStart::of(record.pid))
        .any(|start| is_client_outside_noa(&start));
    let why = match found {
        Ok(id) if !outside => return Ok(id),
        Ok(_) => "a codex outside Noa can be its caller too".to_string(),
        Err(candidates) => candidates_text(&candidates),
    };
    Err(unclear_message(&why, codex_thread().as_deref()))
}

fn candidates_text(candidates: &[u64]) -> String {
    if candidates.is_empty() {
        return "no codex pane is on its directory".to_string();
    }
    let panes: Vec<String> = candidates.iter().map(u64::to_string).collect();
    format!("the codex panes {} do not single out one", panes.join(", "))
}

fn unclear_message(why: &str, thread: Option<&str>) -> String {
    let remedy = match thread {
        Some(thread) => format!(
            "Run it again in a shell command that begins with `export {};`, written out like \
             that: +ctl finds the pane that shows it",
            assignment(thread)
        ),
        None => "Start codex with `codex --no-daemon` in the pane that orchestrates".to_string(),
    };
    format!(
        "cannot tell which pane this command belongs to: codex ran it in its shared background \
         server, and {why}. {remedy}."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ancestor(args: &[&str], surface_id: Option<&str>) -> Ancestor {
        Ancestor {
            args: args.iter().map(|arg| arg.to_string()).collect(),
            surface_id: surface_id.map(str::to_string),
        }
    }

    fn server(surface_id: Option<&str>) -> Ancestor {
        let args = [
            "codex",
            "app-server",
            "--listen",
            "unix://",
            "--managed-daemon",
        ];
        ancestor(&args, surface_id)
    }

    fn pane(id: &str) -> Origin {
        Origin::Pane(id.to_string())
    }

    #[test]
    fn a_dropped_surface_id_comes_from_the_nearest_ancestor_that_has_one() {
        let chain = [
            ancestor(&["zsh"], None),
            ancestor(&["codex"], Some("0x2")),
            ancestor(&["Noa"], Some("0x1")),
        ];
        assert_eq!(origin(None, chain.clone()), pane("0x2"));
        assert_eq!(origin(Some("0x3".into()), chain), pane("0x3"));
        assert_eq!(origin(None, [ancestor(&["zsh"], None)]), Origin::Outside);
        assert_eq!(origin(Some("0x3".into()), []), pane("0x3"));
    }

    #[test]
    fn the_surface_id_of_codexs_shared_server_is_not_this_pane() {
        assert_eq!(origin(None, [server(Some("0x9"))]), Origin::CodexServer);
        assert_eq!(origin(None, [server(None)]), Origin::CodexServer);
        assert_eq!(
            origin(Some("0x9".into()), [server(Some("0x9"))]),
            Origin::CodexServer
        );
        assert_eq!(
            origin(Some("0x3".into()), [server(Some("0x9"))]),
            pane("0x3")
        );
        let app = ancestor(&["codex", "app-server"], None);
        assert_eq!(origin(None, [app]), Origin::Outside);
    }

    fn panel(id: u64, kind: &str, state: &str, cwd: &str, parent: Option<&str>) -> Panel {
        serde_json::from_value(serde_json::json!({
            "paneId": id.to_string(), "surfaceId": format!("0x{id}"),
            "agent": {"kind": kind, "seq": 1, "state": state},
            "parentPaneId": parent, "cwd": cwd, "attention": false, "busy": true,
            "name": "p", "preview": [], "windowGroupId": "1", "windowId": "1",
        }))
        .unwrap()
    }

    #[test]
    fn the_codex_pane_is_the_only_working_one_and_on_the_sessions_directory() {
        let panels = [
            panel(1, "claude", "running", "/r/a", None),
            panel(2, "codex", "running", "/r/a", None),
            panel(3, "codex", "finished", "/r/b", None),
        ];
        let find = |cwd: &str| codex_pane(&panels, Some(Path::new(cwd)));
        assert_eq!(find("/r/a"), Ok("0x2".to_string()));
        assert_eq!(find("/r/b"), Err(vec![2, 3]));
        assert_eq!(find("/r/a/src"), Err(vec![2]));
        assert_eq!(codex_pane(&panels, None), Ok("0x2".to_string()));
        assert_eq!(codex_pane(&panels[..1], None), Err(vec![]));
    }

    // Noa lists no cwd for a tab that started codex without a shell.
    #[test]
    fn a_codex_pane_without_a_directory_can_be_on_any() {
        let unknown = panel(1, "codex", "running", "", None);
        let here = panel(2, "codex", "running", "/r", None);
        let cwd = Some(Path::new("/r"));
        assert_eq!(
            codex_pane(std::slice::from_ref(&unknown), cwd),
            Ok("0x1".to_string())
        );
        assert_eq!(codex_pane(&[unknown, here], cwd), Err(vec![1, 2]));
    }

    #[test]
    fn two_codex_panes_on_one_directory_are_told_apart_only_by_working() {
        let idle = panel(1, "codex", "finished", "/r", None);
        let working = panel(2, "codex", "running", "/r", None);
        let other = panel(3, "codex", "running", "/r", None);
        let cwd = Some(Path::new("/r"));
        assert_eq!(
            codex_pane(&[idle.clone(), working.clone()], cwd),
            Ok("0x2".to_string())
        );
        assert_eq!(
            codex_pane(&[idle.clone(), working, other], cwd),
            Err(vec![1, 2, 3])
        );
        assert_eq!(codex_pane(&[idle.clone(), idle], cwd), Err(vec![1, 1]));
        assert!(candidates_text(&[1, 2]).contains("panes 1, 2"));
        assert!(candidates_text(&[]).contains("no codex pane"));
    }

    #[test]
    fn a_shell_that_inherited_the_shared_servers_id_does_not_hide_the_server() {
        let chain = [
            ancestor(&["bash"], Some("0x9")),
            server(Some("0x9")),
            ancestor(&["Noa"], None),
        ];
        assert_eq!(
            origin(Some("0x9".into()), chain.clone()),
            Origin::CodexServer
        );
        assert_eq!(origin(None, chain), Origin::CodexServer);
        let set = [ancestor(&["bash"], Some("0x3")), server(Some("0x9"))];
        assert_eq!(origin(None, set), pane("0x3"));
    }

    fn spawned(mut panel: Panel, argv: &[&str]) -> Panel {
        let argv = argv.iter().map(|arg| arg.to_string()).collect();
        panel.spawn = Some(noa_ipc::protocol::PanelSpawn {
            argv,
            started_at: 1,
        });
        panel
    }

    #[test]
    fn a_worker_on_the_shared_server_is_not_taken_for_the_users_codex() {
        let user = panel(1, "codex", "running", "/r", None);
        let worker = panel(2, "codex", "running", "/r", Some("7"));
        let cwd = Some(Path::new("/r"));
        for argv in [
            &["/bin/sh", "-lc", "exec codex \"$NOA_TASKS_PROMPT\""][..],
            &["npx", "@openai/codex"],
        ] {
            let worker = spawned(worker.clone(), argv);
            assert_eq!(
                codex_pane(&[user.clone(), worker.clone()], cwd),
                Err(vec![1, 2])
            );
            assert_eq!(codex_pane(&[worker], cwd), Ok("0x2".to_string()));
        }
        let own_server = [
            "codex",
            "-c",
            "shell_environment_policy.set.NOA_BIN=\"/Noa\"",
        ];
        let worker = spawned(worker, &own_server);
        assert_eq!(codex_pane(&[user, worker], cwd), Ok("0x1".to_string()));
    }

    #[test]
    fn an_idle_codex_pane_never_stands_in_for_the_working_one() {
        let working = panel(1, "codex", "running", "/r", None);
        let idle = panel(2, "codex", "finished", "/r/sub", None);
        let unknown = panel(3, "codex", "finished", "", None);
        assert!(codex_pane(&[working.clone(), idle], Some(Path::new("/r/sub"))).is_err());
        assert!(codex_pane(&[working, unknown], Some(Path::new("/r-wt/x"))).is_err());
    }

    #[test]
    fn a_sessions_directory_is_the_one_of_its_latest_turn() {
        let rollout = concat!(
            r#"{"type":"session_meta","payload":{"id":"t","cwd":"/first"}}"#,
            "\n",
            r#"{"type":"turn_context","payload":{"cwd":"/latest"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"cwd":"/no","text":"\"turn_context\""}}"#,
            "\n",
        );
        assert_eq!(rollout_cwd(rollout.as_bytes()), Some("/latest".into()));
        assert_eq!(rollout_cwd(&b"{}\n"[..]), None);
    }

    #[test]
    fn a_rollout_is_found_under_its_day_by_thread() {
        let base = std::env::temp_dir().join(format!("noa-rollout-{}", std::process::id()));
        let day = base.join("2026/12/21");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::create_dir_all(base.join("2026/12/20")).unwrap();
        let path = day.join("rollout-2026-12-21T22-27-33-t1.jsonl");
        std::fs::write(&path, "").unwrap();
        assert_eq!(find_rollout(&base, "-t1.jsonl", 3), Some(path));
        assert_eq!(find_rollout(&base, "-t2.jsonl", 3), None);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_working_codex_pane_on_another_directory_can_be_the_caller() {
        // `codex -C /r/b` typed into a shell on /r/a: Noa lists the shell's cwd.
        let caller = panel(1, "codex", "running", "/r/a", None);
        let other = panel(2, "codex", "running", "/r/b", None);
        let cwd = Some(Path::new("/r/b"));
        assert_eq!(codex_pane(&[caller, other], cwd), Err(vec![1, 2]));
    }

    #[test]
    fn a_codex_in_another_terminal_can_share_the_server() {
        let client = |args: &[&str], env: &[&str]| {
            let owned = |list: &[&str]| list.iter().map(|item| item.to_string()).collect();
            is_client_outside_noa(&noa_pty::ProcessStart {
                args: owned(args),
                env: owned(env),
            })
        };
        assert!(client(&["/opt/bin/codex", "fix it"], &["TERM=xterm"]));
        assert!(!client(&["codex", "fix it"], &["NOA_SURFACE_ID=0x1"]));
        assert!(!client(&["codex", "-c", "a=1"], &[]));
        assert!(!client(&["codex", "--no-daemon"], &[]));
        assert!(!client(&["codex", "app-server"], &[]));
        assert!(!client(&["codex-code-mode-host"], &[]));
        assert!(!client(&[], &[]));
    }

    #[test]
    fn working_codex_panes_are_told_apart_by_the_session_id_on_their_screens() {
        let panels = [
            panel(1, "codex", "running", "/r", None),
            panel(2, "codex", "running", "/r", None),
            panel(3, "claude", "running", "/r", None),
        ];
        let marker = assignment("01a2-7af3-t2");
        let find = |screens: [&str; 3]| {
            marked_pane(&panels, &marker, |pane| {
                Ok::<_, ()>(Some(screens[pane as usize - 1].to_string()))
            })
            .unwrap()
        };
        let mine = "  $ export NOA_CALLER=01a2-7a\n    f3-t2; noa self";
        let other = "  $ export NOA_CALLER=01a2-7af3-t1; noa self";
        assert_eq!(find([other, mine, ""]), Some(Ok("0x2".to_string())));
        assert_eq!(find([other, "01a2-7af3-t2", mine]), None);
        let both = find([mine, mine, ""]).unwrap().unwrap_err();
        assert!(both.contains("panes 1, 2"), "{both}");
        assert!(both.contains("--no-daemon"), "{both}");
    }

    #[test]
    fn an_unclear_pane_comes_with_the_command_that_clears_it() {
        let message = unclear_message("x", Some("t1"));
        assert!(message.contains("`export NOA_CALLER=t1;`"), "{message}");
        assert!(unclear_message("x", None).contains("codex --no-daemon"));
    }
}
