//! Tests of the simulation backend, run with `RUSTFLAGS="--cfg compio_sim"`.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    ffi::{CStr, CString},
    io,
    net::{Shutdown, SocketAddr},
    os::fd::{AsRawFd, OwnedFd},
    rc::Rc,
    task::{Poll, Waker},
    time::Duration,
};

use compio_buf::BufResult;
use compio_driver::{
    DriverType, OpCode, Proactor, PushEntry, SharedFd, ToSharedFd,
    op::{
        Accept, Asyncify, Bind, CloseFile, CloseSocket, Connect, CreateSocket, CurrentDir,
        FileStat, Listen, Mode, OFlags, OpenFile, ReadAt, Recv, RecvFlags, Send, SendFlags,
        Sync as SyncOp, WriteAt,
    },
    sim::{self, OpCx, OpId, RecvMeta, SimHandle, SimWorld},
};
use socket2::{SockAddr, Socket};

/// A loopback world: connected stream pairs and a flat file map.
#[derive(Default)]
struct Loopback {
    next: Cell<u64>,
    log: RefCell<Vec<String>>,
    polls: RefCell<Vec<Option<Duration>>>,
    sockets: RefCell<HashMap<SimHandle, Sock>>,
    // listener -> (accepted handles with peer address, accept waker)
    backlog: RefCell<HashMap<SimHandle, Backlog>>,
    files: RefCell<HashMap<CString, Vec<u8>>>,
    open: RefCell<HashMap<SimHandle, CString>>,
}

/// Connections waiting to be accepted, and the waker of a pending accept.
type Backlog = (VecDeque<SimHandle>, Option<Waker>);

#[derive(Default)]
struct Sock {
    peer: Option<SimHandle>,
    inbox: VecDeque<u8>,
    peer_closed: bool,
    reader: Option<Waker>,
}

impl Loopback {
    fn new_handle(&self) -> SimHandle {
        let id = self.next.get() + 1;
        self.next.set(id);
        SimHandle::new(id)
    }

    fn log(&self, entry: impl Into<String>) {
        self.log.borrow_mut().push(entry.into());
    }

    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.log.borrow_mut())
    }
}

fn addr() -> SockAddr {
    SockAddr::from("10.0.0.1:80".parse::<SocketAddr>().unwrap())
}

impl SimWorld for Loopback {
    fn poll(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.polls.borrow_mut().push(timeout);
        Ok(())
    }

    fn cancel(&self, op: OpId) {
        self.log(format!("cancel {}", op.get()));
    }

    fn close(&self, h: SimHandle) {
        self.log(format!("close {}", h.get()));
        let peer = self.sockets.borrow_mut().remove(&h).and_then(|s| s.peer);
        let mut sockets = self.sockets.borrow_mut();
        if let Some(peer) = peer.and_then(|p| sockets.get_mut(&p)) {
            peer.peer_closed = true;
            if let Some(w) = peer.reader.take() {
                w.wake();
            }
        }
        self.open.borrow_mut().remove(&h);
    }

    fn socket(&self, _: &mut OpCx<'_>, _: i32, _: i32, _: i32) -> Poll<io::Result<SimHandle>> {
        let h = self.new_handle();
        self.sockets.borrow_mut().insert(h, Sock::default());
        Poll::Ready(Ok(h))
    }

    fn bind(&self, _: &mut OpCx<'_>, h: SimHandle, _: &SockAddr) -> Poll<io::Result<()>> {
        self.log(format!("bind {}", h.get()));
        Poll::Ready(Ok(()))
    }

    fn listen(&self, _: &mut OpCx<'_>, h: SimHandle, _: i32) -> Poll<io::Result<()>> {
        self.backlog.borrow_mut().entry(h).or_default();
        Poll::Ready(Ok(()))
    }

    fn connect(&self, _: &mut OpCx<'_>, h: SimHandle, _: &SockAddr) -> Poll<io::Result<()>> {
        // Connect to the first listener.
        let mut backlog = self.backlog.borrow_mut();
        let Some((queue, waker)) = backlog.values_mut().next() else {
            return Poll::Ready(Err(io::ErrorKind::ConnectionRefused.into()));
        };
        let server = self.new_handle();
        let mut sockets = self.sockets.borrow_mut();
        sockets.insert(
            server,
            Sock {
                peer: Some(h),
                ..Default::default()
            },
        );
        sockets.get_mut(&h).unwrap().peer = Some(server);
        queue.push_back(server);
        if let Some(w) = waker.take() {
            w.wake();
        }
        Poll::Ready(Ok(()))
    }

