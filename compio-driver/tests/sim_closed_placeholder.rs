//! A placeholder the program closed, whose number names another file before
//! the driver reaped the close.
//!
//! This is its own test binary, with one test: it relies on the kernel handing
//! out the lowest free fd number, which tests running in parallel would
//! disturb.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    fs::File,
    io,
    os::fd::{AsRawFd, OwnedFd},
    rc::Rc,
    task::Poll,
    time::Duration,
};

use compio_driver::{
    Proactor,
    sim::{self, OpCx, SimContext, SimHandle, SimWorld},
};
use socket2::SockAddr;

#[derive(Default)]
struct World {
    connects: Cell<usize>,
    closed: RefCell<Vec<u64>>,
}

impl SimWorld for World {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn close(&self, h: SimHandle) {
        self.closed.borrow_mut().push(h.get());
    }

    fn connect(&self, _: &mut OpCx<'_>, _: SimHandle, _: &SockAddr) -> Poll<io::Result<()>> {
        self.connects.set(self.connects.get() + 1);
        Poll::Ready(Ok(()))
    }
}

fn is_ebadf<T: std::fmt::Debug>(res: io::Result<T>) -> bool {
    res.unwrap_err().raw_os_error() == Some(libc::EBADF)
}

/// Close placeholder `fd` and open a real file, which gets the same number.
fn reuse(fd: OwnedFd) -> File {
    let raw = fd.as_raw_fd();
    drop(fd);
    let file = File::open("/dev/null").unwrap();
    assert_eq!(file.as_raw_fd(), raw, "the kernel reused the lowest number");
    file
}

/// Everything the driver offers for a placeholder number fails with `EBADF`
/// once the number names a real file, and the world is not called.
fn assert_not_a_placeholder(world: &World, raw: i32) {
    assert!(is_ebadf(sim::handle_of(raw)));
    assert!(is_ebadf(sim::dir_of(raw)));
    assert!(is_ebadf(sim::has_other_fds(raw)));
    assert!(is_ebadf(sim::share_fd(raw, raw)));
    let addr = SockAddr::from("10.0.0.1:80".parse::<std::net::SocketAddr>().unwrap());
    assert!(is_ebadf(sim::connect_now(raw, &addr)));
    assert_eq!(world.connects.get(), 0);
}

#[test]
fn a_reused_number_is_not_the_closed_placeholder() {
    without_reports();
    after_a_report();
}

fn without_reports() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let mut p = Proactor::new().unwrap();

    let fd = sim::new_fd(SimHandle::new(7)).unwrap();
    let raw = fd.as_raw_fd();
    let file = reuse(fd);
    assert_not_a_placeholder(&world, raw);

    // The close still reaches the world at the next poll, and the file is
    // left alone.
    assert!(world.closed.borrow().is_empty());
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*world.closed.borrow(), vec![7]);
    assert!(is_ebadf(sim::handle_of(file.as_raw_fd())));
}

fn after_a_report() {
    let world = Rc::new(World::default());
    let ctx = SimContext::new(world.clone()).unwrap();
    ctx.closes_are_reported();
    let _guard = ctx.enter();
    let mut p = Proactor::new().unwrap();

    let fd = sim::new_fd(SimHandle::new(7)).unwrap();
    let raw = fd.as_raw_fd();
    // Reap once, so that the driver has looked at every placeholder.
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(sim::handle_of(raw).unwrap(), SimHandle::new(7));

    let file = reuse(fd);
    sim::report_close();
    assert_not_a_placeholder(&world, raw);

    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*world.closed.borrow(), vec![7]);
    drop(file);
}
