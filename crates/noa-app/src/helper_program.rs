//! Start a noa-gpui widget program (`widgets/<crate>`, with its own event
//! loop) beside Noa: the agent dashboard (`agent-dashboard.open`), the repo
//! browser (`repo-browser.open`), the web preview (`web-preview.open`) and the
//! mobile preview (`mobile-preview.open`), which are one program, the
//! discussion (`discussion.open`), the competition
//! (`competition.open`), the review (`review.open`), the verify
//! (`verify.open`), the tasks (`tasks.open`), the scaffold
//! (`scaffold.open`), the workflow editor (`workflow.open`), Ember
//! (`ember.open`) and the agent
//! usage (`agent-usage.open`). Each runs as a process of its own. Helpers that
//! inspect live panes use Noa's control server; local views can open without
//! it. Repository-oriented helpers receive the focused pane's
//! directory, including the workflow editor and the declarative widget host.

use std::ffi::OsString;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use noa_remote::device::DeviceName;

/// A widget program Noa can start.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HelperProgram {
    /// The name toasts use.
    pub title: &'static str,
    /// Its file name in `Noa.app`'s Helpers. macOS names a bare executable's
    /// process after its file in the menu bar and Dock, so the bundle ships
    /// it under the product name, not the crate's binary name.
    pub bundled: &'static str,
    /// The binary `cargo build` makes, and the directory under `widgets/`
    /// whose `target` holds it.
    pub crate_name: &'static str,
}

pub(crate) const AGENT_DASHBOARD: HelperProgram = HelperProgram {
    title: "Agent Dashboard",
    bundled: "Noa Agent Dashboard",
    crate_name: "agent-dashboard",
};

pub(crate) const REPO_BROWSER: HelperProgram = HelperProgram {
    title: "Repo Browser",
    bundled: "Noa Repo Browser",
    crate_name: "repo-browser",
};

pub(crate) const WEB_PREVIEW: HelperProgram = HelperProgram {
    title: "Web Preview",
    bundled: "Noa Web Preview",
    crate_name: "web-preview",
};

pub(crate) const MOBILE_PREVIEW: HelperProgram = HelperProgram {
    title: "Mobile Preview",
    bundled: "Noa Mobile Preview",
    crate_name: "web-preview",
};
const MOBILE_FLAG: &str = "--mobile";
const WEB_PREVIEW_CONTROL: &str = "web-preview-control";
const HOST_NOA_VARIABLE: &str = "NOA_WEB_PREVIEW_HOST_NOA";

pub(crate) const DISCUSSION: HelperProgram = HelperProgram {
    title: "Discussion",
    bundled: "Noa Discussion",
    crate_name: "discussion",
};

pub(crate) const COMPETITION: HelperProgram = HelperProgram {
    title: "Competition",
    bundled: "Noa Competition",
    crate_name: "competition",
};

pub(crate) const REVIEW: HelperProgram = HelperProgram {
    title: "Review",
    bundled: "Noa Review",
    crate_name: "review",
};

pub(crate) const VERIFY: HelperProgram = HelperProgram {
    title: "Verify",
    bundled: "Noa Verify",
    crate_name: "verify",
};

pub(crate) const TASKS: HelperProgram = HelperProgram {
    title: "Tasks",
    bundled: "Noa Tasks",
    crate_name: "tasks",
};

pub(crate) const SCAFFOLD: HelperProgram = HelperProgram {
    title: "Scaffold",
    bundled: "Noa Scaffold",
    crate_name: "scaffold",
};

pub(crate) const WORKFLOW: HelperProgram = HelperProgram {
    title: "Workflow",
    bundled: "Noa Workflow",
    crate_name: "workflow",
};

pub(crate) const EMBER: HelperProgram = HelperProgram {
    title: "Ember",
    bundled: "Noa Ember",
    crate_name: "ember",
};

