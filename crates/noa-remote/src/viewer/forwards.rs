use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::num::NonZeroU16;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use super::Reason;
use crate::ssh::DeviceLink;

const FREE_PORTS_TRIED: usize = 16;

pub(super) trait Way {
    fn is_free(&self, local: u16) -> bool;
    fn any_port(&self) -> Option<u16>;
    fn forward(&self, local: u16, host: NonZeroU16) -> bool;
    fn is_up(&self) -> bool;
}

impl Way for DeviceLink {
    fn is_free(&self, local: u16) -> bool {
        is_free(local)
    }

    fn any_port(&self) -> Option<u16> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        Some(listener.local_addr().ok()?.port())
    }

    fn forward(&self, local: u16, host: NonZeroU16) -> bool {
        self.forward_loopback(local, host).is_ok()
    }

    fn is_up(&self) -> bool {
        DeviceLink::is_up(self).unwrap_or(false)
    }
}

#[derive(Default)]
pub(super) struct Forwards {
    local_by_host: BTreeMap<NonZeroU16, u16>,
}

impl Forwards {
    pub(super) fn local_port(&mut self, host: NonZeroU16, way: &impl Way) -> Result<u16, Reason> {
        if let Some(&local) = self.local_by_host.get(&host)
            && way.forward(local, host)
        {
            return Ok(local);
        }
        let others = std::iter::from_fn(|| way.any_port()).take(FREE_PORTS_TRIED);
        for local in std::iter::once(host.get()).chain(others) {
            if !way.is_free(local) {
                continue;
            }
            if way.forward(local, host) {
                self.local_by_host.insert(host, local);
                return Ok(local);
            }
            if !way.is_up() {
                return Err(Reason::Lost);
            }
        }
        Err(Reason::ThisDevice("no local port is free".to_owned()))
    }

    pub(super) fn restore(&mut self, way: &impl Way) {
        let mut is_lost = false;
        self.local_by_host.retain(|&host, &mut local| {
            if is_lost || (way.is_free(local) && way.forward(local, host)) {
                return true;
            }
            is_lost = !way.is_up();
            is_lost
        });
    }
}

/// OpenSSH `channel_setup_fwd_listener_tcpip` sets SO_REUSEADDR, with which macOS binds a
/// loopback address while a program listens on the wildcard address of the same port. That
/// program would lose its loopback clients.
fn is_free(port: u16) -> bool {
    let addresses: [SocketAddr; 4] = [
        (Ipv4Addr::LOCALHOST, port).into(),
        (Ipv6Addr::LOCALHOST, port).into(),
        (Ipv4Addr::UNSPECIFIED, port).into(),
        (Ipv6Addr::UNSPECIFIED, port).into(),
    ];
    addresses
        .into_iter()
        .all(|address| bind_without_listening(address).is_ok())
}

fn bind_without_listening(address: SocketAddr) -> io::Result<()> {
    let family = match address {
        SocketAddr::V4(_) => libc::AF_INET,
        SocketAddr::V6(_) => libc::AF_INET6,
    };
    // SAFETY: socket takes three integers.
    let socket = unsafe { libc::socket(family, libc::SOCK_STREAM, 0) };
    done(socket)?;
    // SAFETY: `socket` is open, and nothing else owns it.
    let socket = unsafe { OwnedFd::from_raw_fd(socket) };
    // SAFETY: fcntl takes three integers here.
    done(unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
    switch_on(&socket, libc::SOL_SOCKET, libc::SO_REUSEADDR)?;
    match address {
        SocketAddr::V4(address) => {
            // SAFETY: sockaddr_in is plain data, for which zeros are valid.
            let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            raw.sin_family = libc::AF_INET as libc::sa_family_t;
            raw.sin_port = address.port().to_be();
            raw.sin_addr.s_addr = u32::from_ne_bytes(address.ip().octets());
            bind(&socket, &raw)
        }
        SocketAddr::V6(address) => {
            switch_on(&socket, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY)?;
            // SAFETY: sockaddr_in6 is plain data, for which zeros are valid.
            let mut raw: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            raw.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            raw.sin6_port = address.port().to_be();
            raw.sin6_addr.s6_addr = address.ip().octets();
            bind(&socket, &raw)
        }
    }
}

fn switch_on(socket: &OwnedFd, level: libc::c_int, option: libc::c_int) -> io::Result<()> {
    let on: libc::c_int = 1;
    let size = size_of_val(&on) as libc::socklen_t;
    // SAFETY: the pointer is to `size` readable bytes.
    done(unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            option,
            (&raw const on).cast(),
            size,
        )
    })
}

fn bind<A>(socket: &OwnedFd, address: &A) -> io::Result<()> {
    let size = size_of::<A>() as libc::socklen_t;
    // SAFETY: the pointer is to `size` readable bytes, a sockaddr of the socket's family.
    done(unsafe { libc::bind(socket.as_raw_fd(), (&raw const *address).cast(), size) })
}

