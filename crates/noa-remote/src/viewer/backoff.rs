use std::time::Duration;

const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(30);
const STABLE_AFTER: Duration = Duration::from_secs(60);

pub(super) struct Backoff(Duration);

impl Backoff {
    pub(super) fn new() -> Self {
        Self(FIRST_WAIT)
    }

    pub(super) fn wait_after(&mut self, up: Duration) -> Duration {
        if up >= STABLE_AFTER {
            self.0 = FIRST_WAIT;
        }
        let wait = self.0;
        self.0 = (wait * 2).min(LONGEST_WAIT);
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_double_to_half_a_minute_and_start_again_after_a_stable_connection() {
        let mut backoff = Backoff::new();
        let mut waits = |up, count| -> Vec<u64> {
            (0..count)
                .map(|_| backoff.wait_after(Duration::from_secs(up)).as_secs())
                .collect()
        };
        assert_eq!(waits(0, 7), [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(waits(59, 1), [30]);
        assert_eq!(waits(60, 1), [1]);
        assert_eq!(waits(0, 2), [2, 4]);
    }
}
