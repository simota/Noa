use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

struct SkillFile {
    path: &'static str,
    contents: &'static [u8],
    executable: bool,
}

struct Skill {
    name: &'static str,
    files: &'static [SkillFile],
}

include!(concat!(env!("OUT_DIR"), "/embedded_skills.rs"));

const RECEIPT: &str = ".noa-skill.json";
const EXIT_OK: i32 = 0;
const EXIT_LEFT_ALONE: i32 = 1;
const EXIT_USAGE: i32 = 2;

const USAGE: &str = "Usage: Noa +skills <command> [--agent NAME]... [--dir DIR]...

Commands:
  install    Install the agent skills built into this Noa, updating older copies
  update     Update the copies +skills install made; skip where there are none
  status     Show the state of each skill
  uninstall  Remove the copies +skills install made

Targets (default: every agent whose home directory exists):
  --agent NAME  claude (~/.claude/skills), codex (~/.codex/skills)
                or agy (~/.gemini/antigravity-cli/skills); repeatable
  --dir DIR     another skills directory, e.g. a project's .claude/skills; repeatable

Links, edited copies and skills Noa did not install are left alone; install,
update and uninstall then exit with status 1.
";

const AGENTS: [(&str, &str); 3] = [
    ("claude", ".claude"),
    ("codex", ".codex"),
    ("agy", ".gemini/antigravity-cli"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Install,
    Update,
    Status,
    Uninstall,
}

#[derive(Debug, PartialEq, Eq)]
enum Target {
    Agent(&'static str),
    Dir(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Help,
    Run(Command, Vec<Target>),
}

type Fingerprints = BTreeMap<String, String>;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Receipt {
    version: String,
    files: Fingerprints,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Missing,
    Installed(Receipt),
    Edited,
    Linked(PathBuf),
    Foreign,
}

pub(crate) fn run(args: &[String]) -> i32 {
    let (command, targets) = match parse(args) {
        Ok(Request::Help) => {
            print!("{USAGE}");
            return EXIT_OK;
        }
        Ok(Request::Run(command, targets)) => (command, targets),
        Err(message) => {
            eprintln!("Noa +skills: {message}\n\n{USAGE}");
            return EXIT_USAGE;
        }
    };
    let result = destinations(&targets, dirs::home_dir().as_deref(), &mut io::stdout()).and_then(
        |destinations| {
            let mut session = Session {
                skills: EMBEDDED_SKILLS,
                version: env!("CARGO_PKG_VERSION"),
                out: &mut io::stdout(),
                err: &mut io::stderr(),
                left_alone: false,
            };
            for destination in &destinations {
                session.run(command, destination)?;
            }
            Ok(session.left_alone)
        },
    );
    match result {
        Ok(false) => EXIT_OK,
        Ok(true) => EXIT_LEFT_ALONE,
        Err(error) => {
            eprintln!("Noa +skills: {error}");
            EXIT_LEFT_ALONE
        }
    }
}

fn parse(args: &[String]) -> Result<Request, String> {
    let mut command = None;
    let mut targets = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let named = match arg {
            "-h" | "--help" => return Ok(Request::Help),
            "--agent" => {
                let name = args.next().ok_or("--agent needs a name")?;
                let (agent, _) = AGENTS
                    .into_iter()
                    .find(|(agent, _)| *agent == name)
                    .ok_or_else(|| format!("unknown agent: {name} (claude, codex or agy)"))?;
                targets.push(Target::Agent(agent));
                continue;
            }
            "--dir" => {
                let dir = args
                    .next()
                    .filter(|dir| !dir.is_empty())
                    .ok_or("--dir needs a non-empty directory")?;
                targets.push(Target::Dir(PathBuf::from(dir)));
                continue;
            }
            "install" => Command::Install,
            "update" => Command::Update,
            "status" => Command::Status,
            "uninstall" => Command::Uninstall,
            other => return Err(format!("unknown argument: {other}")),
        };
        if command.replace(named).is_some() {
            return Err("give one command".to_string());
        }
    }
    let command = command.ok_or("a command is required")?;
    Ok(Request::Run(command, targets))
}

fn destinations(
    targets: &[Target],
    home: Option<&Path>,
    out: &mut dyn Write,
) -> io::Result<Vec<PathBuf>> {
    let agent_home = |name: &str| {
        let home = home.ok_or_else(|| io::Error::other("no home directory"))?;
        let (_, relative) = AGENTS
            .into_iter()
            .find(|(agent, _)| *agent == name)
            .expect("parse admits only known agents");
        Ok::<_, io::Error>(home.join(relative))
    };
    if !targets.is_empty() {
        return targets
            .iter()
            .map(|target| match target {
                Target::Agent(name) => Ok(agent_home(name)?.join("skills")),
                Target::Dir(dir) => Ok(dir.clone()),
            })
            .collect();
    }
    let mut found = Vec::new();
    for (name, _) in AGENTS {
        let agent = agent_home(name)?;
        if agent.is_dir() {
            found.push(agent.join("skills"));
        } else {
            writeln!(out, "skip {name} ({} not found)", agent.display())?;
        }
    }
    Ok(found)
}

struct Session<'a> {
    skills: &'a [Skill],
    version: &'a str,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    left_alone: bool,
}

impl Session<'_> {
    fn run(&mut self, command: Command, destination: &Path) -> io::Result<()> {
        let installed = installed_names(destination)?;
        if command == Command::Update && installed.is_empty() {
            return writeln!(
                self.out,
                "skip {} (nothing installed by +skills install)",
                destination.display()
            );
        }
        for skill in self.skills {
            let path = destination.join(skill.name);
            match (command, inspect(&path)?) {
                (Command::Status, state) => self.show(skill, &path, &state)?,
                (Command::Install | Command::Update, State::Missing) => {
                    self.replace(skill, &path)?;
                    writeln!(self.out, "installed: {}", path.display())?;
                }
                (Command::Install | Command::Update, State::Installed(receipt)) => {
                    if receipt.files == fingerprints(skill) {
                        writeln!(self.out, "up to date: {}", path.display())?;
                    } else {
                        self.replace(skill, &path)?;
                        writeln!(
                            self.out,
                            "updated: {} ({} -> {})",
                            path.display(),
                            receipt.version,
                            self.version
                        )?;
                    }
                }
                (Command::Uninstall, State::Missing) => {
                    writeln!(self.out, "not installed: {}", path.display())?;
                }
                (Command::Uninstall, State::Installed(_)) => self.remove(&path)?,
                (_, state) => self.leave(&path, &state)?,
            }
        }
        for name in installed {
            if self.skills.iter().any(|skill| skill.name == name) {
                continue;
            }
            let path = destination.join(&name);
            match (command, inspect(&path)?) {
                (Command::Status, _) => {
                    writeln!(self.out, "not in this Noa: {}", path.display())?;
                }
                (_, State::Installed(_)) => self.remove(&path)?,
                (_, state) => self.leave(&path, &state)?,
            }
        }
        Ok(())
    }

    fn show(&mut self, skill: &Skill, path: &Path, state: &State) -> io::Result<()> {
        let path = path.display();
        match state {
            State::Missing => writeln!(self.out, "not installed: {path}"),
            State::Installed(receipt) if receipt.files == fingerprints(skill) => {
                writeln!(self.out, "up to date: {path}")
            }
            State::Installed(receipt) => {
                writeln!(self.out, "outdated: {path} ({})", receipt.version)
            }
            State::Edited => writeln!(self.out, "edited: {path}"),
            State::Linked(source) => writeln!(self.out, "linked: {path} -> {}", source.display()),
            State::Foreign => writeln!(self.out, "not installed by Noa: {path}"),
        }
    }

    fn leave(&mut self, path: &Path, state: &State) -> io::Result<()> {
        self.left_alone = true;
        let reason = match state {
            State::Edited => "was edited since Noa installed it".to_string(),
            State::Linked(source) => format!("is a link to {}", source.display()),
            _ => "was not installed by Noa".to_string(),
        };
        writeln!(self.err, "left alone: {} {reason}", path.display())
    }

    fn remove(&mut self, path: &Path) -> io::Result<()> {
        fs::remove_dir_all(path)?;
        writeln!(self.out, "removed: {}", path.display())
    }

    fn replace(&self, skill: &Skill, path: &Path) -> io::Result<()> {
        let parent = path.parent().expect("a skill path is inside a directory");
        fs::create_dir_all(parent)?;
        let staging = Staging::create(parent, skill.name)?;
        let fresh = staging.0.join("new");
        write_skill(skill, self.version, &fresh)?;
        let previous = staging.0.join("old");
        let replacing = path.exists();
        if replacing {
            fs::rename(path, &previous)?;
        }
        if let Err(error) = fs::rename(&fresh, path) {
            if replacing {
                fs::rename(&previous, path)?;
            }
            return Err(error);
        }
        Ok(())
    }
}

