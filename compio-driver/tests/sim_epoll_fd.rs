//! The simulated driver's pollable fd: made when first asked for, the same
//! number on every call and for every driver of the simulation, a real epoll
//! fd, and closed with the simulation's context, as it was when it was made
//! with the context.
//!
//! Its own test binary, as it looks at fd numbers.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{io, os::fd::AsRawFd, rc::Rc, time::Duration};

use compio_driver::{
    Proactor,
    sim::{self, OpId, SimHandle, SimWorld},
};

struct Idle;

impl SimWorld for Idle {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn cancel(&self, _: OpId) {}

    fn close(&self, _: SimHandle) {}
}

/// Whether `fd` is an open epoll fd.
fn is_epoll(fd: i32) -> bool {
    let link = std::fs::read_link(format!("/proc/self/fd/{fd}"));
    link.is_ok_and(|l| l.to_string_lossy() == "anon_inode:[eventpoll]")
}

/// The number the kernel would give the next fd.
fn next_fd() -> i32 {
    // SAFETY: duplicates stdin, closed at once.
    let fd = unsafe { libc::dup(0) };
    assert!(fd >= 0);
    // SAFETY: `fd` was just made.
    unsafe { libc::close(fd) };
    fd
}

#[test]
fn the_pollable_fd_is_made_when_asked_for_and_kept() {
    let guard = sim::install(Rc::new(Idle)).unwrap();
    let before = next_fd();
    let mut p = Proactor::new().unwrap();
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(next_fd(), before, "no fd is made until it is asked for");

    let fd = p.as_raw_fd();
    assert!(is_epoll(fd), "fd {fd} is an epoll fd");
    for _ in 0..3 {
        p.poll(Some(Duration::ZERO)).unwrap();
        assert_eq!(p.as_raw_fd(), fd, "the same number on every call");
    }
    drop(p);
    let mut q = Proactor::new().unwrap();
    q.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(q.as_raw_fd(), fd, "a later driver of the simulation shares it");
    drop(q);
    drop(guard);
    assert!(!is_epoll(fd), "closed with the context");
}
