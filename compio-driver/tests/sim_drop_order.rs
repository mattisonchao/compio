//! Dropping a driver drops its pending ops and cancels them in op order, each
//! op just before its cancel, since dropping an op can close fds the world
//! sees.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{cell::RefCell, io, rc::Rc, time::Duration};

use compio_buf::BufResult;
use compio_driver::{
    Proactor, PushEntry, SharedFd,
    op::AsyncifyFd,
    sim::{self, OpId, SimHandle, SimWorld},
};

thread_local! {
    static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn log(entry: String) {
    LOG.with_borrow_mut(|log| log.push(entry));
}

struct Logging;

impl SimWorld for Logging {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn cancel(&self, op: OpId) {
        log(format!("cancel {}", op.get()));
    }

    fn close(&self, handle: SimHandle) {
        log(format!("close {handle:?}"));
    }
}

/// Owned by an op's closure: records when the op is dropped.
struct Guard(usize);

impl Drop for Guard {
    fn drop(&mut self) {
        log(format!("drop {}", self.0));
    }
}

#[test]
fn dropped_driver_drops_and_cancels_ops_in_order() {
    // Enough ops that a hash table would not hold them in id order.
    const N: usize = 24;
    let _guard = sim::install(Rc::new(Logging)).unwrap();
    let mut p = Proactor::new().unwrap();
    for i in 0..N {
        // The op owns the only reference to its placeholder fd.
        let fd = SharedFd::new(sim::new_fd(SimHandle::new(i as u64 + 1)).unwrap());
        let guard = Guard(i);
        let op = AsyncifyFd::new(fd, move |_: &_| {
            let _ = &guard;
            BufResult(Ok(0), ())
        });
        match p.push(op) {
            // Only the driver keeps the op.
            PushEntry::Pending(key) => drop(key),
            PushEntry::Ready(_) => panic!("op completed inside push"),
        }
    }
    assert!(LOG.with_borrow(|log| log.is_empty()));
    drop(p);
    // The fds the ops owned are closed; the next driver reports them.
    Proactor::new().unwrap().poll(Some(Duration::ZERO)).unwrap();

    let mut expected = Vec::new();
    for i in 0..N {
        // Op ids of a fresh world start at 1, in push order.
        expected.push(format!("drop {i}"));
        expected.push(format!("cancel {}", i + 1));
    }
    for i in 0..N {
        expected.push(format!("close {:?}", SimHandle::new(i as u64 + 1)));
    }
    assert_eq!(LOG.take(), expected);
}