pub(crate) const WIDGET_HOST: HelperProgram = HelperProgram {
    title: "Repository Widgets",
    bundled: "Noa Widget Host",
    crate_name: "widget-host",
};

pub(crate) const AGENT_USAGE: HelperProgram = HelperProgram {
    title: "Agent Usage",
    bundled: "Noa Agent Usage",
    crate_name: "agent-usage",
};

/// What `helper` is started with, given the working directory of the
/// focused pane (local, an existing directory, as `App::focused_pane_cwd`
/// gives it): repository-oriented helpers take it as `--repo=`, the place
/// their start views offer first. Repo Browser also uses it as its local
/// worktree anchor when the control server is unavailable.
pub(crate) fn launch_args(helper: HelperProgram, focused_cwd: Option<&str>) -> Vec<String> {
    let mut args = Vec::new();
    if helper.bundled == MOBILE_PREVIEW.bundled {
        args.push(MOBILE_FLAG.to_owned());
    }
    match focused_cwd {
        Some(cwd)
            if (helper.crate_name == REVIEW.crate_name
                || helper.crate_name == REPO_BROWSER.crate_name
                || helper.crate_name == WEB_PREVIEW.crate_name
                || helper.crate_name == VERIFY.crate_name
                || helper.crate_name == TASKS.crate_name
                || helper.crate_name == SCAFFOLD.crate_name
                || helper.crate_name == WORKFLOW.crate_name
                || helper.crate_name == EMBER.crate_name
                || helper.crate_name == WIDGET_HOST.crate_name)
                && Path::new(cwd).is_absolute() =>
        {
            args.push(format!("--repo={cwd}"));
        }
        _ => {}
    }
    args
}

/// How much of the program's stderr is kept to say why it exited.
const STDERR_TAIL: usize = 4096;

/// Locate the trusted, installed host. Repository manifests never supply an
/// executable path. A shared Cargo target directory is also supported while
/// developing the CLI and host together.
pub(crate) fn program_path(helper: HelperProgram) -> Result<PathBuf, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let helpers = exe_dir.as_deref().and_then(helpers_dir);
    locate(helper, helpers.as_deref(), &dev_build_dirs(helper))
        .or_else(|| {
            if cfg!(debug_assertions) && helper.crate_name == WIDGET_HOST.crate_name {
                exe_dir
                    .map(|dir| dir.join(helper.crate_name))
                    .filter(|path| path.is_file())
            } else {
                None
            }
        })
        .ok_or_else(|| {
            format!(
                "{} is not installed (build widgets/{})",
                helper.title, helper.crate_name
            )
        })
}

pub(crate) fn web_preview_control() -> Result<PathBuf, String> {
    web_preview_control_beside(&program_path(WEB_PREVIEW)?)
}

fn web_preview_control_beside(web_preview: &Path) -> Result<PathBuf, String> {
    let control = web_preview.with_file_name(WEB_PREVIEW_CONTROL);
    if !control.is_file() {
        return Err(format!("{} is not installed", control.display()));
    }
    Ok(control)
}

pub(crate) fn bridge_command(control: &Path, directory: &Path) -> Command {
    let mut flag = OsString::from("--dir=");
    flag.push(directory);
    let mut command = Command::new(control);
    command.arg("bridge").arg(flag);
    command
}

pub(crate) fn bridge_refusal(problem: &str) -> Vec<u8> {
    format!(
        "{}\n",
        serde_json::json!({ "version": 1, "error": problem })
    )
    .into_bytes()
}

pub(crate) fn far_web_preview_command(
    web_preview: &Path,
    socket: &Path,
    host: &DeviceName,
    host_noa: &Path,
) -> Command {
    let mut flag = OsString::from("--far=");
    flag.push(socket);
    let mut command = Command::new(web_preview);
    command
        .arg(flag)
        .arg(format!("--host={host}"))
        .env(HOST_NOA_VARIABLE, host_noa);
    command
}

