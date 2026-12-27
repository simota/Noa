use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::limits::MAX_RECORDINGS;
use crate::model::Story;

pub const FINISHED: &str = "recording.mov";
pub const STORY: &str = "annotations.json";
pub const UNFINISHED: &str = "unfinished.mov";
const ID_DIGITS: usize = 20;

pub fn directory(state: &Path) -> PathBuf {
    state.join("recordings")
}

pub fn directory_of(state: &Path, id: u64) -> PathBuf {
    directory(state).join(format!("{id:0ID_DIGITS$}"))
}

fn is_a_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|found| found.is_dir())
}

fn is_named_by_an_id(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    name.is_some_and(|name| {
        name.len() == ID_DIGITS && name.bytes().all(|digit| digit.is_ascii_digit())
    })
}

fn all(state: &Path) -> io::Result<Vec<PathBuf>> {
    let directory = directory(state);
    if !is_a_directory(&directory) {
        return Ok(Vec::new());
    }
    let mut recordings = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    recordings.retain(|path| is_named_by_an_id(path) && is_a_directory(path));
    recordings.sort_unstable();
    Ok(recordings)
}

fn was_never_finished(recording: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(recording)? {
        let entry = entry?;
        if entry.file_name() != UNFINISHED || !entry.file_type()?.is_file() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn finished(state: &Path) -> io::Result<Vec<PathBuf>> {
    let mut finished = Vec::new();
    for recording in all(state)? {
        match fs::metadata(recording.join(FINISHED)) {
            Ok(movie) if movie.is_file() => finished.push((movie.modified()?, recording)),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    finished.sort_unstable();
    Ok(finished
        .into_iter()
        .map(|(_, recording)| recording)
        .collect())
}

pub fn newest(state: &Path) -> io::Result<Option<PathBuf>> {
    let newest = finished(state)?.pop();
    Ok(newest.map(|recording| recording.join(FINISHED)))
}

fn tab_of(recording: &Path) -> Option<u64> {
    let told = fs::read(recording.join(STORY)).ok()?;
    let story: Story = serde_json::from_slice(&told).ok()?;
    Some(story.tab)
}

pub fn newest_of(state: &Path, tab: u64) -> io::Result<Option<PathBuf>> {
    let mut newest_first = finished(state)?.into_iter().rev();
    let newest = newest_first.find(|recording| tab_of(recording) == Some(tab));
    Ok(newest.map(|recording| recording.join(FINISHED)))
}

pub fn keep_the_newest(state: &Path) -> io::Result<()> {
    let finished = finished(state)?;
    let surplus = finished.len().saturating_sub(MAX_RECORDINGS);
    finished[..surplus].iter().try_for_each(|r| remove(r))
}

fn remove(recording: &Path) -> io::Result<()> {
    loop {
        match fs::remove_dir_all(recording) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !recording.exists() {
                    return Ok(());
                }
            }
            removed => return removed,
        }
    }
}

pub fn remove_what_was_never_finished(state: &Path) -> io::Result<()> {
    for recording in all(state)? {
        if was_never_finished(&recording)? {
            fs::remove_dir_all(recording)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::testkit::scratch;

    fn put(directory: &Path, file: Option<&str>) {
        fs::create_dir_all(directory).unwrap();
        if let Some(file) = file {
            fs::write(directory.join(file), b"kept").unwrap();
        }
    }

    #[test]
    fn only_what_a_recording_left_is_removed() {
        let state = scratch();
        let recordings = directory(state.path());
        let id = |number: u32| recordings.join(format!("{number:020}"));
        put(&id(1), Some(UNFINISHED));
        put(&id(2), None);
        let others = [recordings.join("backup"), id(3), id(4)];
        put(&others[0], Some("notes.txt"));
        put(&others[1], Some("notes.txt"));
        put(&others[2], Some(FINISHED));
        remove_what_was_never_finished(state.path()).unwrap();
        assert!(!id(1).exists() && !id(2).exists());
        assert!(others.iter().all(|other| other.is_dir()));
    }

    #[test]
    fn a_link_in_place_of_the_directory_is_not_followed() {
        let (state, elsewhere) = (scratch(), scratch());
        let recording = elsewhere.path().join(format!("{:020}", 1));
        put(&recording, Some(UNFINISHED));
        symlink(elsewhere.path(), directory(state.path())).unwrap();
        remove_what_was_never_finished(state.path()).unwrap();
        assert!(recording.is_dir());
    }

    #[test]
    fn only_recordings_count_among_the_newest() {
        let state = scratch();
        let recordings = directory(state.path());
        let foreign = recordings.join("0-backup");
        put(&foreign, Some(FINISHED));
        for number in 0..MAX_RECORDINGS {
            put(&recordings.join(format!("{number:020}")), Some(FINISHED));
        }
        keep_the_newest(state.path()).unwrap();
        assert!(foreign.is_dir());
        assert!(recordings.join(format!("{:020}", 0)).is_dir());
    }

    #[test]
    fn a_directory_named_like_an_unfinished_movie_is_kept() {
        let state = scratch();
        let nested = directory_of(state.path(), 1).join(UNFINISHED);
        put(&nested, Some("notes.txt"));
        remove_what_was_never_finished(state.path()).unwrap();
        assert!(nested.join("notes.txt").is_file());
    }

    #[test]
    fn a_recording_that_was_finished_last_is_the_newest_however_early_it_began() {
        let state = scratch();
        let finish = |id: u64| {
            put(&directory_of(state.path(), id), Some(FINISHED));
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        (2..12).for_each(finish);
        finish(1);
        keep_the_newest(state.path()).unwrap();
        let first = directory_of(state.path(), 1).join(FINISHED);
        assert!(first.is_file());
        assert_eq!(newest(state.path()).unwrap(), Some(first));
        assert!(!directory_of(state.path(), 2).exists());
    }

    #[test]
    fn recordings_that_several_tabs_tidy_at_once_are_all_tidied() {
        for _ in 0..30 {
            let state = scratch();
            for id in 0..40 {
                put(&directory_of(state.path(), id), Some(FINISHED));
            }
            let tidied = std::thread::scope(|scope| {
                let tidy = || keep_the_newest(state.path()).map_err(|error| error.kind());
                let tabs = [(); 6].map(|()| scope.spawn(tidy));
                tabs.map(|tab| tab.join().unwrap())
            });
            assert_eq!(tidied, [Ok(()); 6]);
            assert_eq!(all(state.path()).unwrap().len(), MAX_RECORDINGS);
        }
    }
}