struct Staging(PathBuf);

impl Staging {
    fn create(parent: &Path, name: &str) -> io::Result<Self> {
        let path = parent.join(format!(".{name}.{:016x}", rand::random::<u64>()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("Noa +skills: cannot remove {}: {error}", self.0.display());
        }
    }
}

fn write_skill(skill: &Skill, version: &str, root: &Path) -> io::Result<()> {
    fs::create_dir(root)?;
    for file in skill.files {
        let path = root.join(file.path);
        fs::create_dir_all(path.parent().expect("a skill file is inside its skill"))?;
        write_new(&path, file.contents, file.executable)?;
    }
    let receipt = Receipt {
        version: version.to_string(),
        files: fingerprints(skill),
    };
    write_new(
        &root.join(RECEIPT),
        &serde_json::to_vec_pretty(&receipt)?,
        false,
    )
}

fn write_new(path: &Path, contents: &[u8], executable: bool) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if executable { 0o777 } else { 0o666 })
        .open(path)?
        .write_all(contents)
}

fn fingerprint(contents: &[u8], executable: bool) -> String {
    let kind = if executable { "executable" } else { "file" };
    let digest: String = Sha256::digest(contents)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{kind}:{digest}")
}

fn fingerprints(skill: &Skill) -> Fingerprints {
    skill
        .files
        .iter()
        .map(|file| {
            (
                file.path.to_string(),
                fingerprint(file.contents, file.executable),
            )
        })
        .collect()
}

