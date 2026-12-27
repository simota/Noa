use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::model::{FrameMeta, SessionView};

#[derive(Default)]
struct State {
    session: Option<Box<SessionView>>,
    frame: Option<(FrameMeta, Arc<Vec<u8>>)>,
    untaken: Option<u64>,
    ending: Option<String>,
    ended: bool,
    turn: u64,
}

impl State {
    fn pop(&mut self) -> Option<Outgoing> {
        if let Some(view) = self.session.take() {
            return Some(Outgoing::Session(view));
        }
        if let Some(reason) = self.ending.take() {
            return Some(Outgoing::Ended { reason });
        }
        if self.untaken.is_some() {
            return None;
        }
        let (meta, bytes) = self.frame.take()?;
        self.untaken = Some(meta.seq);
        Some(Outgoing::Frame(meta, bytes))
    }
}

#[derive(Default)]
struct Shelf {
    state: Mutex<State>,
    changed: Condvar,
}

pub struct Outbox {
    shelf: Arc<Shelf>,
    turn: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outgoing {
    Session(Box<SessionView>),
    Frame(FrameMeta, Arc<Vec<u8>>),
    Ended { reason: String },
}

impl Outbox {
    pub fn new() -> Arc<Outbox> {
        Arc::new(Outbox {
            shelf: Arc::default(),
            turn: 0,
        })
    }

    pub fn for_another_tab(&self) -> Arc<Outbox> {
        let mut state = self.state();
        state.turn += 1;
        state.session = None;
        state.frame = None;
        Arc::new(Outbox {
            shelf: self.shelf.clone(),
            turn: state.turn,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shelf
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn put(&self, put: impl FnOnce(&mut State)) {
        self.change(|state| {
            if state.turn == self.turn {
                put(state);
            }
        });
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.state();
        if !state.ended {
            change(&mut state);
            self.shelf.changed.notify_all();
        }
    }

    pub fn put_session(&self, view: SessionView) {
        self.put(|state| state.session = Some(Box::new(view)));
    }

    pub fn put_frame(&self, meta: FrameMeta, bytes: Arc<Vec<u8>>) {
        self.put(|state| state.frame = Some((meta, bytes)));
    }

    pub fn frame_taken(&self, seq: u64) {
        self.change(|state| {
            if state.untaken == Some(seq) {
                state.untaken = None;
            }
        });
    }

    pub fn end(&self, reason: &str) {
        self.change(|state| {
            state.frame = None;
            state.ending = Some(reason.to_owned());
            state.ended = true;
        });
    }

    pub fn next(&self, wait: Duration) -> Option<Outgoing> {
        let deadline = Instant::now() + wait;
        let mut state = self.state();
        loop {
            if let Some(outgoing) = state.pop() {
                return Some(outgoing);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            state = self
                .shelf
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ImageFormat;
    use crate::testkit::session_view;

    const NOW: Duration = Duration::ZERO;

    fn put(outbox: &Outbox, seq: u64) {
        let meta = FrameMeta {
            seq,
            format: ImageFormat::Jpeg,
            css_width: 390.0,
            css_height: 844.0,
            frozen: None,
            live: 1,
        };
        outbox.put_frame(meta, Arc::new(vec![seq as u8]));
    }

    fn next_frame(outbox: &Outbox) -> Option<u64> {
        match outbox.next(NOW) {
            Some(Outgoing::Frame(meta, bytes)) => {
                assert_eq!(*bytes, [meta.seq as u8]);
                Some(meta.seq)
            }
            Some(other) => panic!("{other:?}"),
            None => None,
        }
    }

    fn view(revision: u64) -> SessionView {
        SessionView {
            revision,
            ..session_view()
        }
    }

    #[test]
    fn a_tab_that_is_no_longer_shown_puts_nothing_into_the_window() {
        let first = Outbox::new();
        first.put_session(view(1));
        put(&first, 1);
        let second = first.for_another_tab();
        first.put_session(view(2));
        put(&first, 2);
        assert_eq!(first.next(NOW), None);
        put(&second, 3);
        assert_eq!(next_frame(&first), Some(3));
        first.frame_taken(3);
        put(&second, 4);
        assert_eq!(next_frame(&first), Some(4));
    }

    #[test]
    fn a_second_frame_replaces_the_first() {
        let outbox = Outbox::new();
        put(&outbox, 1);
        put(&outbox, 2);
        assert_eq!(next_frame(&outbox), Some(2));
    }

    #[test]
    fn the_next_frame_is_held_until_the_last_one_was_taken() {
        let outbox = Outbox::new();
        put(&outbox, 1);
        assert_eq!(next_frame(&outbox), Some(1));
        put(&outbox, 2);
        put(&outbox, 3);
        assert_eq!(next_frame(&outbox), None);
        outbox.frame_taken(1);
        assert_eq!(next_frame(&outbox), Some(3));
        assert_eq!(next_frame(&outbox), None);
    }

    #[test]
    fn taking_another_frame_releases_nothing() {
        let outbox = Outbox::new();
        put(&outbox, 4);
        assert_eq!(next_frame(&outbox), Some(4));
        put(&outbox, 5);
        outbox.frame_taken(3);
        outbox.frame_taken(5);
        assert_eq!(next_frame(&outbox), None);
        outbox.frame_taken(4);
        assert_eq!(next_frame(&outbox), Some(5));
    }

    #[test]
    fn only_the_newest_session_view_is_kept_and_needs_no_frame_to_be_taken() {
        let outbox = Outbox::new();
        put(&outbox, 1);
        assert_eq!(next_frame(&outbox), Some(1));
        outbox.put_session(view(1));
        outbox.put_session(view(2));
        assert_eq!(outbox.next(NOW), Some(Outgoing::Session(Box::new(view(2)))));
        assert_eq!(outbox.next(NOW), None);
    }

    #[test]
    fn the_end_follows_the_last_view_and_nothing_follows_the_end() {
        let outbox = Outbox::new();
        put(&outbox, 1);
        outbox.put_session(view(3));
        outbox.end("closed");
        outbox.end("again");
        outbox.put_session(view(4));
        put(&outbox, 2);
        assert_eq!(outbox.next(NOW), Some(Outgoing::Session(Box::new(view(3)))));
        assert_eq!(
            outbox.next(NOW),
            Some(Outgoing::Ended {
                reason: "closed".into()
            })
        );
        assert_eq!(outbox.next(NOW), None);
    }

    #[test]
    fn a_waiting_writer_wakes_for_a_frame() {
        let outbox = Outbox::new();
        let writer = std::thread::spawn({
            let outbox = outbox.clone();
            move || outbox.next(Duration::from_secs(30))
        });
        put(&outbox, 1);
        assert!(matches!(
            writer.join().unwrap(),
            Some(Outgoing::Frame(meta, _)) if meta.seq == 1
        ));
    }
}