/// Start `helper` as found by [`locate`]. `Err` says why it could not be
/// started; `on_failure` is called (on another thread) with why it exited, if
/// it ends unsuccessfully.
pub(crate) fn open(
    helper: HelperProgram,
    args: &[String],
    on_failure: impl FnOnce(String) + Send + 'static,
) -> Result<(), String> {
    let mut command = Command::new(program_path(helper)?);
    configure_ember_owner(helper, &mut command);
    command.args(args);
    start(helper, command, home().as_deref(), |failure| {
        if let Some(message) = failure {
            on_failure(message);
        }
    })
}

pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub(crate) fn start(
    helper: HelperProgram,
    mut command: Command,
    home: Option<&Path>,
    on_end: impl FnOnce(Option<String>) + Send + 'static,
) -> Result<(), String> {
    let HelperProgram {
        title, crate_name, ..
    } = helper;
    let program = PathBuf::from(command.get_program());
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(home) = home {
        command.current_dir(home);
    }
    let mut child = command.spawn().map_err(|err| {
        log::error!("{crate_name}: could not start {}: {err}", program.display());
        format!("Could not start {title}: {err}")
    })?;
    log::info!(
        "{crate_name}: started {} (pid {})",
        program.display(),
        child.id()
    );
    let stderr = child.stderr.take();
    std::thread::Builder::new()
        .name(format!("{crate_name}-reaper"))
        .spawn(move || {
            let tail = stderr.map(read_tail).unwrap_or_default();
            let status = child.wait();
            let failure = status.ok().and_then(|it| exit_message(title, it, &tail));
            if let Some(message) = &failure {
                log::error!("{crate_name}: {message}");
            }
            on_end(failure);
        })
        .map_err(|err| format!("Could not watch {title}: {err}"))?;
    Ok(())
}

/// The service inherits this from its UI so it can stop scheduling when the
/// Noa process that opened it exits. Other helpers retain their environment.
fn configure_ember_owner(helper: HelperProgram, command: &mut Command) {
    if helper.crate_name == EMBER.crate_name {
        command.env("NOA_EMBER_OWNER_PID", std::process::id().to_string());
    }
}

/// Where an installed Noa keeps its helpers, given the directory of Noa's
/// executable. On macOS, `Contents/Helpers` of the app bundle whose
/// `Contents/MacOS` holds Noa: helpers outside `Contents/MacOS` do not take
/// Noa.app as their main bundle, so the program gets no `com.simota.noa`
/// identity of its own. Elsewhere, `<prefix>/libexec/noa` beside the
/// `<prefix>/bin` that holds Noa (where `scripts/package-linux.sh` and its
/// `install.sh` put them).
fn helpers_dir(exe_dir: &Path) -> Option<PathBuf> {
    let prefix = exe_dir.parent()?;
    Some(if cfg!(target_os = "macos") {
        prefix.join("Helpers")
    } else {
        prefix.join("libexec").join("noa")
    })
}

/// Reads `stream` to its end, keeping only the last [`STDERR_TAIL`] bytes.
fn read_tail(mut stream: impl Read) -> Vec<u8> {
    let mut tail = Vec::new();
    let mut chunk = [0u8; 1024];
    while let Ok(n) = stream.read(&mut chunk) {
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&chunk[..n]);
        if tail.len() > STDERR_TAIL {
            tail.drain(..tail.len() - STDERR_TAIL);
        }
    }
    tail
}

/// Why the program ended, when it did not end cleanly: its status and the
/// last line it wrote to stderr.
fn exit_message(title: &str, status: ExitStatus, stderr_tail: &[u8]) -> Option<String> {
    if status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(stderr_tail);
    let last = text.lines().map(str::trim).rfind(|line| !line.is_empty());
    Some(match last {
        Some(line) => {
            let line: String = line.chars().take(200).collect();
            format!("{title} exited ({status}): {line}")
        }
        None => format!("{title} exited ({status})"),
    })
}