    fn accept(&self, cx: &mut OpCx<'_>, h: SimHandle) -> Poll<io::Result<(SimHandle, SockAddr)>> {
        let mut backlog = self.backlog.borrow_mut();
        let (queue, waker) = backlog.get_mut(&h).expect("listening");
        match queue.pop_front() {
            Some(conn) => Poll::Ready(Ok((conn, addr()))),
            None => {
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }

    fn shutdown(&self, _: &mut OpCx<'_>, _: SimHandle, _: Shutdown) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn send_msg(
        &self,
        _: &mut OpCx<'_>,
        h: SimHandle,
        bufs: &[io::IoSlice<'_>],
        _: &[u8],
        _: Option<&SockAddr>,
        _: SendFlags,
    ) -> Poll<io::Result<usize>> {
        let mut sockets = self.sockets.borrow_mut();
        let peer = sockets[&h].peer.ok_or(io::ErrorKind::NotConnected)?;
        let peer = sockets.get_mut(&peer).ok_or(io::ErrorKind::BrokenPipe)?;
        let mut n = 0;
        for buf in bufs {
            peer.inbox.extend(buf.iter());
            n += buf.len();
        }
        if let Some(w) = peer.reader.take() {
            w.wake();
        }
        Poll::Ready(Ok(n))
    }

    fn recv_msg(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        bufs: &mut [&mut [u8]],
        _: &mut [u8],
        _: RecvFlags,
    ) -> Poll<io::Result<RecvMeta>> {
        let mut sockets = self.sockets.borrow_mut();
        let sock = sockets.get_mut(&h).unwrap();
        if sock.inbox.is_empty() {
            if sock.peer_closed {
                return Poll::Ready(Ok(RecvMeta::new(0)));
            }
            sock.reader = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let mut n = 0;
        for buf in bufs.iter_mut() {
            for b in buf.iter_mut() {
                match sock.inbox.pop_front() {
                    Some(v) => {
                        *b = v;
                        n += 1;
                    }
                    None => return Poll::Ready(Ok(RecvMeta::new(n))),
                }
            }
        }
        Poll::Ready(Ok(RecvMeta::new(n)))
    }

    fn open(
        &self,
        _: &mut OpCx<'_>,
        dir: Option<SimHandle>,
        path: &CStr,
        flags: OFlags,
        _: Mode,
    ) -> Poll<io::Result<SimHandle>> {
        assert_eq!(dir, None);
        let mut files = self.files.borrow_mut();
        if !files.contains_key(path) {
            if !flags.contains(OFlags::CREATE) {
                return Poll::Ready(Err(io::ErrorKind::NotFound.into()));
            }
            files.insert(path.to_owned(), Vec::new());
        }
        let h = self.new_handle();
        self.open.borrow_mut().insert(h, path.to_owned());
        Poll::Ready(Ok(h))
    }

    fn write_at(
        &self,
        _: &mut OpCx<'_>,
        h: SimHandle,
        offset: u64,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let path = self.open.borrow()[&h].clone();
        let mut files = self.files.borrow_mut();
        let data = files.get_mut(&path).unwrap();
        let end = offset as usize + buf.len();
        if data.len() < end {
            data.resize(end, 0);
        }
        data[offset as usize..end].copy_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn read_at(
        &self,
        _: &mut OpCx<'_>,
        h: SimHandle,
        offset: u64,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let path = self.open.borrow()[&h].clone();
        let files = self.files.borrow();
        let data = files[&path].get(offset as usize..).unwrap_or(&[]);
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        Poll::Ready(Ok(n))
    }

    fn sync(&self, _: &mut OpCx<'_>, h: SimHandle, datasync: bool) -> Poll<io::Result<()>> {
        self.log(format!("sync {} {datasync}", h.get()));
        Poll::Ready(Ok(()))
    }

    fn local_addr(&self, _: SimHandle) -> io::Result<SockAddr> {
        Ok(addr())
    }
}

fn setup() -> (Rc<Loopback>, sim::WorldGuard, Proactor) {
    let world = Rc::new(Loopback::default());
    let guard = sim::install(world.clone()).unwrap();
    let proactor = Proactor::new().unwrap();
    (world, guard, proactor)
}

/// Push an op, check that it does not complete inside `push`, and poll until
/// it completes.
fn run<T: OpCode + 'static>(p: &mut Proactor, op: T) -> BufResult<usize, T> {
    let mut key = match p.push(op) {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("op completed inside push"),
    };
    for _ in 0..16 {
        p.poll(Some(Duration::ZERO)).unwrap();
        match p.pop(key) {
            PushEntry::Ready(res) => return res,
            PushEntry::Pending(k) => key = k,
        }
    }
    panic!("op did not complete");
}

fn socket(p: &mut Proactor) -> SharedFd<Socket> {
    let BufResult(res, op) = run(p, CreateSocket::new(libc::AF_INET, libc::SOCK_STREAM, 0));
    res.unwrap();
    SharedFd::new(compio_buf::IntoInner::into_inner(op))
}

#[test]
fn needs_a_world() {
    let err = Proactor::new().err().expect("no world installed");
    assert_eq!(err.kind(), io::ErrorKind::Other);
}

#[test]
fn contexts_nest() {
    let (_world, _guard, mut p) = setup();
    let s = socket(&mut p);
    let raw = s.as_raw_fd();
    assert_eq!(sim::handle_of(raw).unwrap(), SimHandle::new(1));
    {
        // Another context has its own fd table.
        let other = sim::SimContext::new(Rc::new(Loopback::default())).unwrap();
        let _inner = other.enter();
        assert!(sim::handle_of(raw).is_err());
        // The driver keeps the context it was built in.
        run(&mut p, Listen::new(s.clone(), 1)).0.unwrap();
    }
    assert_eq!(sim::handle_of(raw).unwrap(), SimHandle::new(1));
}

#[test]
fn driver_type() {
    let (_world, _guard, p) = setup();
    assert_eq!(p.driver_type(), DriverType::Sim);
    assert!(p.driver_type().is_sim());
}

#[test]
fn tcp_stream_round_trip() {
    let (world, _guard, mut p) = setup();
    let listener = socket(&mut p);
    run(&mut p, Bind::new(listener.clone(), addr())).0.unwrap();
    run(&mut p, Listen::new(listener.clone(), 128)).0.unwrap();

    // Accept waits for the connect.
    let accept = match p.push(Accept::new(listener.clone())) {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("op completed inside push"),
    };
    p.poll(Some(Duration::ZERO)).unwrap();
    let accept = match p.pop(accept) {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("accept completed without a connection"),
    };

    let client = socket(&mut p);
    run(&mut p, Connect::new(client.clone(), addr())).0.unwrap();
    p.poll(Some(Duration::ZERO)).unwrap();
    let BufResult(res, op) = match p.pop(accept) {
        PushEntry::Ready(res) => res,
        PushEntry::Pending(_) => panic!("accept was not woken"),
    };
    res.unwrap();
    let (server, peer) = compio_buf::IntoInner::into_inner(op);
    assert_eq!(peer.as_socket(), addr().as_socket());
    let server = SharedFd::new(server);

    let BufResult(res, _) = run(
        &mut p,
        Send::new(client.clone(), b"hello".to_vec(), SendFlags::empty()),
    );
    assert_eq!(res.unwrap(), 5);
    let BufResult(res, buf) = run(
        &mut p,
        Recv::new(server.clone(), Vec::with_capacity(16), RecvFlags::empty()),
    );
    let n = res.unwrap();
    let mut buf = compio_buf::IntoInner::into_inner(buf);
    // SAFETY: the driver reports `n` initialized bytes.
    unsafe { buf.set_len(n) };
    assert_eq!(&buf[..], b"hello");

    // Explicit close of the client: the server reads EOF.
    let client = client.try_unwrap().ok().unwrap();
    run(&mut p, CloseSocket::new(client.into())).0.unwrap();
    let BufResult(res, _) = run(
        &mut p,
        Recv::new(server.clone(), Vec::with_capacity(16), RecvFlags::empty()),
    );
    assert_eq!(res.unwrap(), 0);
    assert!(world.take_log().contains(&"close 2".to_string()));

    // The sync queries reach the world through the fd table.
    let h = sim::handle_of(server.as_raw_fd()).unwrap();
    assert_eq!(h, SimHandle::new(3));
    assert!(sim::handle_of(0).is_err());
}

#[test]
fn recv_waits_and_is_woken() {
    let (_world, _guard, mut p) = setup();
    let listener = socket(&mut p);
    run(&mut p, Listen::new(listener.clone(), 1)).0.unwrap();
    let client = socket(&mut p);
    run(&mut p, Connect::new(client.clone(), addr())).0.unwrap();
    let BufResult(res, op) = run(&mut p, Accept::new(listener.clone()));
    res.unwrap();
    let server = SharedFd::new(compio_buf::IntoInner::into_inner(op).0);

    let recv = match p.push(Recv::new(
        server.clone(),
        Vec::with_capacity(4),
        RecvFlags::empty(),
    )) {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("op completed inside push"),
    };
    p.poll(Some(Duration::ZERO)).unwrap();
    let recv = match p.pop(recv) {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("recv completed with no data"),
    };
    run(
        &mut p,
        Send::new(client.clone(), vec![1, 2], SendFlags::empty()),
    )
    .0
    .unwrap();
    // The send woke the recv; it completes in this poll.
    p.poll(Some(Duration::ZERO)).unwrap();
    match p.pop(recv) {
        PushEntry::Ready(BufResult(res, _)) => assert_eq!(res.unwrap(), 2),
        PushEntry::Pending(_) => panic!("recv was not woken"),
    }
}

#[test]
fn cancel_reaches_the_world() {
    let (world, _guard, mut p) = setup();
    let listener = socket(&mut p);
    run(&mut p, Listen::new(listener.clone(), 1)).0.unwrap();
    let key = match p.push(Accept::new(listener.clone())) {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("op completed inside push"),
    };
    p.poll(Some(Duration::ZERO)).unwrap();
    world.take_log();
    let cancel = p.register_cancel(&key);
    assert!(p.cancel_token(cancel));
    assert_eq!(world.take_log(), vec!["cancel 3".to_string()]);
    p.poll(Some(Duration::ZERO)).unwrap();
    match p.pop(key) {
        PushEntry::Ready(BufResult(res, _)) => {
            assert_eq!(res.unwrap_err().raw_os_error(), Some(libc::ECANCELED))
        }
        PushEntry::Pending(_) => panic!("cancelled op did not complete"),
    }
}

#[test]
fn dropped_fds_close_in_handle_order() {
    let (world, _guard, mut p) = setup();
    let a = socket(&mut p);
    let b = socket(&mut p);
    let c = socket(&mut p);
    world.take_log();
    drop(c);
    drop(a);
    // Nothing is reported until the driver polls.
    assert!(world.take_log().is_empty());
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(world.take_log(), vec!["close 1", "close 3"]);
    drop(b);
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(world.take_log(), vec!["close 2"]);
}

#[test]
fn file_ops() {
    let (world, _guard, mut p) = setup();
    let path = CString::new("/data/x").unwrap();
    let BufResult(res, _) = run(
        &mut p,
        OpenFile::new(
            CurrentDir,
            path.clone(),
            OFlags::RDWR,
            Mode::from_raw_mode(0o644),
        ),
    );
    assert_eq!(res.unwrap_err().kind(), io::ErrorKind::NotFound);

    let BufResult(res, op) = run(
        &mut p,
        OpenFile::new(
            CurrentDir,
            path,
            OFlags::RDWR | OFlags::CREATE,
            Mode::from_raw_mode(0o644),
        ),
    );
    res.unwrap();
    let file: OwnedFd = compio_buf::IntoInner::into_inner(op);
    let file = SharedFd::new(file);
    assert_eq!(
        run(&mut p, WriteAt::new(file.clone(), 3, b"abc".to_vec()))
            .0
            .unwrap(),
        3
    );
    let BufResult(res, buf) = run(&mut p, ReadAt::new(file.clone(), 0, Vec::with_capacity(8)));
    let n = res.unwrap();
    let mut buf = compio_buf::IntoInner::into_inner(buf);
    // SAFETY: the driver reports `n` initialized bytes.
    unsafe { buf.set_len(n) };
    assert_eq!(&buf[..], b"\0\0\0abc");
    run(&mut p, SyncOp::new(file.clone(), true)).0.unwrap();
    // FileStat is not modelled by this world.
    let BufResult(res, _) = run(&mut p, FileStat::new(file.clone()));
    assert_eq!(res.unwrap_err().kind(), io::ErrorKind::Unsupported);
    let file = file.try_unwrap().ok().unwrap();
    run(&mut p, CloseFile::new(file)).0.unwrap();
    assert_eq!(world.take_log(), vec!["sync 1 true", "close 1"]);
}

#[test]
fn blocking_runs_inline_in_order() {
    let (_world, _guard, mut p) = setup();
    let thread = std::thread::current().id();
    let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut keys = Vec::new();
    for i in 0..3 {
        let order = order.clone();
        let op = Asyncify::new(move || {
            assert_eq!(std::thread::current().id(), thread);
            order.lock().unwrap().push(i);
            BufResult(Ok(i * 10), ())
        });
        match p.push(op) {
            PushEntry::Pending(key) => keys.push(key),
            PushEntry::Ready(_) => panic!("op completed inside push"),
        }
    }
    // Nothing runs before the driver polls.
    assert!(order.lock().unwrap().is_empty());
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*order.lock().unwrap(), vec![0, 1, 2]);
    for (i, key) in keys.into_iter().enumerate() {
        let PushEntry::Ready(BufResult(res, _)) = p.pop(key) else {
            panic!("blocking op did not complete");
        };
        assert_eq!(res.unwrap(), i * 10);
    }

    let BufResult(res, data) = run(
        &mut p,
        Asyncify::new(move || {
            assert_eq!(std::thread::current().id(), thread);
            BufResult(Ok(7), "done")
        }),
    );
    assert_eq!(res.unwrap(), 7);
    assert_eq!(compio_buf::IntoInner::into_inner(data), "done");
}

#[test]
fn poll_passes_the_timeout_when_idle() {
    let (world, _guard, mut p) = setup();
    p.poll(Some(Duration::from_secs(3))).unwrap();
    p.poll(None).unwrap();
    // With work pending the world is polled without waiting.
    let _key = p.push(Asyncify::new(|| BufResult(Ok(0), ())));
    p.poll(Some(Duration::from_secs(3))).unwrap();
    // A wake of the driver waker also prevents waiting.
    p.waker().wake();
    p.poll(Some(Duration::from_secs(3))).unwrap();
    assert_eq!(
        *world.polls.borrow(),
        vec![
            Some(Duration::from_secs(3)),
            None,
            Some(Duration::ZERO),
            Some(Duration::ZERO),
        ]
    );
}

#[test]
fn unsupported_ops_fail() {
    let (_world, _guard, mut p) = setup();
    let BufResult(res, _) = run(&mut p, compio_driver::op::Pipe::new());
    assert_eq!(res.unwrap_err().kind(), io::ErrorKind::Unsupported);
    let s = socket(&mut p);
    let BufResult(res, _) = run(
        &mut p,
        compio_driver::op::PollOnce::new(s.to_shared_fd(), compio_driver::op::Interest::Readable),
    );
    assert_eq!(res.unwrap_err().kind(), io::ErrorKind::Unsupported);
}

#[test]
fn world_call_reaches_the_world() {
    let (world, _guard, mut p) = setup();
    let BufResult(res, op) = run(
        &mut p,
        sim::WorldCall::new(|w: &dyn SimWorld, cx: &mut OpCx<'_>| w.read_dir(cx, None, c"/")),
    );
    // The loopback world does not list directories.
    assert_eq!(res.unwrap_err().kind(), io::ErrorKind::Unsupported);
    assert!(compio_buf::IntoInner::into_inner(op).is_none());

    let BufResult(res, op) = run(
        &mut p,
        sim::WorldCall::new(|w: &dyn SimWorld, cx: &mut OpCx<'_>| {
            w.sync(cx, SimHandle::new(9), false).map_ok(|()| 42)
        }),
    );
    res.unwrap();
    assert_eq!(compio_buf::IntoInner::into_inner(op), Some(42));
    assert_eq!(world.take_log(), vec!["sync 9 false"]);
}
