//! A placeholder dropped while a child forked by another thread still holds a
//! copy of it.
//!
//! This is its own test binary: it forks, and it relies on no other test
//! forking at the same time.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    io::{self, Read},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Command, Stdio},
    rc::Rc,
    task::Poll,
    time::Duration,
};

use compio_buf::{BufResult, IntoInner};
use compio_driver::{
    Proactor, PushEntry,
    op::CreateSocket,
    sim::{self, OpCx, SimHandle, SimWorld},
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

fn socket(p: &mut Proactor) -> std::os::fd::OwnedFd {
    let PushEntry::Pending(key) = p.push(CreateSocket::new(libc::AF_INET, libc::SOCK_STREAM, 0))
    else {
        panic!("op completed inside push");
    };
    p.poll(Some(Duration::ZERO)).unwrap();
    let PushEntry::Ready(BufResult(res, op)) = p.pop(key) else {
        panic!("create did not complete");
    };
    res.unwrap();
    op.into_inner().into()
}

#[test]
fn a_drop_is_reaped_while_a_forked_child_holds_a_copy() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let mut p = Proactor::new().unwrap();
    let a = socket(&mut p);
    let raw = a.as_raw_fd();

    // Another thread forks a child that holds a copy of every fd, `a`
    // included, until it execs. It says when it is forked, and waits for us
    // to close `go`.
    let (mut ready, ready_tx) = std::io::pipe().unwrap();
    let (go_rx, go) = std::io::pipe().unwrap();
    let (go_rx_fd, go_fd, ready_fd) = (go_rx.as_raw_fd(), go.as_raw_fd(), ready_tx.as_raw_fd());
    let spawner = std::thread::spawn(move || {
        let mut child = Command::new("true");
        child.stdin(Stdio::null()).stdout(Stdio::null());
        // SAFETY: only async-signal-safe calls in the forked child.
        unsafe {
            child.pre_exec(move || {
                // The copy of our end, so that closing ours ends its read.
                libc::close(go_fd);
                libc::write(ready_fd, b"x".as_ptr().cast(), 1);
                let mut byte = 0u8;
                libc::read(go_rx_fd, (&raw mut byte).cast(), 1);
                Ok(())
            });
        }
        child.status().unwrap()
    });
    let mut byte = [0u8];
    ready.read_exact(&mut byte).unwrap();

    // The program drops its placeholder: the world hears of it at the next
    // poll, though the child still holds the pipe open.
    drop(a);
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*world.closed.borrow(), vec![1]);
    assert!(sim::handle_of(raw).is_err());

    // A new placeholder that gets the same number is live, and stays live
    // after the child is gone.
    let b = socket(&mut p);
    drop(go);
    assert!(spawner.join().unwrap().success());
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*world.closed.borrow(), vec![1]);
    assert_eq!(sim::handle_of(b.as_raw_fd()).unwrap(), SimHandle::new(2));
    drop(b);
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*world.closed.borrow(), vec![1, 2]);
}