fn done(result: libc::c_int) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::HashSet;
    use std::io::ErrorKind;
    use std::net::IpAddr;

    use super::*;

    const WEB: NonZeroU16 = NonZeroU16::new(3000).unwrap();
    const API: NonZeroU16 = NonZeroU16::new(8080).unwrap();

    #[derive(Default)]
    struct FakeWay {
        taken: RefCell<HashSet<u16>>,
        taken_unseen: RefCell<HashSet<u16>>,
        forwarded: RefCell<Vec<(u16, u16)>>,
        is_down: Cell<bool>,
        next: Cell<u16>,
    }

    impl FakeWay {
        fn asked(&self) -> Vec<(u16, u16)> {
            self.forwarded.take()
        }
    }

    impl Way for FakeWay {
        fn is_free(&self, local: u16) -> bool {
            !self.taken.borrow().contains(&local)
        }

        fn any_port(&self) -> Option<u16> {
            self.next.set(self.next.get() + 1);
            Some(50_000 + self.next.get())
        }

        fn forward(&self, local: u16, host: NonZeroU16) -> bool {
            self.forwarded.borrow_mut().push((local, host.get()));
            !self.is_down.get() && !self.taken_unseen.borrow().contains(&local)
        }

        fn is_up(&self) -> bool {
            !self.is_down.get()
        }
    }

    #[test]
    fn the_port_of_the_host_is_used_when_it_is_free_here() {
        let (way, mut forwards) = (FakeWay::default(), Forwards::default());
        assert_eq!(forwards.local_port(WEB, &way), Ok(3000));
        assert_eq!(forwards.local_port(API, &way), Ok(8080));
        assert_eq!(forwards.local_port(WEB, &way), Ok(3000));
        assert_eq!(way.asked(), [(3000, 3000), (8080, 8080), (3000, 3000)]);
    }

    #[test]
    fn a_taken_port_is_never_asked_for_and_another_one_stays() {
        let (way, mut forwards) = (FakeWay::default(), Forwards::default());
        way.taken.borrow_mut().extend([3000, 50_001]);
        assert_eq!(forwards.local_port(WEB, &way), Ok(50_002));
        way.taken.borrow_mut().remove(&3000);
        assert_eq!(forwards.local_port(WEB, &way), Ok(50_002));
        assert_eq!(way.asked(), [(50_002, 3000), (50_002, 3000)]);
    }

    #[test]
    fn a_port_that_is_taken_before_ssh_has_it_is_not_used() {
        let (way, mut forwards) = (FakeWay::default(), Forwards::default());
        way.taken_unseen.borrow_mut().insert(3000);
        assert_eq!(forwards.local_port(WEB, &way), Ok(50_001));
        assert_eq!(way.asked(), [(3000, 3000), (50_001, 3000)]);
    }

    #[test]
    fn no_port_is_looked_for_without_end() {
        let (way, mut forwards) = (FakeWay::default(), Forwards::default());
        way.taken.borrow_mut().extend(1..=u16::MAX);
        let none = Err(Reason::ThisDevice("no local port is free".to_owned()));
        assert_eq!(forwards.local_port(WEB, &way), none);
        assert_eq!(way.asked(), []);
    }

    #[test]
    fn a_forward_comes_back_on_its_port_or_is_made_anew_when_asked_for() {
        let (way, mut forwards) = (FakeWay::default(), Forwards::default());
        way.taken.borrow_mut().insert(3000);
        assert_eq!(forwards.local_port(WEB, &way), Ok(50_001));
        assert_eq!(forwards.local_port(API, &way), Ok(8080));
        way.asked();

        forwards.restore(&way);
        assert_eq!(way.asked(), [(50_001, 3000), (8080, 8080)]);

        way.taken.borrow_mut().extend([50_001]);
        way.taken.borrow_mut().remove(&3000);
        forwards.restore(&way);
        assert_eq!(way.asked(), [(8080, 8080)]);
        assert_eq!(forwards.local_port(WEB, &way), Ok(3000));
    }

    #[test]
    fn a_link_that_is_lost_again_forgets_no_forward() {
        let (way, mut forwards) = (FakeWay::default(), Forwards::default());
        way.taken.borrow_mut().insert(3000);
        assert_eq!(forwards.local_port(WEB, &way), Ok(50_001));
        assert_eq!(forwards.local_port(API, &way), Ok(8080));
        way.asked();

        way.is_down.set(true);
        assert_eq!(forwards.local_port(API, &way), Err(Reason::Lost));
        way.asked();
        forwards.restore(&way);
        assert_eq!(way.asked(), [(50_001, 3000)]);

        way.is_down.set(false);
        forwards.restore(&way);
        assert_eq!(way.asked(), [(50_001, 3000), (8080, 8080)]);
    }

    #[test]
    fn a_port_is_taken_by_a_listener_on_any_address_that_loopback_clients_reach() {
        let taken_by: [IpAddr; 4] = [
            Ipv4Addr::LOCALHOST.into(),
            Ipv6Addr::LOCALHOST.into(),
            Ipv4Addr::UNSPECIFIED.into(),
            Ipv6Addr::UNSPECIFIED.into(),
        ];
        for address in taken_by {
            let listener = TcpListener::bind((address, 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            assert!(!is_free(port), "{address}");
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                ErrorKind::WouldBlock,
                "{address}"
            );
        }
    }
}