/// `helper` under its bundled name in `helpers` (see [`helpers_dir`]), else the first of `dev_dirs` that holds one.
fn locate(helper: HelperProgram, helpers: Option<&Path>, dev_dirs: &[PathBuf]) -> Option<PathBuf> {
    helpers
        .map(|dir| dir.join(helper.bundled))
        .into_iter()
        .chain(dev_dirs.iter().map(|dir| dir.join(helper.crate_name)))
        .find(|path| path.is_file())
}

/// The program crate's own target directories in this checkout, the one
/// matching Noa's build profile first.
fn dev_build_dirs(helper: HelperProgram) -> Vec<PathBuf> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../widgets")
        .join(helper.crate_name)
        .join("target");
    let profiles = if cfg!(debug_assertions) {
        ["debug", "release"]
    } else {
        ["release", "debug"]
    };
    profiles
        .iter()
        .map(|profile| target.join(profile))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = format!("noa-dashboard-{name}-{:032x}", rand::random::<u128>());
        let dir = std::env::temp_dir().join(dir);
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn the_bundled_dashboard_wins_over_a_dev_build() {
        let exe_dir = scratch_dir("exe");
        let dev = scratch_dir("dev");
        std::fs::write(exe_dir.join(AGENT_DASHBOARD.bundled), "").unwrap();
        std::fs::write(dev.join(AGENT_DASHBOARD.crate_name), "").unwrap();
        assert_eq!(
            locate(AGENT_DASHBOARD, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join(AGENT_DASHBOARD.bundled))
        );
        let _ = std::fs::remove_dir_all(&exe_dir);
        let _ = std::fs::remove_dir_all(&dev);
    }

    #[test]
    fn a_dev_build_is_used_when_none_is_bundled_and_none_is_found_without_either() {
        let exe_dir = scratch_dir("bare-exe");
        let missing = scratch_dir("missing");
        let dev = scratch_dir("dev-only");
        std::fs::write(dev.join(AGENT_DASHBOARD.crate_name), "").unwrap();
        assert_eq!(
            locate(
                AGENT_DASHBOARD,
                Some(&exe_dir),
                &[missing.clone(), dev.clone()]
            ),
            Some(dev.join(AGENT_DASHBOARD.crate_name))
        );
        assert_eq!(
            locate(
                AGENT_DASHBOARD,
                Some(&exe_dir),
                std::slice::from_ref(&missing)
            ),
            None
        );
        assert_eq!(locate(AGENT_DASHBOARD, None, &[]), None);
        for dir in [exe_dir, missing, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn the_dev_build_dirs_are_each_programs_own_crate_target_dirs() {
        for helper in [
            AGENT_DASHBOARD,
            REPO_BROWSER,
            WEB_PREVIEW,
            DISCUSSION,
            COMPETITION,
            REVIEW,
            VERIFY,
            AGENT_USAGE,
            TASKS,
            SCAFFOLD,
            WORKFLOW,
            EMBER,
            WIDGET_HOST,
        ] {
            let dirs = dev_build_dirs(helper);
            assert_eq!(dirs.len(), 2);
            let crate_dir = format!("widgets/{}/target", helper.crate_name);
            // The profile this build was made in comes first.
            let (first, second) = if cfg!(debug_assertions) {
                ("debug", "release")
            } else {
                ("release", "debug")
            };
            assert!(
                dirs[0].ends_with(format!("{crate_dir}/{first}")),
                "{dirs:?}"
            );
            assert!(
                dirs[1].ends_with(format!("{crate_dir}/{second}")),
                "{dirs:?}"
            );
            assert!(
                dirs[0]
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("Cargo.toml")
                    .is_file(),
                "{dirs:?}"
            );
        }
    }

    #[test]
    fn scaffold_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("scaffold-exe");
        let dev = scratch_dir("scaffold-dev");
        assert_eq!(
            locate(SCAFFOLD, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(dev.join("scaffold"), "").unwrap();
        assert_eq!(
            locate(SCAFFOLD, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("scaffold"))
        );
        std::fs::write(exe_dir.join("Noa Scaffold"), "").unwrap();
        assert_eq!(
            locate(SCAFFOLD, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Scaffold"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn workflow_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("workflow-exe");
        let dev = scratch_dir("workflow-dev");
        assert_eq!(
            locate(WORKFLOW, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(dev.join("workflow"), "").unwrap();
        assert_eq!(
            locate(WORKFLOW, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("workflow"))
        );
        std::fs::write(exe_dir.join("Noa Workflow"), "").unwrap();
        assert_eq!(
            locate(WORKFLOW, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Workflow"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn ember_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("ember-exe");
        let dev = scratch_dir("ember-dev");
        assert_eq!(
            locate(EMBER, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(dev.join("ember"), "").unwrap();
        assert_eq!(
            locate(EMBER, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("ember"))
        );
        std::fs::write(exe_dir.join("Noa Ember"), "").unwrap();
        assert_eq!(
            locate(EMBER, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Ember"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn only_ember_receives_the_noa_owner_pid() {
        let mut ember = Command::new("ember");
        configure_ember_owner(EMBER, &mut ember);
        assert_eq!(
            ember
                .get_envs()
                .find(|(key, _)| *key == "NOA_EMBER_OWNER_PID")
                .and_then(|(_, value)| value)
                .and_then(|value| value.to_str()),
            Some(std::process::id().to_string().as_str())
        );
        let mut tasks = Command::new("tasks");
        configure_ember_owner(TASKS, &mut tasks);
        assert_eq!(tasks.get_envs().count(), 0);
    }

    #[test]
    fn ac28_tasks_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("tasks-exe");
        let dev = scratch_dir("tasks-dev");
        assert_eq!(
            locate(TASKS, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(dev.join("tasks"), "").unwrap();
        assert_eq!(
            locate(TASKS, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("tasks"))
        );
        std::fs::write(exe_dir.join("Noa Tasks"), "").unwrap();
        assert_eq!(
            locate(TASKS, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Tasks"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn verify_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("verify-exe");
        let dev = scratch_dir("verify-dev");
        std::fs::write(dev.join(REVIEW.crate_name), "").unwrap();
        assert_eq!(
            locate(VERIFY, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(dev.join("verify"), "").unwrap();
        assert_eq!(
            locate(VERIFY, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("verify"))
        );
        std::fs::write(exe_dir.join("Noa Review"), "").unwrap();
        assert_eq!(
            locate(VERIFY, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("verify"))
        );
        std::fs::write(exe_dir.join("Noa Verify"), "").unwrap();
        assert_eq!(
            locate(VERIFY, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Verify"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn repo_browser_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("browser-exe");
        let dev = scratch_dir("browser-dev");
        std::fs::write(dev.join(AGENT_DASHBOARD.crate_name), "").unwrap();
        assert_eq!(
            locate(REPO_BROWSER, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(dev.join("repo-browser"), "").unwrap();
        assert_eq!(
            locate(REPO_BROWSER, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("repo-browser"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn discussion_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("discussion-exe");
        let dev = scratch_dir("discussion-dev");
        std::fs::write(dev.join(REPO_BROWSER.crate_name), "").unwrap();
        assert_eq!(
            locate(DISCUSSION, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(exe_dir.join("Noa Discussion"), "").unwrap();
        std::fs::write(dev.join("discussion"), "").unwrap();
        assert_eq!(
            locate(DISCUSSION, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Discussion"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn competition_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("competition-exe");
        let dev = scratch_dir("competition-dev");
        std::fs::write(dev.join(DISCUSSION.crate_name), "").unwrap();
        assert_eq!(
            locate(COMPETITION, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(exe_dir.join("Noa Competition"), "").unwrap();
        std::fs::write(dev.join("competition"), "").unwrap();
        assert_eq!(
            locate(COMPETITION, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Competition"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn review_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("review-exe");
        let dev = scratch_dir("review-dev");
        std::fs::write(dev.join(COMPETITION.crate_name), "").unwrap();
        assert_eq!(
            locate(REVIEW, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(dev.join("review"), "").unwrap();
        assert_eq!(
            locate(REVIEW, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("review"))
        );
        std::fs::write(exe_dir.join("Noa Review"), "").unwrap();
        assert_eq!(
            locate(REVIEW, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Review"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn agent_usage_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("agent-usage-exe");
        let dev = scratch_dir("agent-usage-dev");
        std::fs::write(dev.join(REVIEW.crate_name), "").unwrap();
        assert_eq!(
            locate(AGENT_USAGE, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(dev.join("agent-usage"), "").unwrap();
        assert_eq!(
            locate(AGENT_USAGE, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("agent-usage"))
        );
        std::fs::write(exe_dir.join("Noa Agent Usage"), "").unwrap();
        assert_eq!(
            locate(AGENT_USAGE, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Agent Usage"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn repository_helpers_are_given_the_focused_panes_directory() {
        for helper in [
            REPO_BROWSER,
            WEB_PREVIEW,
            REVIEW,
            VERIFY,
            TASKS,
            SCAFFOLD,
            WORKFLOW,
            EMBER,
            WIDGET_HOST,
        ] {
            assert_eq!(
                launch_args(helper, Some("/Users/me/src/noa")),
                ["--repo=/Users/me/src/noa"],
                "{}",
                helper.crate_name
            );
            assert!(
                launch_args(helper, None).is_empty(),
                "{}",
                helper.crate_name
            );
            assert!(
                launch_args(helper, Some("relative/dir")).is_empty(),
                "{}",
                helper.crate_name
            );
        }
        for helper in [AGENT_DASHBOARD, DISCUSSION, COMPETITION, AGENT_USAGE] {
            assert!(
                launch_args(helper, Some("/Users/me/src/noa")).is_empty(),
                "{}",
                helper.crate_name
            );
            assert!(
                launch_args(helper, None).is_empty(),
                "{}",
                helper.crate_name
            );
        }
    }

    #[test]
    fn repo_browser_receives_the_focused_worktree_as_one_argument() {
        for cwd in ["/Users/me/src/noa", "/repo with spaces/日本語;literal"] {
            assert_eq!(
                launch_args(REPO_BROWSER, Some(cwd)),
                [format!("--repo={cwd}")]
            );
        }
        for cwd in [None, Some(""), Some("relative/dir")] {
            assert!(launch_args(REPO_BROWSER, cwd).is_empty());
        }
    }

    #[test]
    fn web_preview_receives_the_focused_directory_as_one_argument() {
        for cwd in ["/Users/me/src/noa", "/repo with spaces/日本語;literal"] {
            assert_eq!(
                launch_args(WEB_PREVIEW, Some(cwd)),
                [format!("--repo={cwd}")]
            );
        }
        for cwd in [None, Some(""), Some("relative/dir")] {
            assert!(launch_args(WEB_PREVIEW, cwd).is_empty());
        }
    }

    #[test]
    fn mobile_preview_is_the_web_previews_program_told_to_show_a_device() {
        assert_eq!(
            launch_args(MOBILE_PREVIEW, Some("/repo")),
            ["--mobile", "--repo=/repo"]
        );
        for cwd in [None, Some("relative/dir")] {
            assert_eq!(launch_args(MOBILE_PREVIEW, cwd), ["--mobile"]);
        }
        let exe_dir = scratch_dir("mobile-preview-exe");
        let dev = scratch_dir("mobile-preview-dev");
        std::fs::write(dev.join("web-preview"), "").unwrap();
        std::fs::write(exe_dir.join("Noa Web Preview"), "").unwrap();
        let found = || locate(MOBILE_PREVIEW, Some(&exe_dir), std::slice::from_ref(&dev));
        assert_eq!(found(), Some(dev.join("web-preview")));
        std::fs::write(exe_dir.join("Noa Mobile Preview"), "").unwrap();
        assert_eq!(found(), Some(exe_dir.join("Noa Mobile Preview")));
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn web_preview_is_found_by_its_own_binary_name() {
        let exe_dir = scratch_dir("web-preview-exe");
        let dev = scratch_dir("web-preview-dev");
        std::fs::write(dev.join(REPO_BROWSER.crate_name), "").unwrap();
        assert_eq!(
            locate(WEB_PREVIEW, Some(&exe_dir), std::slice::from_ref(&dev)),
            None
        );
        std::fs::write(dev.join("web-preview"), "").unwrap();
        assert_eq!(
            locate(WEB_PREVIEW, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(dev.join("web-preview"))
        );
        std::fs::write(exe_dir.join("Noa Web Preview"), "").unwrap();
        assert_eq!(
            locate(WEB_PREVIEW, Some(&exe_dir), std::slice::from_ref(&dev)),
            Some(exe_dir.join("Noa Web Preview"))
        );
        for dir in [exe_dir, dev] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn the_control_program_is_the_one_beside_the_web_preview() {
        let dir = scratch_dir("web-preview-control");
        let web_preview = dir.join("Noa Web Preview");
        let control = dir.join("web-preview-control");
        assert_eq!(
            web_preview_control_beside(&web_preview),
            Err(format!("{} is not installed", control.display()))
        );
        std::fs::write(&control, "").unwrap();
        assert_eq!(web_preview_control_beside(&web_preview), Ok(control));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_far_web_preview_gets_its_socket_its_host_and_the_file_of_the_hosts_noa() {
        let command = far_web_preview_command(
            Path::new("/web preview"),
            Path::new("/private/p"),
            &"home-mini".parse().unwrap(),
            Path::new("/private/noa.json"),
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["--far=/private/p", "--host=home-mini"]);
        let environment: Vec<_> = command.get_envs().collect();
        let file = Some("/private/noa.json".as_ref());
        assert_eq!(environment, [("NOA_WEB_PREVIEW_HOST_NOA".as_ref(), file)]);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_helpers_dir_is_beside_the_macos_dir() {
        assert_eq!(
            helpers_dir(Path::new("/Applications/Noa.app/Contents/MacOS")),
            Some(PathBuf::from("/Applications/Noa.app/Contents/Helpers"))
        );
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn the_helpers_dir_is_libexec_noa_beside_bin() {
        assert_eq!(
            helpers_dir(Path::new("/home/u/.local/bin")),
            Some(PathBuf::from("/home/u/.local/libexec/noa"))
        );
    }

    fn status(code: i32) -> ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        ExitStatus::from_raw(code << 8)
    }

    #[test]
    fn a_clean_exit_is_not_reported_and_a_failed_one_names_its_last_stderr_line() {
        assert_eq!(exit_message("Agent Dashboard", status(0), b"noise\n"), None);
        assert_eq!(
            exit_message("Agent Dashboard", status(1), b"first\nno GPU adapter\n\n"),
            Some("Agent Dashboard exited (exit status: 1): no GPU adapter".to_owned())
        );
        assert_eq!(
            exit_message("Agent Dashboard", status(101), b""),
            Some("Agent Dashboard exited (exit status: 101)".to_owned())
        );
    }

    #[test]
    fn only_the_tail_of_stderr_is_kept() {
        let long = vec![b'x'; STDERR_TAIL * 3];
        let mut input = long.clone();
        input.extend_from_slice(b"\nlast");
        let tail = read_tail(input.as_slice());
        assert_eq!(tail.len(), STDERR_TAIL);
        assert!(tail.ends_with(b"\nlast"));
    }
}
