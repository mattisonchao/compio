//! A socket created, bound and listened outside compio, as `socket2` or
//! `std::net` would, then adopted with `from_std`.
//!
//! On a real backend the socket comes from libc. Under `--cfg compio_sim` it
//! comes from `sim::new_socket`, `sim::bind_now` and `sim::listen_now`, and
//! must work the same as one set up through compio's own API.
#![cfg(target_os = "linux")]

use std::{
    net::SocketAddr,
    os::fd::{AsRawFd, OwnedFd},
};

use compio_net::{TcpListener, TcpStream, UdpSocket};

#[cfg(not(compio_sim))]
mod raw {
    use std::{net::SocketAddr, os::fd::OwnedFd};

    use compio_runtime::Runtime;
    use socket2::{Domain, SockRef, Socket, Type};

    pub fn socket(ty: i32) -> OwnedFd {
        Socket::new(Domain::IPV4, Type::from(ty), None)
            .unwrap()
            .into()
    }

    pub fn bind(fd: &OwnedFd, addr: SocketAddr) {
        SockRef::from(fd).bind(&addr.into()).unwrap();
    }

    pub fn listen(fd: &OwnedFd) {
        SockRef::from(fd).listen(128).unwrap();
    }

    pub fn run<F: Future>(f: impl FnOnce() -> F) -> F::Output {
        Runtime::new().unwrap().block_on(f())
    }
}

#[cfg(compio_sim)]
mod raw {
    use std::{
        cell::{Cell, RefCell},
        collections::{HashMap, VecDeque},
        io,
        net::SocketAddr,
        os::fd::{AsRawFd, OwnedFd},
        rc::Rc,
        task::{Poll, Waker},
        time::Duration,
    };

    use compio_driver::{
        op::{RecvFlags, SendFlags},
        sim::{self, OpCx, RecvMeta, SimHandle, SimWorld},
    };
    use compio_runtime::Runtime;

    use socket2::SockAddr;

    /// Items waiting for a reader, and the waker of a pending read.
    type Queue<T> = (VecDeque<T>, Option<Waker>);
    /// A payload and its source address.
    type Datagram = (Vec<u8>, SockAddr);

    /// A loopback network: listeners with an accept queue, and datagram
    /// sockets with an inbox.
    #[derive(Default)]
    pub struct Net {
        next: Cell<u64>,
        local: RefCell<HashMap<SimHandle, SockAddr>>,
        listening: RefCell<HashMap<SimHandle, i32>>,
        accepts: RefCell<HashMap<SimHandle, Queue<(SimHandle, SockAddr)>>>,
        inbox: RefCell<HashMap<SimHandle, Queue<Datagram>>>,
    }

    impl Net {
        fn new_handle(&self) -> SimHandle {
            self.next.set(self.next.get() + 1);
            SimHandle::new(self.next.get())
        }

        /// The local address of `h`, binding an ephemeral port if it has none.
        fn local_or_bind(&self, h: SimHandle) -> SockAddr {
            self.local
                .borrow_mut()
                .entry(h)
                .or_insert_with(|| {
                    SocketAddr::from(([127, 0, 0, 1], 50000 + h.get() as u16)).into()
                })
                .clone()
        }

        fn bound_to(&self, addr: &SockAddr) -> Option<SimHandle> {
            let addr = addr.as_socket();
            self.local
                .borrow()
                .iter()
                .find(|(_, a)| a.as_socket() == addr)
                .map(|(h, _)| *h)
        }

        pub fn backlog_of(&self, fd: &OwnedFd) -> Option<i32> {
            let h = sim::handle_of(fd.as_raw_fd()).unwrap();
            self.listening.borrow().get(&h).copied()
        }
    }

    impl SimWorld for Net {
        fn poll(&self, _: Option<Duration>) -> io::Result<()> {
            Ok(())
        }

        fn socket(&self, _: &mut OpCx<'_>, _: i32, _: i32, _: i32) -> Poll<io::Result<SimHandle>> {
            Poll::Ready(Ok(self.new_handle()))
        }

        fn bind(&self, _: &mut OpCx<'_>, h: SimHandle, addr: &SockAddr) -> Poll<io::Result<()>> {
            let mut sa = addr.as_socket().unwrap();
            if sa.port() == 0 {
                sa.set_port(40000 + h.get() as u16);
            }
            self.local.borrow_mut().insert(h, sa.into());
            Poll::Ready(Ok(()))
        }

        fn listen(&self, _: &mut OpCx<'_>, h: SimHandle, backlog: i32) -> Poll<io::Result<()>> {
            self.listening.borrow_mut().insert(h, backlog);
            Poll::Ready(Ok(()))
        }

        fn connect(&self, _: &mut OpCx<'_>, h: SimHandle, addr: &SockAddr) -> Poll<io::Result<()>> {
            let Some(listener) = self
                .bound_to(addr)
                .filter(|l| self.listening.borrow().contains_key(l))
            else {
                return Poll::Ready(Err(io::ErrorKind::ConnectionRefused.into()));
            };
            let peer = self.local_or_bind(h);
            let server = self.new_handle();
            let mut accepts = self.accepts.borrow_mut();
            let (queue, waker) = accepts.entry(listener).or_default();
            queue.push_back((server, peer));
            if let Some(w) = waker.take() {
                w.wake();
            }
            Poll::Ready(Ok(()))
        }

