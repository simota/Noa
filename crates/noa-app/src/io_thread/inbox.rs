use std::cell::Cell;
use std::time::Instant;

use crossbeam_channel::{Receiver, Select, SelectedOperation, TryRecvError};

pub(super) struct Inbox<'a, T> {
    messages: &'a Receiver<T>,
    ended_a_sleep: Cell<Option<Result<T, TryRecvError>>>,
}

impl<'a, T> Inbox<'a, T> {
    pub(super) fn new(messages: &'a Receiver<T>) -> Self {
        Self {
            messages,
            ended_a_sleep: Cell::new(None),
        }
    }

    pub(super) fn try_recv(&self) -> Result<T, TryRecvError> {
        self.ended_a_sleep
            .take()
            .unwrap_or_else(|| self.messages.try_recv())
    }
}

pub(super) trait EndsASleep<'a> {
    fn watch_in(&self, select: &mut Select<'a>);
    fn take(&self, arrived: SelectedOperation<'a>);
}

impl<'a, T> EndsASleep<'a> for Inbox<'a, T> {
    fn watch_in(&self, select: &mut Select<'a>) {
        select.recv(self.messages);
    }

    fn take(&self, arrived: SelectedOperation<'a>) {
        let message = arrived.recv(self.messages);
        let message = message.map_err(|_| TryRecvError::Disconnected);
        self.ended_a_sleep.set(Some(message));
    }
}

pub(super) struct Sleep<'inbox, 'a, const INBOXES: usize> {
    select: Select<'a>,
    inboxes: [&'inbox dyn EndsASleep<'a>; INBOXES],
}

impl<'inbox, 'a, const INBOXES: usize> Sleep<'inbox, 'a, INBOXES> {
    pub(super) fn new(inboxes: [&'inbox dyn EndsASleep<'a>; INBOXES]) -> Self {
        let mut select = Select::new();
        for inbox in inboxes {
            inbox.watch_in(&mut select);
        }
        Self { select, inboxes }
    }

    /// `Select::ready` and `ready_timeout` call sched_yield(2) four times before they sleep
    /// (crossbeam-channel 0.5.15, `run_ready`), and macOS keeps a thread that yields off a
    /// busy core for up to 10 ms each time, whatever arrives meanwhile. `Select::select`
    /// sleeps at once.
    pub(super) fn until_a_message_or(&mut self, deadline: Option<Instant>) {
        let arrived = match deadline {
            Some(deadline) => self.select.select_deadline(deadline).ok(),
            None => Some(self.select.select()),
        };
        if let Some(arrived) = arrived {
            self.inboxes[arrived.index()].take(arrived);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_that_ends_a_sleep_is_taken_by_it_and_read_first() {
        let (numbers, of_numbers) = crossbeam_channel::unbounded();
        let (_words, of_words) = crossbeam_channel::bounded::<&str>(1);
        let inboxes = (Inbox::new(&of_words), Inbox::new(&of_numbers));
        let mut sleep = Sleep::new([&inboxes.0, &inboxes.1]);
        numbers.send(1).unwrap();
        numbers.send(2).unwrap();
        sleep.until_a_message_or(None);
        assert_eq!(of_numbers.len(), 1);
        assert_eq!(inboxes.0.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(inboxes.1.try_recv(), Ok(1));
        assert_eq!(inboxes.1.try_recv(), Ok(2));
        assert_eq!(inboxes.1.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn a_message_that_is_sent_later_ends_a_sleep() {
        let (numbers, of_numbers) = crossbeam_channel::unbounded();
        let inbox = Inbox::new(&of_numbers);
        let mut sleep = Sleep::new([&inbox]);
        std::thread::scope(|scope| {
            scope.spawn(|| numbers.send(1).unwrap());
            sleep.until_a_message_or(None);
        });
        assert_eq!(inbox.try_recv(), Ok(1));
    }

    #[test]
    fn a_sleep_ends_at_its_deadline_without_a_message() {
        let (_numbers, of_numbers) = crossbeam_channel::unbounded::<u8>();
        let inbox = Inbox::new(&of_numbers);
        Sleep::new([&inbox]).until_a_message_or(Some(Instant::now()));
        assert_eq!(inbox.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn a_channel_whose_senders_are_gone_ends_every_sleep() {
        let (numbers, of_numbers) = crossbeam_channel::unbounded::<u8>();
        let inbox = Inbox::new(&of_numbers);
        let mut sleep = Sleep::new([&inbox]);
        drop(numbers);
        for _ in 0..2 {
            sleep.until_a_message_or(None);
            assert_eq!(inbox.try_recv(), Err(TryRecvError::Disconnected));
        }
    }
}
