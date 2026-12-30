//! Takes the pictures of a screen beside its input, for a device whose pictures take so
//! long that neither may wait for the other.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::Scope;
use std::time::{Duration, Instant};

use super::adb::LONG_PRESS;
use super::live::Shot;
use crate::error::{Error, Result};

const PAUSE_WHILE_IT_MOVES: Duration = Duration::from_millis(16);
const PAUSE_AT_REST: Duration = Duration::from_millis(100);
/// How long a screen that has not changed yet may still answer an input.
const ANSWERS_WITHIN: Duration = Duration::from_millis(500);

pub trait Camera: Send + Sync {
    /// Several threads may take pictures at once.
    fn take(&self) -> Result<Shot>;

    /// Tells that this is the newest picture, so that the input fits its size.
    fn is_newest(&self, shot: &Shot);
}

/// One picture at a time is taken, and a second one beside it when an input came after
/// the first was begun: that one cannot show what the input did.
pub(super) struct Studio<'a, S> {
    camera: Arc<dyn Camera>,
    show: &'a S,
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    last_begun: u64,
    last_shown: u64,
    shown: Option<Shot>,
    under_way: usize,
    is_outdated: bool,
    stirred: Option<Instant>,
    held_until: Option<Instant>,
    due: Instant,
    failure: Option<Error>,
    is_closed: bool,
}

pub(super) const WORKERS: usize = 2;