fn inspect(path: &Path) -> io::Result<State> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(State::Missing),
        Err(error) => return Err(error),
    };
    if metadata.is_symlink() {
        return Ok(State::Linked(fs::read_link(path)?));
    }
    let Some(receipt) = read_receipt(path)? else {
        return Ok(State::Foreign);
    };
    let mut on_disk = Fingerprints::new();
    let only_regular_files = collect(path, path, &mut on_disk)?;
    Ok(if only_regular_files && on_disk == receipt.files {
        State::Installed(receipt)
    } else {
        State::Edited
    })
}

fn read_receipt(skill: &Path) -> io::Result<Option<Receipt>> {
    match fs::read(skill.join(RECEIPT)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn collect(root: &Path, dir: &Path, found: &mut Fingerprints) -> io::Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == RECEIPT || name == ".DS_Store" || name == "__pycache__" {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if !collect(root, &path, found)? {
                return Ok(false);
            }
        } else if kind.is_file() {
            let relative = path.strip_prefix(root).expect("the walk stays under root");
            let executable = entry.metadata()?.permissions().mode() & 0o100 != 0;
            found.insert(
                relative.to_string_lossy().into_owned(),
                fingerprint(&fs::read(&path)?, executable),
            );
        } else {
            return Ok(false);
        }
    }
    Ok(true)
}

