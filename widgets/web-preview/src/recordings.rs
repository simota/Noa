use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::limits::MAX_RECORDINGS;

pub const FINISHED: &str = "recording.mov";
pub const UNFINISHED: &str = "unfinished.mov";

pub fn directory(state: &Path) -> PathBuf {
    state.join("recordings")
}

fn by_whether_finished(state: &Path) -> io::Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let entries = match fs::read_dir(directory(state)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(error),
    };
    let mut recordings = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    recordings.sort_unstable();
    let is_finished = |recording: &PathBuf| recording.join(FINISHED).is_file();
    Ok(recordings.into_iter().partition(is_finished))
}

pub fn keep_the_newest(state: &Path) -> io::Result<()> {
    let (finished, _) = by_whether_finished(state)?;
    let surplus = finished.len().saturating_sub(MAX_RECORDINGS);
    finished[..surplus].iter().try_for_each(fs::remove_dir_all)
}

pub fn remove_what_was_never_finished(state: &Path) -> io::Result<()> {
    let (_, unfinished) = by_whether_finished(state)?;
    unfinished.iter().try_for_each(fs::remove_dir_all)
}
