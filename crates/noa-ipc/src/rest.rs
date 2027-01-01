use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

pub fn wake_pair() -> io::Result<(Waker, Wakes)> {
    let (waker, wakes) = UnixStream::pair()?;
    waker.set_nonblocking(true)?;
    wakes.set_nonblocking(true)?;
    Ok((Waker(waker), Wakes(wakes)))
}

#[derive(Debug)]
pub struct Waker(UnixStream);

impl Waker {
    pub fn wake(&self) {
        let _ = (&self.0).write(&[0]);
    }
}

#[derive(Debug)]
pub struct Wakes(UnixStream);

impl Wakes {
    pub fn sleep(&self, socket: Option<RawFd>, until: Option<Instant>) -> bool {
        // POSIX poll(): an entry whose fd is negative is ignored.
        let mut polled = [self.0.as_raw_fd(), socket.unwrap_or(-1)].map(readable);
        let was_interrupted = poll(&mut polled, milliseconds_until(until)) < 0;
        if polled[0].revents != 0 {
            let mut wakes = [0; 64];
            while matches!((&self.0).read(&mut wakes), Ok(length) if length == wakes.len()) {}
        }
        let is_socket_ready = polled[1].revents != 0;
        is_socket_ready || was_interrupted
    }
}

pub(crate) fn has_something_to_read(socket: RawFd) -> bool {
    poll(&mut [readable(socket)], 0) != 0
}

pub(crate) fn has_something_to_read_within(socket: RawFd, patience: Duration) -> bool {
    let until = Instant::now() + patience;
    loop {
        let ready = poll(&mut [readable(socket)], milliseconds_until(Some(until)));
        if ready >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return ready != 0;
        }
    }
}

fn readable(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

fn poll(polled: &mut [libc::pollfd], milliseconds: libc::c_int) -> libc::c_int {
    // SAFETY: the pointer and the length are those of `polled`.
    unsafe {
        libc::poll(
            polled.as_mut_ptr(),
            polled.len() as libc::nfds_t,
            milliseconds,
        )
    }
}

fn milliseconds_until(until: Option<Instant>) -> libc::c_int {
    until.map_or(-1, |until| {
        let left = until.saturating_duration_since(Instant::now());
        i32::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(5);

    fn slept(wakes: &Wakes) -> bool {
        let until = Instant::now() + SHORT;
        wakes.sleep(None, Some(until));
        Instant::now() >= until
    }

    #[test]
    fn wakes_from_before_a_sleep_end_that_one_and_no_later_one() {
        let (waker, wakes) = wake_pair().unwrap();
        for _ in 0..1_000 {
            waker.wake();
        }
        wakes.sleep(None, None);
        assert!(slept(&wakes));
    }

    #[test]
    fn what_was_written_to_the_socket_before_a_sleep_ends_it() {
        let (_waker, wakes) = wake_pair().unwrap();
        let (mut near, far) = UnixStream::pair().unwrap();
        assert!(!has_something_to_read(far.as_raw_fd()));
        near.write_all(b"k").unwrap();
        assert!(has_something_to_read(far.as_raw_fd()));
        assert!(wakes.sleep(Some(far.as_raw_fd()), None));
    }
}