fn installed_names(destination: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(destination) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Ok(name) = entry.file_name().into_string()
            && !name.starts_with('.')
            && read_receipt(&entry.path())?.is_some()
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &[Skill] = &[
        Skill {
            name: "noa-a",
            files: &[
                SkillFile {
                    path: "SKILL.md",
                    contents: b"a1",
                    executable: false,
                },
                SkillFile {
                    path: "scripts/gone.sh",
                    contents: b"gone",
                    executable: true,
                },
            ],
        },
        Skill {
            name: "noa-retired",
            files: &[SkillFile {
                path: "SKILL.md",
                contents: b"r1",
                executable: false,
            }],
        },
    ];
    const NEW: &[Skill] = &[
        Skill {
            name: "noa-a",
            files: &[
                SkillFile {
                    path: "SKILL.md",
                    contents: b"a2",
                    executable: false,
                },
                SkillFile {
                    path: "scripts/run.sh",
                    contents: b"run",
                    executable: true,
                },
            ],
        },
        Skill {
            name: "noa-b",
            files: &[SkillFile {
                path: "SKILL.md",
                contents: b"b2",
                executable: false,
            }],
        },
    ];

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("noa-skills-{:016x}", rand::random::<u64>()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn skills(&self) -> PathBuf {
            self.0.join("agent/skills")
        }

        fn read(&self, relative: &str) -> String {
            fs::read_to_string(self.skills().join(relative)).unwrap()
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(self.skills())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn run(&self, command: Command, skills: &[Skill], version: &str) -> (bool, String, String) {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut session = Session {
                skills,
                version,
                out: &mut out,
                err: &mut err,
                left_alone: false,
            };
            session.run(command, &self.skills()).unwrap();
            let left_alone = session.left_alone;
            (
                left_alone,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn args(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn every_repository_skill_is_embedded_whole() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
        let mut expected = BTreeMap::new();
        for entry in fs::read_dir(&root).unwrap() {
            let path = entry.unwrap().path();
            if path.join("SKILL.md").is_file() {
                let mut files = Fingerprints::new();
                assert!(collect(&path, &path, &mut files).unwrap());
                files.retain(|file, _| !file.split('/').any(|part| part.starts_with('.')));
                let name = path.file_name().unwrap().to_str().unwrap().to_string();
                expected.insert(name, files);
            }
        }
        let embedded: BTreeMap<_, _> = EMBEDDED_SKILLS
            .iter()
            .map(|skill| (skill.name.to_string(), fingerprints(skill)))
            .collect();
        assert!(embedded.contains_key("noa-orchestration"));
        assert_eq!(embedded, expected);
    }

    #[test]
    fn install_writes_executable_scripts_and_is_idempotent() {
        let sandbox = Sandbox::new();
        let (left_alone, out, _) = sandbox.run(Command::Install, NEW, "2");
        assert!(!left_alone);
        assert_eq!(out.matches("installed: ").count(), 2);
        assert_eq!(sandbox.read("noa-a/SKILL.md"), "a2");
        let mode = fs::metadata(sandbox.skills().join("noa-a/scripts/run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o100, 0o100);
        assert_eq!(sandbox.names(), ["noa-a", "noa-b"]);

        let (left_alone, out, _) = sandbox.run(Command::Install, NEW, "2");
        assert!(!left_alone);
        assert_eq!(out.matches("up to date: ").count(), 2);
    }

    #[test]
    fn update_replaces_adds_and_retires_skills() {
        let sandbox = Sandbox::new();
        sandbox.run(Command::Install, OLD, "1");
        fs::create_dir(sandbox.skills().join("noa-a/scripts/__pycache__")).unwrap();

        let (_, out, _) = sandbox.run(Command::Status, NEW, "2");
        assert!(out.contains("outdated: "), "{out}");
        assert!(out.contains("not in this Noa: "), "{out}");
        assert_eq!(sandbox.read("noa-a/SKILL.md"), "a1");

        let (left_alone, out, _) = sandbox.run(Command::Update, NEW, "2");
        assert!(!left_alone);
        assert!(out.contains("(1 -> 2)"), "{out}");
        assert_eq!(sandbox.names(), ["noa-a", "noa-b"]);
        assert_eq!(sandbox.read("noa-a/SKILL.md"), "a2");
        assert!(!sandbox.skills().join("noa-a/scripts/gone.sh").exists());
    }

    #[test]
    fn update_does_not_install_where_nothing_was_installed() {
        let sandbox = Sandbox::new();
        let (left_alone, out, _) = sandbox.run(Command::Update, NEW, "2");
        assert!(!left_alone);
        assert!(out.starts_with("skip "), "{out}");
        assert!(!sandbox.skills().exists());
    }

    #[test]
    fn edited_linked_and_foreign_skills_survive_every_command() {
        let edits: [fn(&Path); 3] = [
            |skill| fs::write(skill.join("SKILL.md"), "mine").unwrap(),
            |skill| fs::write(skill.join("notes.md"), "mine").unwrap(),
            |skill| fs::remove_file(skill.join("scripts/gone.sh")).unwrap(),
        ];
        for edit in edits {
            let sandbox = Sandbox::new();
            sandbox.run(Command::Install, OLD, "1");
            let skill = sandbox.skills().join("noa-a");
            edit(&skill);
            let mut before = Fingerprints::new();
            collect(&skill, &skill, &mut before).unwrap();
            for command in [Command::Install, Command::Update, Command::Uninstall] {
                let (left_alone, _, err) = sandbox.run(command, NEW, "2");
                assert!(left_alone);
                assert!(err.contains("was edited"), "{err}");
                let mut after = Fingerprints::new();
                collect(&skill, &skill, &mut after).unwrap();
                assert_eq!(after, before);
            }
        }

        let sandbox = Sandbox::new();
        let source = sandbox.0.join("checkout");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("SKILL.md"), "checkout").unwrap();
        fs::create_dir_all(sandbox.skills().join("noa-b")).unwrap();
        fs::write(sandbox.skills().join("noa-b/SKILL.md"), "mine").unwrap();
        std::os::unix::fs::symlink(&source, sandbox.skills().join("noa-a")).unwrap();
        for command in [Command::Install, Command::Uninstall] {
            let (left_alone, _, err) = sandbox.run(command, NEW, "2");
            assert!(left_alone);
            assert!(err.contains("is a link to"), "{err}");
            assert!(err.contains("was not installed by Noa"), "{err}");
            assert_eq!(sandbox.read("noa-a/SKILL.md"), "checkout");
            assert_eq!(sandbox.read("noa-b/SKILL.md"), "mine");
        }
    }

    #[test]
    fn uninstall_removes_current_and_retired_copies_only() {
        let sandbox = Sandbox::new();
        sandbox.run(Command::Install, OLD, "1");
        fs::create_dir(sandbox.skills().join("other")).unwrap();
        let (left_alone, _, _) = sandbox.run(Command::Uninstall, NEW, "2");
        assert!(!left_alone);
        assert_eq!(sandbox.names(), ["other"]);
    }

    #[test]
    fn parse_reads_targets_on_either_side_of_the_command() {
        assert_eq!(
            parse(&args(&["--agent", "codex", "install", "--dir", "a b"])),
            Ok(Request::Run(
                Command::Install,
                vec![Target::Agent("codex"), Target::Dir(PathBuf::from("a b"))]
            ))
        );
        assert_eq!(parse(&args(&["update", "--help"])), Ok(Request::Help));
        for bad in [
            &[][..],
            &["install", "update"],
            &["install", "--agent"],
            &["install", "--agent", "vim"],
            &["install", "--dir", ""],
            &["install", "--force"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn default_destinations_are_the_agents_present() {
        let sandbox = Sandbox::new();
        fs::create_dir(sandbox.0.join(".claude")).unwrap();
        let mut out = Vec::new();
        let found = destinations(&[], Some(&sandbox.0), &mut out).unwrap();
        assert_eq!(found, [sandbox.0.join(".claude/skills")]);
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("skip codex") && out.contains("skip agy"),
            "{out}"
        );

        let named = destinations(&[Target::Agent("agy")], Some(&sandbox.0), &mut Vec::new());
        assert_eq!(
            named.unwrap(),
            [sandbox.0.join(".gemini/antigravity-cli/skills")]
        );
    }
}
