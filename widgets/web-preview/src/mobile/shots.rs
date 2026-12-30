use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::prompt::Note;
use crate::error::{Error, ErrorCode, Result};
use crate::feedback::annotate::{self, Overlay};
use crate::frame::{Rgba, encode_png};
use crate::model::{Annotation, Mark};
use crate::paths;
use crate::review::Review;

const DIRECTORY: &str = "mobile";
const MOST: usize = 100;

fn failed(error: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Storage, format!("画像を保存できません: {error}"))
}

pub fn keep(identity: &Path, image: &Rgba) -> Result<PathBuf> {
    keep_in(&paths::state_dir(identity)?.join(DIRECTORY), image)
}

fn keep_in(directory: &Path, image: &Rgba) -> Result<PathBuf> {
    paths::private_dir(directory)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(failed)?;
    let path = directory.join(format!("{:020}-{}.png", now.as_nanos(), std::process::id()));
    paths::write_private(&path, &encode_png(image)?)?;
    let kept = std::fs::read_dir(directory).map_err(failed)?;
    let mut kept: Vec<PathBuf> = kept
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<_>>()
        .map_err(failed)?;
    kept.retain(|path| path.extension().is_some_and(|kind| kind == "png"));
    kept.sort_unstable();
    for old in &kept[..kept.len().saturating_sub(MOST)] {
        match std::fs::remove_file(old) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(failed(error));
            }
            _ => {}
        }
    }
    Ok(path)
}

pub fn annotated(mut image: Rgba, width: f64, notes: &[Note]) -> Rgba {
    let annotations: Vec<Annotation> = notes
        .iter()
        .zip(1..)
        .map(|(note, id)| Annotation {
            id,
            frame: 0,
            mark: Mark::Region(note.place.rect()),
            comment: String::new(),
            review: Review::default(),
        })
        .collect();
    let overlay = Overlay {
        annotations: &annotations,
        hover: None,
        drag: None,
    };
    annotate::draw(&mut image, width, &overlay);
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_newest_pictures_are_kept() {
        let scratch = tempfile::tempdir().unwrap();
        let directory = scratch.path().join(DIRECTORY);
        paths::private_dir(&directory).unwrap();
        for at in 0..MOST {
            std::fs::write(directory.join(format!("{at:020}-1.png")), "").unwrap();
        }
        std::fs::write(directory.join("notes.txt"), "").unwrap();
        let image = Rgba {
            width: 1,
            height: 1,
            pixels: vec![255; 4],
        };
        let newest = keep_in(&directory, &image).unwrap();
        assert!(newest.is_file());
        assert!(directory.join("notes.txt").is_file());
        assert!(!directory.join(format!("{:020}-1.png", 0)).exists());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), MOST + 1);
    }

    #[test]
    fn pictures_kept_at_the_same_time_do_not_fail_each_other() {
        let scratch = tempfile::tempdir().unwrap();
        let directory = scratch.path().join(DIRECTORY);
        paths::private_dir(&directory).unwrap();
        for at in 0..2 * MOST {
            std::fs::write(directory.join(format!("{at:020}-1.png")), "").unwrap();
        }
        let image = Rgba {
            width: 1,
            height: 1,
            pixels: vec![255; 4],
        };
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let keepers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        (0..20).try_for_each(|_| keep_in(&directory, &image).map(drop))
                    })
                })
                .collect();
            for keeper in keepers {
                assert_eq!(keeper.join().unwrap(), Ok(()));
            }
        });
    }
}
