//! Generates `embedded_skills.rs`, the `skills/` tree `+skills` installs.
//! What the About panel shows of the build (git hash, date) is embedded by
//! `bin/noa/build.rs`: here it would recompile this crate on every commit.

use std::env;
use std::fmt::Write;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn main() {
    embed_skills();

    // Only these paths affect the output above; anything else in the
    // workspace must not trigger a build.rs re-run (NFR-3/AC-10).
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../skills");
}

fn embed_skills() {
    let root = fs::canonicalize("../../skills").expect("the skills directory is in the repository");
    let mut source = String::from("static EMBEDDED_SKILLS: &[Skill] = &[\n");
    for skill in sorted_entries(&root) {
        if !skill.join("SKILL.md").is_file() {
            continue;
        }
        let name = skill.file_name().unwrap().to_str().unwrap();
        writeln!(source, "Skill {{ name: {name:?}, files: &[").unwrap();
        embed_files(&skill, &skill, &mut source);
        source.push_str("] },\n");
    }
    source.push_str("];\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("embedded_skills.rs"), source).unwrap();
}

fn embed_files(skill: &Path, dir: &Path, source: &mut String) {
    for path in sorted_entries(dir) {
        if path.is_dir() {
            embed_files(skill, &path, source);
            continue;
        }
        let relative = path.strip_prefix(skill).unwrap().to_str().unwrap();
        let executable = fs::metadata(&path).unwrap().permissions().mode() & 0o100 != 0;
        writeln!(
            source,
            "SkillFile {{ path: {relative:?}, contents: include_bytes!({path:?}), executable: {executable} }},"
        )
        .unwrap();
    }
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            !name.starts_with('.') && name != "__pycache__"
        })
        .collect();
    paths.sort();
    paths
}