impl<'a, S: Fn(Shot) + Sync> Studio<'a, S> {
    pub fn new(camera: Arc<dyn Camera>, show: &'a S) -> Studio<'a, S> {
        Studio {
            camera,
            show,
            state: Mutex::new(State {
                last_begun: 0,
                last_shown: 0,
                shown: None,
                under_way: 0,
                is_outdated: false,
                stirred: None,
                held_until: None,
                due: Instant::now(),
                failure: None,
                is_closed: false,
            }),
            changed: Condvar::new(),
        }
    }

    pub fn open<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>) {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                while let Some(number) = self.begin() {
                    self.finish(number, self.camera.take());
                }
            });
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the time of the next picture and numbers it.
    fn begin(&self) -> Option<u64> {
        let mut state = self.state();
        loop {
            if state.is_closed {
                return None;
            }
            let now = Instant::now();
            let time = match (state.is_outdated, state.under_way) {
                (true, _) => Some(now),
                (false, 0) => Some(state.due),
                (false, _) => None,
            };
            let time = time.map(|time| state.held_until.map_or(time, |held| time.max(held)));
            state = match time {
                Some(time) if time <= now => {
                    state.is_outdated = false;
                    state.under_way += 1;
                    state.last_begun += 1;
                    return Some(state.last_begun);
                }
                Some(time) => {
                    let waited = self.changed.wait_timeout(state, time - now);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
                None => {
                    let waited = self.changed.wait(state);
                    waited.unwrap_or_else(PoisonError::into_inner)
                }
            };
        }
    }

    fn finish(&self, number: u64, taken: Result<Shot>) {
        let mut state = self.state();
        state.under_way -= 1;
        let mut is_moving = false;
        match taken {
            Err(error) => {
                state.failure.get_or_insert(error);
                state.is_closed = true;
            }
            Ok(shot) if number > state.last_shown => {
                state.last_shown = number;
                self.camera.is_newest(&shot);
                is_moving = state.shown.as_ref() != Some(&shot);
                if is_moving {
                    (self.show)(shot.clone());
                    state.shown = Some(shot);
                }
            }
            Ok(_) => {}
        }
        let may_answer = |stirred: Instant| stirred.elapsed() < ANSWERS_WITHIN;
        let pause = match is_moving || state.stirred.is_some_and(may_answer) {
            true => PAUSE_WHILE_IT_MOVES,
            false => PAUSE_AT_REST,
        };
        state.due = Instant::now() + pause;
        drop(state);
        self.changed.notify_all();
    }

    /// Tells that a finger is about to go down. Until it moves, is lifted or presses for
    /// long, no picture is begun: a device that is busy with one would lift it late, and
    /// a tap would become a long press.
    pub fn hold(&self) {
        self.state().held_until = Some(Instant::now() + LONG_PRESS);
    }

    /// Tells that an input was given that the screen may answer.
    pub fn stir(&self) {
        let mut state = self.state();
        state.held_until = None;
        state.is_outdated = true;
        state.stirred = Some(Instant::now());
        drop(state);
        self.changed.notify_all();
    }

    pub fn failure(&self) -> Option<Error> {
        self.state().failure.take()
    }

    /// Takes a still by other means. No picture is shown until it is there, and none that
    /// was begun before it.
    pub fn still<T>(
        &self,
        take: impl FnOnce() -> Result<T>,
        shot_of: impl FnOnce(&T) -> Shot,
    ) -> Result<T> {
        let mut state = self.state();
        let still = take()?;
        let shot = shot_of(&still);
        state.last_shown = state.last_begun;
        state.shown = Some(shot.clone());
        (self.show)(shot);
        Ok(still)
    }

    pub fn close(&self) {
        self.state().is_closed = true;
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;
    use crate::error::ErrorCode;
    use crate::frame::Rgba;

    const LONGEST_WAIT: Duration = Duration::from_secs(20);
    const A_WHILE: Duration = Duration::from_millis(250);

    /// Tells of every picture that is begun, and takes it when the test says what it shows.
    struct Fake {
        begun: Mutex<mpsc::Sender<mpsc::Sender<Result<Shot>>>>,
        newest: Mutex<Vec<f64>>,
    }

    impl Camera for Fake {
        fn take(&self) -> Result<Shot> {
            let (end, ended) = mpsc::channel();
            let _ = self.begun.lock().unwrap().send(end);
            let gone = |_| Error::new(ErrorCode::Unavailable, "the test is over");
            ended.recv().map_err(gone)?
        }

        fn is_newest(&self, shot: &Shot) {
            self.newest.lock().unwrap().push(shot.size.0);
        }
    }

    fn shot(shade: u8) -> Shot {
        let image = Rgba {
            width: 1,
            height: 1,
            pixels: vec![shade; 4],
        };
        Shot {
            image: Arc::new(image),
            size: (shade.into(), 1.0),
        }
    }

    struct Bench<'a> {
        begun: mpsc::Receiver<mpsc::Sender<Result<Shot>>>,
        shown: mpsc::Receiver<u8>,
        camera: &'a Fake,
    }

    impl Bench<'_> {
        fn next(&self) -> mpsc::Sender<Result<Shot>> {
            self.begun.recv_timeout(LONGEST_WAIT).expect("a picture")
        }

        fn shown(&self) -> u8 {
            self.shown.recv_timeout(LONGEST_WAIT).expect("a shot")
        }

        fn begins_none(&self) -> bool {
            self.begun.recv_timeout(A_WHILE).is_err()
        }
    }

    fn in_a_studio(test: impl FnOnce(&Studio<&(dyn Fn(Shot) + Sync)>, &Bench)) {
        let (begin, begun) = mpsc::channel();
        let (tell, shown) = mpsc::channel();
        let camera = Arc::new(Fake {
            begun: Mutex::new(begin),
            newest: Mutex::default(),
        });
        let show = move |shot: Shot| tell.send(shot.image.pixels[0]).unwrap();
        let show: &(dyn Fn(Shot) + Sync) = &show;
        let studio = Studio::new(camera.clone(), &show);
        thread::scope(|scope| {
            studio.open(scope);
            let bench = Bench {
                begun,
                shown,
                camera: &camera,
            };
            test(&studio, &bench);
            studio.close();
        });
    }

    #[test]
    fn after_an_input_a_picture_is_begun_without_waiting_for_an_older_one() {
        in_a_studio(|studio, bench| {
            let old = bench.next();
            assert!(bench.begins_none(), "one is enough while nothing happens");
            studio.stir();
            let new = bench.next();
            studio.stir();
            assert!(bench.begins_none(), "no more than two are taken at once");
            new.send(Ok(shot(2))).unwrap();
            assert_eq!(bench.shown(), 2);
            let newer = bench.next();
            old.send(Ok(shot(1))).unwrap();
            newer.send(Ok(shot(3))).unwrap();
            assert_eq!(bench.shown(), 3, "the older one came too late");
            assert_eq!(*bench.camera.newest.lock().unwrap(), [2.0, 3.0]);
        });
    }

    #[test]
    fn a_picture_is_shown_once_and_again_after_another() {
        in_a_studio(|_, bench| {
            for shade in [1, 1, 2, 1] {
                bench.next().send(Ok(shot(shade))).unwrap();
            }
            bench.next();
            assert_eq!(bench.shown.try_iter().collect::<Vec<_>>(), [1, 2, 1]);
        });
    }

    #[test]
    fn no_picture_is_begun_during_a_short_press_and_one_is_as_the_finger_moves() {
        in_a_studio(|studio, bench| {
            let first = bench.next();
            studio.hold();
            first.send(Ok(shot(1))).unwrap();
            assert!(bench.begins_none());
            studio.stir();
            let moved = bench.next();
            studio.hold();
            let pressed = Instant::now();
            moved.send(Ok(shot(2))).unwrap();
            bench.next();
            assert!(pressed.elapsed() >= LONG_PRESS - Duration::from_millis(20));
        });
    }

    #[test]
    fn nothing_begun_before_a_still_is_shown_after_it() {
        in_a_studio(|studio, bench| {
            bench.next().send(Ok(shot(1))).unwrap();
            assert_eq!(bench.shown(), 1);
            let old = bench.next();
            studio.still(|| Ok(()), |()| shot(2)).unwrap();
            assert_eq!(bench.shown(), 2);
            old.send(Ok(shot(1))).unwrap();
            let returned = bench.next();
            assert!(bench.shown.try_recv().is_err());
            returned.send(Ok(shot(1))).unwrap();
            assert_eq!(bench.shown(), 1, "the screen went back to what it was");
        });
    }

    #[test]
    fn a_still_that_failed_leaves_the_pictures_going() {
        in_a_studio(|studio, bench| {
            let going = bench.next();
            let error = Error::new(ErrorCode::Timeout, "no still");
            assert!(studio.still(|| Err::<(), _>(error), |()| shot(9)).is_err());
            going.send(Ok(shot(1))).unwrap();
            assert_eq!(bench.shown(), 1);
        });
    }

    #[test]
    fn a_failure_is_told_once_and_ends_the_pictures() {
        in_a_studio(|studio, bench| {
            assert!(studio.failure().is_none());
            let failed = Error::new(ErrorCode::Unavailable, "closed");
            bench.next().send(Err(failed)).unwrap();
            assert!(bench.begins_none());
            assert_eq!(studio.failure().unwrap().message, "closed");
        });
    }
}
