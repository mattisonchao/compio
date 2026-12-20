//! A libc `close` hook that asks the driver about every fd being closed, as a
//! simulator does to release a socket's address inside `close(2)`. The driver
//! closes fds of its own (the write ends of the placeholder pipes) while it
//! reaps; the hook must get an answer there, never a panic.
//!
//! This is its own test binary: the hook replaces `close` for the whole
//! binary, and the fd reuse below relies on the kernel handing out the lowest
//! free fd number.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    io,
    os::fd::AsRawFd,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    task::Poll,
    time::Duration,
};

use compio_buf::{BufResult, IntoInner};
use compio_driver::{
    Proactor, PushEntry,
    op::{Asyncify, CreateSocket},
    sim::{self, OpCx, SimHandle, SimWorld},
};

thread_local! {
    // Set on the test's thread only, while the driver runs.
    static HOOKED: Cell<bool> = const { Cell::new(false) };
}

// Lookups from the hook that panicked.
static PANICS: AtomicUsize = AtomicUsize::new(0);

/// `close(2)`, asking the driver about `fd` first.
///
/// # Safety
///
/// As for libc's function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn close(fd: libc::c_int) -> libc::c_int {
    if HOOKED.try_with(Cell::get).unwrap_or(false) {
        let asked = std::panic::catch_unwind(|| {
            let _ = sim::handle_of(fd);
        });
        if asked.is_err() {
            PANICS.fetch_add(1, Ordering::SeqCst);
        }
    }
    // SAFETY: `close` takes any number and fails on one that is not open.
    unsafe { libc::syscall(libc::SYS_close, fd) as libc::c_int }
}

#[derive(Default)]
struct World {
    next: Cell<u64>,
    closed: RefCell<Vec<u64>>,
}

impl SimWorld for World {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn close(&self, h: SimHandle) {
        self.closed.borrow_mut().push(h.get());
    }

    fn socket(&self, _: &mut OpCx<'_>, _: i32, _: i32, _: i32) -> Poll<io::Result<SimHandle>> {
        self.next.set(self.next.get() + 1);
        Poll::Ready(Ok(SimHandle::new(self.next.get())))
    }
}

fn pending<K, R>(entry: PushEntry<K, R>) -> K {
    match entry {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("op completed inside push"),
    }
}

#[test]
fn the_close_hook_never_panics_while_the_driver_reaps() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let mut p = Proactor::new().unwrap();
    HOOKED.set(true);

    let key = pending(p.push(CreateSocket::new(libc::AF_INET, libc::SOCK_STREAM, 0)));
    p.poll(Some(Duration::ZERO)).unwrap();
    let PushEntry::Ready(BufResult(res, op)) = p.pop(key) else {
        panic!("create did not complete");
    };
    res.unwrap();
    let a = op.into_inner();
    let raw = a.as_raw_fd();

    // Drop the placeholder and create a new one in the same driver round, so
    // the number comes back before the drop is reaped: the old entry goes
    // stale.
    let drop_a = pending(p.push(Asyncify::new(move || {
        drop(a);
        BufResult(Ok(0), ())
    })));
    let create = pending(p.push(CreateSocket::new(libc::AF_INET, libc::SOCK_STREAM, 0)));
    p.poll(Some(Duration::ZERO)).unwrap();
    assert!(p.pop(drop_a).is_ready());
    let PushEntry::Ready(BufResult(res, op)) = p.pop(create) else {
        panic!("create did not complete");
    };
    res.unwrap();
    let b = op.into_inner();
    assert_eq!(b.as_raw_fd(), raw);
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*world.closed.borrow(), vec![1]);

    // A plain drop, found by the reap.
    drop(b);
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*world.closed.borrow(), vec![1, 2]);

    HOOKED.set(false);
    assert_eq!(
        PANICS.load(Ordering::SeqCst),
        0,
        "a lookup from the close hook panicked"
    );
}
