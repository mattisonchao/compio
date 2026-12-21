//! Placeholders made outside an op: for a handle the world already has
//! (`new_fd`), and as duplicates of another placeholder (`share_fd`); and
//! reaping only after a reported close (`closes_are_reported`).
//!
//! This is its own test binary: `dup2` onto a number and the close checks
//! below rely on no other test opening fds at the same time.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    rc::Rc,
    task::Poll,
    time::Duration,
};

use compio_driver::{
    Proactor,
    sim::{self, OpCx, SimContext, SimHandle, SimWorld},
};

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

fn socket() -> OwnedFd {
    sim::new_socket(libc::AF_INET, libc::SOCK_STREAM, 0).unwrap()
}

fn poll(p: &mut Proactor) {
    p.poll(Some(Duration::ZERO)).unwrap();
}

/// `dup(2)` of `fd`, recorded with the driver.
fn dup(fd: &OwnedFd) -> OwnedFd {
    // SAFETY: `dup` takes any number and returns a new fd or -1.
    let new = unsafe { libc::dup(fd.as_raw_fd()) };
    assert!(new >= 0, "dup failed: {}", io::Error::last_os_error());
    // SAFETY: `dup` returned a new fd that nothing else owns.
    let new = unsafe { OwnedFd::from_raw_fd(new) };
    sim::share_fd(fd.as_raw_fd(), new.as_raw_fd()).unwrap();
    new
}

#[test]
fn a_new_fd_for_a_world_handle_is_a_placeholder() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let mut p = Proactor::new().unwrap();

    let fd = sim::new_fd(SimHandle::new(7)).unwrap();
    assert_eq!(sim::handle_of(fd.as_raw_fd()).unwrap(), SimHandle::new(7));
    assert!(!sim::has_other_fds(fd.as_raw_fd()).unwrap());
    poll(&mut p);
    assert!(world.closed.borrow().is_empty());

    drop(fd);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![7]);
}

#[test]
fn a_shared_handle_closes_with_its_last_placeholder() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let mut p = Proactor::new().unwrap();

    let a = socket();
    let b = dup(&a);
    assert_ne!(a.as_raw_fd(), b.as_raw_fd());
    assert_eq!(sim::handle_of(b.as_raw_fd()).unwrap(), SimHandle::new(1));
    assert!(sim::has_other_fds(a.as_raw_fd()).unwrap());
    assert!(sim::has_other_fds(b.as_raw_fd()).unwrap());
    // Sharing a placeholder with itself changes nothing; a number that is
    // no placeholder fails.
    sim::share_fd(a.as_raw_fd(), a.as_raw_fd()).unwrap();
    let err = sim::share_fd(i32::MAX - 1, b.as_raw_fd()).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EBADF));

    let a_raw = a.as_raw_fd();
    drop(a);
    assert!(!sim::has_other_fds(b.as_raw_fd()).unwrap());
    poll(&mut p);
    assert!(world.closed.borrow().is_empty(), "b still holds the handle");
    assert!(sim::handle_of(a_raw).is_err());

    drop(b);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1]);
}

#[test]
fn dup2_onto_a_placeholder_closes_the_one_it_replaced() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let mut p = Proactor::new().unwrap();

    let a = socket();
    let b = socket();
    // SAFETY: `dup2` onto an fd this test owns; `b` now names `a`'s pipe.
    let res = unsafe { libc::dup2(a.as_raw_fd(), b.as_raw_fd()) };
    assert_eq!(res, b.as_raw_fd());
    sim::share_fd(a.as_raw_fd(), b.as_raw_fd()).unwrap();
    assert_eq!(sim::handle_of(b.as_raw_fd()).unwrap(), SimHandle::new(1));

    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![2]);
    drop(a);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![2]);
    drop(b);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![2, 1]);
}

#[test]
fn with_reported_closes_a_reap_waits_for_a_report() {
    let world = Rc::new(World::default());
    let context = SimContext::new(world.clone()).unwrap();
    context.closes_are_reported();
    let _guard = context.enter();
    let mut p = Proactor::new().unwrap();

    let a = socket();
    let b = socket();
    let c = socket();
    poll(&mut p);

    drop(b);
    drop(a);
    poll(&mut p);
    assert!(world.closed.borrow().is_empty(), "no close was reported");

    sim::report_close();
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2], "handle order");

    drop(c);
    sim::report_close();
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2, 3]);

    // A close reported on a thread with no context entered is seen too.
    // (Only this test reports closes, so no other test can do it first.)
    let a = socket();
    poll(&mut p);
    std::thread::spawn(move || {
        drop(a);
        sim::report_close();
    })
    .join()
    .unwrap();
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2, 3, 4]);
}
