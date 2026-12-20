//! A kernel fd number that comes back before the driver reaped its drop.
//!
//! This is its own test binary: it relies on the kernel handing out the lowest
//! free fd number, which other tests running in parallel would disturb.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    io,
    os::fd::AsRawFd,
    rc::Rc,
    task::Poll,
    time::Duration,
};

use compio_buf::{BufResult, IntoInner};
use compio_driver::{
    Proactor, PushEntry,
    op::{Asyncify, CreateSocket},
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

fn pending<K, R>(entry: PushEntry<K, R>) -> K {
    match entry {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("op completed inside push"),
    }
}

#[test]
fn reused_number_reports_the_old_handle_at_the_next_poll() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let mut p = Proactor::new().unwrap();

    let key = pending(p.push(CreateSocket::new(libc::AF_INET, libc::SOCK_STREAM, 0)));
    p.poll(Some(Duration::ZERO)).unwrap();
    let PushEntry::Ready(BufResult(res, op)) = p.pop(key) else {
        panic!("create did not complete");
    };
    res.unwrap();
    let a = op.into_inner();
    let raw = a.as_raw_fd();

    // Drop the placeholder and create a new one in the same driver round, so
    // the number comes back before the drop is reaped.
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
    assert_eq!(sim::handle_of(raw).unwrap(), SimHandle::new(2));
    // The close of the old handle waits for the next reap, like any drop.
    assert!(world.closed.borrow().is_empty());
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*world.closed.borrow(), vec![1]);

    drop(b);
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*world.closed.borrow(), vec![1, 2]);
}
