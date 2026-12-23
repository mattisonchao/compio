//! `Proactor::needs_poll`: whether a poll could do anything apart from
//! polling the world, so that a simulator polling many idle drivers at each
//! step can skip those that need none.
//!
//! This is its own test binary: closes reported on a thread with no context
//! make every context's reap due, so they would hide what the other tests
//! check.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    io,
    os::fd::{AsRawFd, OwnedFd},
    rc::Rc,
    sync::{Mutex, MutexGuard},
    task::Poll,
    time::Duration,
};

use compio_driver::{
    Proactor,
    sim::{self, OpCx, SimContext, SimHandle, SimWorld},
};

#[derive(Default)]
struct World;

impl SimWorld for World {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn socket(&self, _: &mut OpCx<'_>, _: i32, _: i32, _: i32) -> Poll<io::Result<SimHandle>> {
        Poll::Ready(Ok(SimHandle::new(1)))
    }
}

// The tests run one at a time: each reports closes on its thread.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn poll(p: &mut Proactor) {
    p.poll(Some(Duration::ZERO)).unwrap();
}

#[test]
fn an_idle_driver_needs_no_poll_once_it_has_reaped() {
    let _serial = serial();
    let context = SimContext::new(Rc::new(World)).unwrap();
    context.closes_are_reported();
    let _guard = context.enter();
    let mut p = Proactor::new().unwrap();
    assert!(p.needs_poll(), "the first reap looks at every placeholder");
    poll(&mut p);
    assert!(!p.needs_poll(), "nothing to do");
    poll(&mut p);
    assert!(!p.needs_poll(), "still nothing to do");
}

#[test]
fn a_reported_close_needs_a_poll() {
    let _serial = serial();
    let context = SimContext::new(Rc::new(World)).unwrap();
    context.closes_are_reported();
    let _guard = context.enter();
    let mut p = Proactor::new().unwrap();
    let fd: OwnedFd = sim::new_socket(libc::AF_INET, libc::SOCK_STREAM, 0).unwrap();
    poll(&mut p);
    assert!(!p.needs_poll());

    let raw = fd.as_raw_fd();
    drop(fd);
    sim::report_close_fd(raw);
    assert!(p.needs_poll(), "the close must be reaped");
    poll(&mut p);
    assert!(!p.needs_poll(), "reaped");
}

#[test]
fn a_wake_from_another_thread_needs_a_poll() {
    let _serial = serial();
    let context = SimContext::new(Rc::new(World)).unwrap();
    context.closes_are_reported();
    let _guard = context.enter();
    let mut p = Proactor::new().unwrap();
    poll(&mut p);
    assert!(!p.needs_poll());

    let waker = p.waker();
    std::thread::spawn(move || waker.wake()).join().unwrap();
    assert!(p.needs_poll(), "the wake is taken by the next poll");
    poll(&mut p);
    assert!(!p.needs_poll(), "taken");
}

#[test]
fn whether_a_reap_is_due_is_shared_by_the_drivers_of_a_context() {
    let _serial = serial();
    let context = SimContext::new(Rc::new(World)).unwrap();
    context.closes_are_reported();
    let _guard = context.enter();
    let mut a = Proactor::new().unwrap();
    let b = Proactor::new().unwrap();
    assert!(sim::reap_due(), "the first reap looks at every placeholder");
    poll(&mut a);
    assert!(
        !sim::reap_due() && !b.needs_poll(),
        "one driver reaped for both"
    );

    let fd: OwnedFd = sim::new_socket(libc::AF_INET, libc::SOCK_STREAM, 0).unwrap();
    let raw = fd.as_raw_fd();
    drop(fd);
    sim::report_close_fd(raw);
    assert!(sim::reap_due() && b.needs_poll() && a.needs_poll());
    poll(&mut a);
    assert!(!sim::reap_due() && !b.needs_poll());
}
