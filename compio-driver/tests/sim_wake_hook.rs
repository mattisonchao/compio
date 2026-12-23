//! `Proactor::set_wake_hook`: the driver tells a simulator whenever it comes
//! to need a poll from outside one of its own, so that a simulator driving
//! many drivers on one thread need not ask each of them at every step.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::RefCell,
    io,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Poll, Waker},
    time::Duration,
};

use compio_driver::{
    Proactor, PushEntry,
    op::CreateSocket,
    sim::{OpCx, SimContext, SimHandle, SimWorld},
};

/// Leaves every socket op pending, keeping its waker.
#[derive(Default)]
struct World {
    waker: RefCell<Option<Waker>>,
}

impl SimWorld for World {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn socket(&self, cx: &mut OpCx<'_>, _: i32, _: i32, _: i32) -> Poll<io::Result<SimHandle>> {
        *self.waker.borrow_mut() = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// A driver in a world of its own, with a hook that counts.
fn driver() -> (Rc<World>, SimContext, Proactor, Arc<AtomicUsize>) {
    let world = Rc::new(World::default());
    let context = SimContext::new(world.clone()).unwrap();
    let p = {
        let _guard = context.enter();
        Proactor::new().unwrap()
    };
    let heard = Arc::new(AtomicUsize::new(0));
    let h = heard.clone();
    assert!(p.set_wake_hook(Box::new(move || {
        h.fetch_add(1, Ordering::AcqRel);
    })));
    (world, context, p, heard)
}

fn heard(count: &AtomicUsize) -> usize {
    count.load(Ordering::Acquire)
}

#[test]
fn the_hook_is_set_once() {
    let (_world, _context, p, _heard) = driver();
    assert!(!p.set_wake_hook(Box::new(|| {})), "already set");
}

#[test]
fn a_wake_of_the_driver_is_heard_from_any_thread() {
    let (_world, _context, p, count) = driver();
    p.waker().wake_by_ref();
    assert_eq!(heard(&count), 1);
    let waker = p.waker();
    std::thread::spawn(move || waker.wake()).join().unwrap();
    assert_eq!(heard(&count), 2, "a wake from another thread is heard too");
}

#[test]
fn a_wake_of_an_op_and_a_cancel_are_heard() {
    let (world, context, mut p, count) = driver();
    let _guard = context.enter();
    let key = match p.push(CreateSocket::new(libc::AF_INET, libc::SOCK_STREAM, 0)) {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("op completed inside push"),
    };
    p.poll(Some(Duration::ZERO)).unwrap();
    let before = heard(&count);
    let waker = world
        .waker
        .borrow_mut()
        .take()
        .expect("the world took the op");
    waker.wake();
    assert_eq!(heard(&count), before + 1, "the world woke the op");

    let before = heard(&count);
    assert!(p.cancel(key).is_none(), "the op is still pending");
    assert_eq!(heard(&count), before + 1, "the cancel is heard");
}
