//! Closes reported with their fd (`report_close_fd`): the driver then looks
//! only at the fds reported since its last reap, and at every placeholder
//! whenever it can't know which closed.
//!
//! This is its own test binary: closes reported on a thread with no context
//! make every context look at every placeholder, so they would hide what the
//! other tests check.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    rc::Rc,
    sync::{Mutex, MutexGuard},
    task::Poll,
    time::Duration,
};

use compio_driver::{
    Proactor,
    sim::{self, OpCx, SimContext, SimHandle, SimWorld, WorldGuard},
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

// The tests run one at a time: each reuses fd numbers it just closed.
static SERIAL: Mutex<()> = Mutex::new(());

/// A world whose context expects reported closes, entered on this thread,
/// and the lock that keeps the other tests out meanwhile.
fn reporting() -> (MutexGuard<'static, ()>, Rc<World>, WorldGuard, Proactor) {
    let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let world = Rc::new(World::default());
    let context = SimContext::new(world.clone()).unwrap();
    context.closes_are_reported();
    let guard = context.enter();
    let p = Proactor::new().unwrap();
    (serial, world, guard, p)
}

fn socket() -> OwnedFd {
    sim::new_socket(libc::AF_INET, libc::SOCK_STREAM, 0).unwrap()
}

fn poll(p: &mut Proactor) {
    p.poll(Some(Duration::ZERO)).unwrap();
}

/// Closes `fd` and reports it with its number.
fn close(fd: OwnedFd) {
    let raw = fd.as_raw_fd();
    drop(fd);
    sim::report_close_fd(raw);
}

/// Puts a file that is no placeholder on number `raw`, as a program that
/// opens a file right after a close gets the number back. `file` was opened
/// before the close, so it has a number of its own.
fn reuse(raw: i32, file: &File) -> OwnedFd {
    assert_ne!(
        file.as_raw_fd(),
        raw,
        "the file was opened before the close"
    );
    // SAFETY: `dup2` onto a number this test closed and owns again.
    let res = unsafe { libc::dup2(file.as_raw_fd(), raw) };
    assert_eq!(res, raw, "dup2 failed: {}", io::Error::last_os_error());
    // SAFETY: `dup2` made `raw` a new fd that nothing else owns.
    unsafe { OwnedFd::from_raw_fd(raw) }
}

#[test]
fn reported_closes_release_their_handles_in_handle_order() {
    // On a thread of its own, whose close count starts at 0: no full look
    // at every placeholder (one each `CLOSE_LOG` reports) falls in it.
    std::thread::spawn(handle_order).join().unwrap();
}

fn handle_order() {
    let (_serial, world, _guard, mut p) = reporting();
    let a = socket();
    let b = socket();
    let c = socket();
    let d = socket();
    poll(&mut p);

    close(b);
    close(a);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2], "handle order");

    // Only the reported fds are looked at: one closed without a report
    // waits for a report that names it, as every close must be reported.
    let c_raw = c.as_raw_fd();
    drop(c);
    close(d);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2, 4]);
    sim::report_close_fd(c_raw);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2, 4, 3]);
}

#[test]
fn a_duplicate_keeps_the_handle_until_its_own_close() {
    let (_serial, world, _guard, mut p) = reporting();
    let a = socket();
    // SAFETY: `dup` takes any number and returns a new fd or -1.
    let b = unsafe { libc::dup(a.as_raw_fd()) };
    assert!(b >= 0);
    // SAFETY: `dup` returned a new fd that nothing else owns.
    let b = unsafe { OwnedFd::from_raw_fd(b) };
    sim::share_fd(a.as_raw_fd(), b.as_raw_fd()).unwrap();
    poll(&mut p);

    close(a);
    poll(&mut p);
    assert!(world.closed.borrow().is_empty(), "the duplicate holds it");
    assert_eq!(sim::handle_of(b.as_raw_fd()).unwrap(), SimHandle::new(1));

    close(b);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1]);
}

#[test]
fn a_number_reused_by_a_file_before_the_reap_is_no_placeholder() {
    let (_serial, world, _guard, mut p) = reporting();
    let a = socket();
    let raw = a.as_raw_fd();
    poll(&mut p);

    let dev_null = File::open("/dev/null").unwrap();
    close(a);
    let file = reuse(raw, &dev_null);
    // Before the reap the number names another file: not the placeholder.
    assert!(sim::handle_of(raw).is_err());
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1]);
    assert!(sim::handle_of(raw).is_err());
    drop(file);
}

