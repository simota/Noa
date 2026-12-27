use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

use crate::limits::MAX_RECORDING;

const FILE_TYPE: [u8; 20] = *b"\0\0\0\x14ftypqt  \0\0\x02\0qt  ";
const DATA_HEADER: [u8; 8] = *b"\0\0\0\x01mdat";
const DATA_AT: u64 = FILE_TYPE.len() as u64;
const DATA_LENGTH_AT: u64 = DATA_AT + DATA_HEADER.len() as u64;
const TICKS_PER_SECOND: u32 = 1_000;
const LONGEST_SAMPLE_MS: u32 = 50;
const TRACK: u32 = 1;
const ENABLED_IN_MOVIE_AND_PREVIEW: u32 = 7;
const IN_THIS_FILE: u32 = 1;
const COPIES_WITHOUT_DITHER: u32 = 1;
const UNIT_MATRIX: [u32; 9] = [0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000];
const INDEX_WITHOUT_ROWS: u64 = 1_024;
const INDEX_OF_A_SAMPLE: u64 = 20;
pub const INDEX_OF_REPEATS: u64 =
    MAX_RECORDING.as_millis() as u64 / LONGEST_SAMPLE_MS as u64 * INDEX_OF_A_SAMPLE;
const MAX_PICTURE: u32 = 64 * 1024 * 1024;
const MAX_INDEX: u64 = 16 * 1024 * 1024;
const MAX_AREA: u32 = 3_840 * 8_192;
const LONGEST_MOVIE_MS: u32 = MAX_RECORDING.as_millis() as u32 + 1_000;
const DOTS_PER_INCH: u32 = 72 << 16;
const NAME_OF_THE_COMPRESSOR: usize = 32;
const COLOUR_DEPTH: u16 = 24;
const NO_COLOUR_TABLE: u16 = u16::MAX;

#[derive(Clone, Copy)]
struct Sample {
    offset: u64,
    length: u32,
    at_ms: u32,
}

pub struct Movie {
    file: File,
    width: u16,
    height: u16,
    end: u64,
    end_ms: u32,
    samples: Vec<Sample>,
}

fn numbers(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

fn atom(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut atom = numbers(&[8 + body.len() as u32]);
    atom.extend(kind);
    atom.extend(body);
    atom
}

fn table(kind: &[u8; 4], rows: usize, body: &[u8]) -> Vec<u8> {
    atom(kind, &[&numbers(&[0, rows as u32]), body])
}

fn handler(of: &[u8; 4], kind: &[u8; 4]) -> Vec<u8> {
    atom(b"hdlr", &[&[0; 4], of, kind, &[0; 13]])
}

pub fn size_of_mp4(path: &Path) -> io::Result<(u32, u32)> {
    let mut file = File::open(path)?;
    let unreadable = || io::Error::new(io::ErrorKind::InvalidData, "動画の大きさが読めません");
    loop {
        let mut head = [0; 8];
        file.read_exact(&mut head)?;
        let mut length = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        let mut head_length = 8;
        if length == 1 {
            let mut long = [0; 8];
            file.read_exact(&mut long)?;
            (length, head_length) = (u64::from_be_bytes(long), 16);
        }
        let left = length.checked_sub(head_length).ok_or_else(unreadable)?;
        if &head[4..] != b"moov" {
            let ahead = i64::try_from(left).map_err(|_| unreadable())?;
            file.seek(SeekFrom::Current(ahead))?;
            continue;
        }
        let mut movie = Vec::new();
        file.take(left.min(MAX_INDEX)).read_to_end(&mut movie)?;
        let track = inside(&movie, b"trak").and_then(|track| inside(track, b"tkhd"));
        let side = |at: usize| {
            let track = track?;
            let wider_times = if track.first()? == &1 { 12 } else { 0 };
            let side = track.get(at + wider_times..)?.first_chunk()?;
            Some(u32::from(u16::from_be_bytes(*side)))
        };
        return side(76).zip(side(80)).ok_or_else(unreadable);
    }
}

fn inside<'a>(mut atoms: &'a [u8], wanted: &[u8; 4]) -> Option<&'a [u8]> {
    loop {
        let length = u32::from_be_bytes(*atoms.first_chunk()?) as usize;
        let atom = atoms.get(..length)?;
        if atom.get(4..8)? == wanted {
            return Some(&atom[8..]);
        }
        atoms = &atoms[length..];
    }
}

fn pairs(bytes: &[u8]) -> impl ExactSizeIterator<Item = (u32, u32)> {
    let numbers = bytes.as_chunks::<4>().0;
    let numbers = numbers.as_chunks::<2>().0.iter();
    numbers.map(|pair| (u32::from_be_bytes(pair[0]), u32::from_be_bytes(pair[1])))
}

