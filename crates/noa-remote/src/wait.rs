use std::io::{self, Read};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use crate::hub::wait_readable;

const WAIT_AT_ONCE: Duration = Duration::from_secs(5);

/// On macOS 26, a recv(2) that begins while another thread calls shutdown(2) on the
/// same Unix socket can sleep until the peer closes, past any SO_RCVTIMEO. A poll(2)
/// before it does not.
pub(crate) struct EndedByShutdown<S>(pub(crate) S);

impl<S: Read + AsFd> Read for EndedByShutdown<S> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while !wait_readable(&self.0, Instant::now() + WAIT_AT_ONCE)? {}
        self.0.read(buffer)
    }
}

#[cfg(test)]
mod tests {
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    #[test]
    fn a_shutdown_ends_a_read_that_begins_while_the_peer_stays() {
        let (ended, wait) = mpsc::channel();
        for _ in 0..20_000 {
            let (ours, _peer) = UnixStream::pair().unwrap();
            let mut reader = EndedByShutdown(ours.try_clone().unwrap());
            let ended = ended.clone();
            thread::spawn(move || ended.send(reader.read(&mut [0]).unwrap()).unwrap());
            ours.shutdown(Shutdown::Both).unwrap();
            assert_eq!(wait.recv_timeout(Duration::from_secs(120)), Ok(0));
        }
    }
}