        fn accept(
            &self,
            cx: &mut OpCx<'_>,
            h: SimHandle,
        ) -> Poll<io::Result<(SimHandle, SockAddr)>> {
            let mut accepts = self.accepts.borrow_mut();
            let (queue, waker) = accepts.entry(h).or_default();
            match queue.pop_front() {
                Some(conn) => Poll::Ready(Ok(conn)),
                None => {
                    *waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        }

        fn send_msg(
            &self,
            _: &mut OpCx<'_>,
            h: SimHandle,
            bufs: &[io::IoSlice<'_>],
            _: &[u8],
            addr: Option<&SockAddr>,
            _: SendFlags,
        ) -> Poll<io::Result<usize>> {
            let data: Vec<u8> = bufs.iter().flat_map(|b| b.iter().copied()).collect();
            let from = self.local_or_bind(h);
            if let Some(to) = addr.and_then(|a| self.bound_to(a)) {
                let mut inbox = self.inbox.borrow_mut();
                let (queue, waker) = inbox.entry(to).or_default();
                queue.push_back((data.clone(), from));
                if let Some(w) = waker.take() {
                    w.wake();
                }
            }
            Poll::Ready(Ok(data.len()))
        }

        fn recv_msg(
            &self,
            cx: &mut OpCx<'_>,
            h: SimHandle,
            bufs: &mut [&mut [u8]],
            _: &mut [u8],
            _: RecvFlags,
        ) -> Poll<io::Result<RecvMeta>> {
            let mut inbox = self.inbox.borrow_mut();
            let (queue, waker) = inbox.entry(h).or_default();
            match queue.pop_front() {
                Some((data, from)) => {
                    let n = data.len().min(bufs[0].len());
                    bufs[0][..n].copy_from_slice(&data[..n]);
                    let mut meta = RecvMeta::new(n);
                    meta.addr = Some(from);
                    Poll::Ready(Ok(meta))
                }
                None => {
                    *waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        }

        fn local_addr(&self, h: SimHandle) -> io::Result<SockAddr> {
            self.local
                .borrow()
                .get(&h)
                .cloned()
                .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))
        }

        fn setsockopt(&self, _: SimHandle, _: i32, _: i32, _: &[u8]) -> io::Result<()> {
            Ok(())
        }
    }

    thread_local! {
        static NET: RefCell<Option<Rc<Net>>> = const { RefCell::new(None) };
    }

    pub fn net() -> Rc<Net> {
        NET.with_borrow(|n| n.clone().unwrap())
    }

    pub fn socket(ty: i32) -> OwnedFd {
        sim::new_socket(libc::AF_INET, ty, 0).unwrap()
    }

    pub fn bind(fd: &OwnedFd, addr: SocketAddr) {
        sim::bind_now(fd.as_raw_fd(), &addr.into()).unwrap();
    }

    pub fn listen(fd: &OwnedFd) {
        sim::listen_now(fd.as_raw_fd(), 128).unwrap();
        assert_eq!(net().backlog_of(fd), Some(128));
    }

    pub fn run<F: Future>(f: impl FnOnce() -> F) -> F::Output {
        let world = Rc::new(Net::default());
        NET.with_borrow_mut(|n| *n = Some(world.clone()));
        let _guard = sim::install(world).unwrap();
        Runtime::new().unwrap().block_on(f())
    }
}

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

#[test]
fn tcp_listener_from_std() {
    raw::run(async || {
        let fd: OwnedFd = raw::socket(libc::SOCK_STREAM);
        raw::bind(&fd, loopback());
        raw::listen(&fd);
        let listener = TcpListener::from_std(std::net::TcpListener::from(fd)).unwrap();
        let addr = listener.local_addr().unwrap();
        assert_ne!(addr.port(), 0);

        // The connection is queued at the listener before it is accepted.
        let client = TcpStream::connect(addr).await.unwrap();
        let (_server, peer) = listener.accept().await.unwrap();
        assert_eq!(peer, client.local_addr().unwrap());
    });
}

#[test]
fn udp_socket_from_std() {
    raw::run(async || {
        let fd: OwnedFd = raw::socket(libc::SOCK_DGRAM);
        raw::bind(&fd, loopback());
        let server = UdpSocket::from_std(std::net::UdpSocket::from(fd)).unwrap();
        let addr = server.local_addr().unwrap();
        assert_ne!(addr.port(), 0);
        assert!(server.as_raw_fd() >= 0);

        let client = UdpSocket::bind(loopback()).await.unwrap();
        client.send_to(b"ping".to_vec(), addr).await.unwrap();
        let ((n, from), buf) = server.recv_from(Vec::with_capacity(16)).await.unwrap();
        assert_eq!(&buf[..n], b"ping");
        assert_eq!(from, client.local_addr().unwrap());

        server.send_to(b"pong".to_vec(), from).await.unwrap();
        let ((n, from), buf) = client.recv_from(Vec::with_capacity(16)).await.unwrap();
        assert_eq!(&buf[..n], b"pong");
        assert_eq!(from, addr);
    });
}