impl Movie {
    pub fn create(path: &Path, (width, height): (u16, u16)) -> io::Result<Movie> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(&FILE_TYPE)?;
        file.write_all(&DATA_HEADER)?;
        file.write_all(&[0; 8])?;
        Ok(Movie {
            file,
            width,
            height,
            end: DATA_LENGTH_AT + 8,
            end_ms: 0,
            samples: Vec::new(),
        })
    }

    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    pub fn bytes(&self) -> u64 {
        let rows = (self.samples.len() as u64 + 1) * INDEX_OF_A_SAMPLE;
        self.end + INDEX_WITHOUT_ROWS + INDEX_OF_REPEATS + rows
    }

    pub fn frames(&self) -> usize {
        self.samples.len()
    }

    pub fn add(&mut self, at_ms: u32, jpeg: &[u8]) -> io::Result<()> {
        self.file.write_all_at(jpeg, self.end)?;
        self.samples.push(Sample {
            offset: self.end,
            length: jpeg.len() as u32,
            at_ms,
        });
        self.end += jpeg.len() as u64;
        Ok(())
    }

    pub fn frame_shown_at(&self, at_ms: u32) -> Option<usize> {
        self.samples
            .partition_point(|sample| sample.at_ms <= at_ms)
            .checked_sub(1)
    }

    pub fn frame(&self, number: usize) -> io::Result<(u32, Vec<u8>)> {
        let sample = &self.samples[number];
        let mut jpeg = vec![0; sample.length as usize];
        self.file.read_exact_at(&mut jpeg, sample.offset)?;
        Ok((sample.at_ms, jpeg))
    }

    pub fn starts(&self) -> impl Iterator<Item = u32> {
        self.samples.iter().map(|sample| sample.at_ms)
    }

    pub fn end_ms(&self) -> u32 {
        self.end_ms
    }

    pub fn open(path: &Path) -> io::Result<Movie> {
        let file = File::open(path)?;
        let mut length = [0; 8];
        file.read_exact_at(&mut length, DATA_LENGTH_AT)?;
        let unreadable = || io::Error::new(io::ErrorKind::InvalidData, "録画の索引が読めません");
        let end = u64::from_be_bytes(length)
            .checked_add(DATA_AT)
            .ok_or_else(unreadable)?;
        let index_length = file.metadata()?.len().saturating_sub(end);
        if index_length > MAX_INDEX {
            return Err(unreadable());
        }
        let mut index = vec![0; index_length as usize];
        file.read_exact_at(&mut index, end)?;
        Self::of_index(file, end, &index).ok_or_else(unreadable)
    }

    fn of_index(file: File, end: u64, index: &[u8]) -> Option<Movie> {
        let within = |atoms, path: &[&[u8; 4]]| {
            path.iter()
                .try_fold(atoms, |atoms, kind| inside(atoms, kind))
        };
        let media = within(index, &[b"moov", b"trak", b"mdia"])?;
        let samples = within(media, &[b"minf", b"stbl"])?;
        let ticks = inside(media, b"mdhd")?.get(12..16)?;
        if ticks != TICKS_PER_SECOND.to_be_bytes() {
            return None;
        }
        let rows = |kind, before: usize, length: usize| {
            let table = inside(samples, kind)?;
            let count = u32::from_be_bytes(*table.get(before - 4..)?.first_chunk()?);
            let rows = table.get(before..)?;
            (rows.len() == length.checked_mul(count as usize)?).then_some(rows)
        };
        let picture = inside(samples, b"stsd")?.get(8..)?;
        if picture.get(4..8)? != b"jpeg" {
            return None;
        }
        let side = |at| Some(u16::from_be_bytes(*picture.get(at..)?.first_chunk()?));
        let offsets =
            pairs(rows(b"co64", 8, 8)?).map(|(high, low)| u64::from(high) << 32 | u64::from(low));
        let lengths = rows(b"stsz", 12, 4)?.as_chunks().0.iter();
        if offsets.len() != lengths.len() {
            return None;
        }
        let lengths = lengths.map(|length| u32::from_be_bytes(*length));
        if lengths.len() > LONGEST_MOVIE_MS as usize {
            return None;
        }
        let places: Vec<(u64, u32)> = offsets.zip(lengths).collect();
        let is_in_the_file = |&(offset, length): &(u64, u32)| {
            let after = offset.checked_add(length.into());
            (1..=MAX_PICTURE).contains(&length) && after.is_some_and(|after| after <= end)
        };
        let is_one_picture = |pair: &[(u64, u32)]| pair[0].0 != pair[1].0 || pair[0].1 == pair[1].1;
        if !places.windows(2).all(is_one_picture) {
            return None;
        }
        if places.is_empty() || !places.iter().all(is_in_the_file) {
            return None;
        }
        let mut end_ms: u32 = 0;
        let mut samples = Vec::with_capacity(places.len());
        for (count, duration) in pairs(rows(b"stts", 8, 8)?) {
            if duration == 0 {
                return None;
            }
            let these = places.get(samples.len()..)?.get(..count as usize)?;
            for &(offset, length) in these {
                samples.push(Sample {
                    offset,
                    length,
                    at_ms: end_ms,
                });
                end_ms = end_ms.checked_add(duration)?;
            }
        }
        let (width, height) = (side(32)?, side(34)?);
        if samples.len() < places.len()
            || !(1..=LONGEST_MOVIE_MS).contains(&end_ms)
            || !(1..=MAX_AREA).contains(&(u32::from(width) * u32::from(height)))
        {
            return None;
        }
        samples.dedup_by_key(|sample| sample.offset);
        Some(Movie {
            file,
            width,
            height,
            end,
            end_ms,
            samples,
        })
    }

    pub fn finish(&mut self, end_ms: u32) -> io::Result<()> {
        self.end_ms = end_ms;
        self.file.write_all_at(&self.index(end_ms), self.end)?;
        self.file
            .write_all_at(&(self.end - DATA_AT).to_be_bytes(), DATA_LENGTH_AT)
    }

    fn index(&self, end_ms: u32) -> Vec<u8> {
        let next = self.samples.iter().skip(1).map(|sample| sample.at_ms);
        let samples: Vec<Sample> = self
            .samples
            .iter()
            .zip(next.chain([end_ms]))
            .flat_map(|(sample, end)| {
                let starts = (sample.at_ms..end).step_by(LONGEST_SAMPLE_MS as usize);
                starts.map(|at_ms| Sample { at_ms, ..*sample })
            })
            .collect();
        self.index_of(&samples, end_ms)
    }

    fn index_of(&self, samples: &[Sample], end_ms: u32) -> Vec<u8> {
        let ends = samples.iter().skip(1).map(|sample| sample.at_ms);
        let durations: Vec<u8> = samples
            .iter()
            .zip(ends.chain([end_ms]))
            .flat_map(|(sample, end)| numbers(&[1, end - sample.at_ms]))
            .collect();
        let lengths: Vec<u32> = samples.iter().map(|sample| sample.length).collect();
        let offsets: Vec<u8> = samples
            .iter()
            .flat_map(|sample| sample.offset.to_be_bytes())
            .collect();
        let count = samples.len();
        let (width, height) = (self.width.to_be_bytes(), self.height.to_be_bytes());
        let matrix = numbers(&UNIT_MATRIX);

        let picture = atom(
            b"jpeg",
            &[
                &[0, 0, 0, 0, 0, 0, 0, 1],
                &[0; 16],
                &width,
                &height,
                &numbers(&[DOTS_PER_INCH, DOTS_PER_INCH, 0]),
                &1u16.to_be_bytes(),
                &[0; NAME_OF_THE_COMPRESSOR],
                &COLOUR_DEPTH.to_be_bytes(),
                &NO_COLOUR_TABLE.to_be_bytes(),
            ],
        );
        let samples = atom(
            b"stbl",
            &[
                &table(b"stsd", 1, &picture),
                &table(b"stts", count, &durations),
                &table(b"stsc", 1, &numbers(&[1, 1, 1])),
                &atom(
                    b"stsz",
                    &[&numbers(&[0, 0, count as u32]), &numbers(&lengths)],
                ),
                &table(b"co64", count, &offsets),
            ],
        );
        let here = atom(b"alis", &[&numbers(&[IN_THIS_FILE])]);
        let media = atom(
            b"minf",
            &[
                &atom(b"vmhd", &[&numbers(&[COPIES_WITHOUT_DITHER, 0, 0])]),
                &handler(b"dhlr", b"alis"),
                &atom(b"dinf", &[&table(b"dref", 1, &here)]),
                &samples,
            ],
        );
        let media = atom(
            b"mdia",
            &[
                &atom(
                    b"mdhd",
                    &[&numbers(&[0, 0, 0, TICKS_PER_SECOND, end_ms, 0])],
                ),
                &handler(b"mhlr", b"vide"),
                &media,
            ],
        );
        let track = atom(
            b"tkhd",
            &[
                &numbers(&[ENABLED_IN_MOVIE_AND_PREVIEW, 0, 0, TRACK, 0, end_ms]),
                &[0; 16],
                &matrix,
                &numbers(&[u32::from(self.width) << 16, u32::from(self.height) << 16]),
            ],
        );
        let normal_speed_and_volume = numbers(&[0x1_0000, 0x100_0000, 0, 0]);
        let movie = atom(
            b"mvhd",
            &[
                &numbers(&[0, 0, 0, TICKS_PER_SECOND, end_ms]),
                &normal_speed_and_volume,
                &matrix,
                &[0; 24],
                &numbers(&[TRACK + 1]),
            ],
        );
        atom(b"moov", &[&movie, &atom(b"trak", &[&track, &media])])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::scratch;

    #[test]
    fn a_movie_that_is_opened_has_the_pictures_and_the_times_it_was_written_with() {
        let files = scratch();
        let path = files.path().join("a.mov");
        let mut movie = Movie::create(&path, (390, 844)).unwrap();
        let pictures = [(0, "first"), (40, "second"), (1_000, "third")];
        for (at_ms, jpeg) in pictures {
            movie.add(at_ms, jpeg.as_bytes()).unwrap();
        }
        movie.finish(1_500).unwrap();
        let movie = Movie::open(&path).unwrap();
        assert_eq!(movie.size(), (390, 844));
        assert_eq!(movie.end_ms(), 1_500);
        assert_eq!(movie.frames(), 3);
        for (number, (at_ms, jpeg)) in pictures.into_iter().enumerate() {
            assert_eq!(movie.frame(number).unwrap(), (at_ms, jpeg.into()));
        }
    }

    #[test]
    fn a_recording_that_was_never_finished_does_not_open() {
        let files = scratch();
        let path = files.path().join("a.mov");
        let mut movie = Movie::create(&path, (390, 844)).unwrap();
        movie.add(0, b"first").unwrap();
        assert!(Movie::open(&path).is_err());
    }

    #[test]
    fn a_moment_shows_the_last_picture_that_came_before_it() {
        let files = scratch();
        let mut movie = Movie::create(&files.path().join("a.mov"), (2, 2)).unwrap();
        assert_eq!(movie.frame_shown_at(5), None);
        movie.add(0, b"first").unwrap();
        movie.add(100, b"second").unwrap();
        let shown = |at_ms| movie.frame(movie.frame_shown_at(at_ms).unwrap()).unwrap();
        assert_eq!(shown(99), (0, b"first".to_vec()));
        assert_eq!(shown(100), (100, b"second".to_vec()));
        assert_eq!(shown(9_000), (100, b"second".to_vec()));
    }

    #[test]
    fn a_movie_whose_tables_disagree_or_name_what_is_not_there_does_not_open() {
        const MORE_THAN_THERE_ARE: u32 = 50_000_000;

        let files = scratch();
        let path = files.path().join("a.mov");
        let mut movie = Movie::create(&path, (390, 844)).unwrap();
        movie.add(0, b"first").unwrap();
        movie.finish(1_000).unwrap();
        let whole = std::fs::read(&path).unwrap();
        for (table, at, number) in [
            (b"stts", 12, MORE_THAN_THERE_ARE),
            (b"stts", 16, u32::MAX),
            (b"stsz", 16, u32::MAX),
        ] {
            let mut bytes = whole.clone();
            let kind = bytes.windows(4).position(|kind| kind == table).unwrap();
            bytes[kind + at..kind + at + 4].copy_from_slice(&number.to_be_bytes());
            std::fs::write(&path, bytes).unwrap();
            assert!(Movie::open(&path).is_err(), "{table:?} {at}");
        }
    }

    fn finished(path: &Path, end_ms: u32) -> Vec<u8> {
        let mut movie = Movie::create(path, (390, 844)).unwrap();
        movie.add(0, b"first").unwrap();
        movie.finish(end_ms).unwrap();
        std::fs::read(path).unwrap()
    }

    fn at(bytes: &[u8], kind: &[u8; 4]) -> usize {
        bytes.windows(4).position(|found| found == kind).unwrap()
    }

    #[test]
    fn a_movie_longer_than_any_recording_does_not_open() {
        let files = scratch();
        let path = files.path().join("a.mov");
        let mut bytes = finished(&path, 40);
        assert!(Movie::open(&path).is_ok());
        let duration = at(&bytes, b"stts") + 16;
        bytes[duration..duration + 4].copy_from_slice(&3_600_000u32.to_be_bytes());
        std::fs::write(&path, bytes).unwrap();
        assert!(Movie::open(&path).is_err());
    }

    #[test]
    fn a_movie_whose_tables_have_other_rows_than_they_say_does_not_open() {
        let files = scratch();
        let path = files.path().join("a.mov");
        let whole = finished(&path, 40);
        for (table, count) in [(b"co64", 8), (b"stsz", 12), (b"stts", 8)] {
            let mut bytes = whole.clone();
            let count = at(&bytes, table) + count;
            bytes[count + 3] += 1;
            std::fs::write(&path, bytes).unwrap();
            assert!(Movie::open(&path).is_err(), "{table:?}");
        }
        let mut bytes = whole;
        let row = at(&bytes, b"co64") + 12;
        bytes.splice(row..row, bytes[row..row + 8].to_vec());
        for kind in [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"co64"] {
            let length = at(&bytes, kind) - 4;
            let longer = u32::from_be_bytes(bytes[length..length + 4].try_into().unwrap()) + 8;
            bytes[length..length + 4].copy_from_slice(&longer.to_be_bytes());
        }
        bytes[row - 1] += 1;
        std::fs::write(&path, bytes).unwrap();
        assert!(Movie::open(&path).is_err(), "one more place than lengths");
    }

    #[test]
    fn a_picture_larger_than_any_browser_sends_is_refused_before_it_is_read() {
        const LARGE: u32 = 2 << 30;

        let files = scratch();
        let path = files.path().join("a.mov");
        let mut movie = Movie::create(&path, (390, 844)).unwrap();
        movie.add(0, b"first").unwrap();
        movie.end += u64::from(LARGE);
        movie.samples[0].length = LARGE;
        movie.finish(40).unwrap();
        assert!(Movie::open(&path).is_err());
    }

    #[test]
    fn a_movie_without_a_duration_or_a_size_does_not_open() {
        let files = scratch();
        let path = files.path().join("a.mov");
        let whole = finished(&path, 40);
        let (duration, width) = (at(&whole, b"stts") + 16, at(&whole, b"jpeg") + 28);
        assert_eq!(
            whole[width..width + 4],
            [390u16.to_be_bytes(), 844u16.to_be_bytes()].concat()
        );
        for (at, length) in [(duration, 4), (width, 2), (width + 2, 2)] {
            let mut bytes = whole.clone();
            bytes[at..at + length].fill(0);
            std::fs::write(&path, bytes).unwrap();
            assert!(Movie::open(&path).is_err(), "{at}");
        }
    }

    #[test]
    fn a_movie_with_more_rows_than_moments_does_not_open() {
        let files = scratch();
        let path = files.path().join("a.mov");
        let mut movie = Movie::create(&path, (390, 844)).unwrap();
        for _ in 0..LONGEST_MOVIE_MS + 1 {
            let next = movie.samples.len() as u64;
            movie.samples.push(Sample {
                offset: DATA_LENGTH_AT + 8 + next,
                length: 1,
                at_ms: 0,
            });
        }
        movie.end += movie.samples.len() as u64;
        movie.file.set_len(movie.end).unwrap();
        let index = movie.index_of(&movie.samples, 0);
        movie.file.write_all_at(&index, movie.end).unwrap();
        let length = (movie.end - DATA_AT).to_be_bytes();
        movie.file.write_all_at(&length, DATA_LENGTH_AT).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        let last_duration = at(&bytes, b"stsc") - 8;
        bytes[last_duration..last_duration + 4].copy_from_slice(&40u32.to_be_bytes());
        std::fs::write(&path, bytes).unwrap();
        assert!(Movie::open(&path).is_err());
    }

    #[test]
    fn a_repeated_picture_has_one_length() {
        let files = scratch();
        let path = files.path().join("a.mov");
        let whole = finished(&path, 200);
        let second_length = at(&whole, b"stsz") + 20;
        for length in [0u32, 3] {
            let mut bytes = whole.clone();
            bytes[second_length..second_length + 4].copy_from_slice(&length.to_be_bytes());
            std::fs::write(&path, bytes).unwrap();
            assert!(Movie::open(&path).is_err(), "{length}");
        }
    }

    #[test]
    fn a_movie_of_another_codec_or_time_scale_does_not_open() {
        let files = scratch();
        let path = files.path().join("a.mov");
        let whole = finished(&path, 200);
        for (at, value) in [
            (at(&whole, b"jpeg"), *b"mp4v"),
            (at(&whole, b"mdhd") + 16, 600u32.to_be_bytes()),
        ] {
            let mut bytes = whole.clone();
            bytes[at..at + 4].copy_from_slice(&value);
            std::fs::write(&path, bytes).unwrap();
            assert!(Movie::open(&path).is_err(), "{value:?}");
        }
    }
}