#[test]
fn a_number_reused_by_another_placeholder_before_the_reap_names_it() {
    let (_serial, world, _guard, mut p) = reporting();
    let a = socket();
    let b = socket();
    let raw = a.as_raw_fd();
    poll(&mut p);

    close(a);
    // SAFETY: `dup2` onto the number this test just closed.
    let res = unsafe { libc::dup2(b.as_raw_fd(), raw) };
    assert_eq!(res, raw);
    // SAFETY: `dup2` made `raw` a new fd that nothing else owns.
    let again = unsafe { OwnedFd::from_raw_fd(raw) };
    sim::share_fd(b.as_raw_fd(), raw).unwrap();
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1]);
    assert_eq!(sim::handle_of(raw).unwrap(), SimHandle::new(2));

    close(again);
    close(b);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2]);
}

#[test]
fn a_close_reported_on_another_thread_makes_the_driver_look_at_every_placeholder() {
    let (_serial, world, _guard, mut p) = reporting();
    let a = socket();
    let b = socket();
    let b_raw = b.as_raw_fd();
    poll(&mut p);

    // `b` closed with no report; `a` closed and reported on a thread with
    // no context entered, which may own any fd.
    drop(b);
    std::thread::spawn(move || close(a)).join().unwrap();
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2]);
    assert!(sim::handle_of(b_raw).is_err());
}

#[test]
fn a_report_without_its_fd_makes_the_driver_look_at_every_placeholder() {
    // On a thread of its own, as `reported_closes_release_their_handles_in_handle_order`.
    std::thread::spawn(report_without_fd).join().unwrap();
}

fn report_without_fd() {
    let (_serial, world, _guard, mut p) = reporting();
    let a = socket();
    let b = socket();
    poll(&mut p);

    drop(a);
    drop(b);
    sim::report_close_fd(i32::MAX);
    poll(&mut p);
    assert!(
        world.closed.borrow().is_empty(),
        "only that number was named"
    );

    sim::report_close();
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2]);
}

#[test]
fn more_reports_than_the_log_holds_make_the_driver_look_at_every_placeholder() {
    let (_serial, world, _guard, mut p) = reporting();
    let a = socket();
    let b = socket();
    poll(&mut p);

    drop(b);
    close(a);
    // Pushes the report of `a` out of the log, which holds the last 64.
    for _ in 0..64 {
        sim::report_close_fd(i32::MAX);
    }
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2]);
}

#[test]
fn a_close_never_reported_is_found_within_a_log_of_reports() {
    let (_serial, world, _guard, mut p) = reporting();
    let a = socket();
    let b = socket();
    poll(&mut p);

    // `b` closed with no report, as a raw system call closes it; then one
    // report at a time, each reaped before the next, none naming `b`.
    drop(b);
    let mut reports = 0;
    while world.closed.borrow().is_empty() {
        assert!(reports < 64, "64 reports went by without finding the close");
        sim::report_close_fd(i32::MAX);
        reports += 1;
        poll(&mut p);
    }
    assert_eq!(*world.closed.borrow(), vec![2]);
    drop(a);
}

#[test]
fn with_many_placeholders_a_close_never_reported_is_found_within_their_number_of_reports() {
    let (_serial, world, _guard, mut p) = reporting();
    // 200 placeholders: a look at every one comes once the reports since
    // the last such look reach 200, not every 64 reports.
    let mut fds: Vec<OwnedFd> = (0..200).map(|_| socket()).collect();
    poll(&mut p);

    // One closed with no report, then one report at a time, each reaped
    // before the next, none naming it.
    drop(fds.swap_remove(7));
    let mut reports = 0;
    while world.closed.borrow().is_empty() {
        assert!(
            reports < 200,
            "200 reports went by without finding the close"
        );
        sim::report_close_fd(i32::MAX);
        reports += 1;
        poll(&mut p);
    }
    assert_eq!(*world.closed.borrow(), vec![8]);
    assert!(
        reports > 64,
        "found after {reports} reports: the look at every placeholder should scale with them"
    );
}

#[test]
fn with_many_placeholders_more_reports_than_the_log_holds_make_the_driver_look_at_every_one() {
    let (_serial, world, _guard, mut p) = reporting();
    let mut fds: Vec<OwnedFd> = (0..100).map(|_| socket()).collect();
    poll(&mut p);

    // 65 reports since the last look at every placeholder: fewer than the
    // 100 placeholders, but the report of the close is out of the log.
    close(fds.swap_remove(3));
    for _ in 0..64 {
        sim::report_close_fd(i32::MAX);
    }
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![4]);
}

#[test]
fn without_reported_closes_every_poll_looks_at_every_placeholder() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let mut p = Proactor::new().unwrap();
    let a = socket();
    let b = socket();
    poll(&mut p);

    drop(b);
    drop(a);
    poll(&mut p);
    assert_eq!(*world.closed.borrow(), vec![1, 2]);
}
