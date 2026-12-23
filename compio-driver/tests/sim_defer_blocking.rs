//! Blocking work deferred by the simulation driver: queued in defer order, run
//! by the caller outside of the driver, and still run once its op is
//! cancelled, as a job the thread pool took, with its result discarded,
//! unless the op was killed with its process.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::RefCell,
    io,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use compio_buf::BufResult;
use compio_driver::{
    Key, OpCode, Proactor, PushEntry, SharedFd,
    op::{Asyncify, AsyncifyFd, AsyncifyFd2},
    sim::{self, SimHandle, SimWorld},
};

#[derive(Default)]
struct Idle {
    polls: RefCell<Vec<Option<Duration>>>,
}

impl SimWorld for Idle {
    fn poll(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.polls.borrow_mut().push(timeout);
        Ok(())
    }
}

fn setup() -> (Rc<Idle>, sim::WorldGuard, Proactor) {
    let world = Rc::new(Idle::default());
    let guard = sim::install(world.clone()).unwrap();
    let mut proactor = Proactor::new().unwrap();
    proactor.set_defer_blocking(true);
    (world, guard, proactor)
}

fn pending<T>(e: PushEntry<Key<T>, BufResult<usize, T>>) -> Key<T> {
    match e {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => panic!("op completed inside push"),
    }
}

/// Run every deferred job, returning how many ran.
fn run_blocking(p: &mut Proactor) -> usize {
    let mut n = 0;
    while let Some(job) = p.take_blocking() {
        p.finish_blocking(job.run());
        n += 1;
    }
    n
}

type Log = Arc<Mutex<Vec<usize>>>;

fn logged(
    log: &Log,
    i: usize,
) -> Asyncify<impl FnOnce() -> BufResult<usize, usize> + use<>, usize> {
    let log = log.clone();
    Asyncify::new(move || {
        log.lock().unwrap().push(i);
        BufResult(Ok(i * 10), i)
    })
}

#[test]
fn deferred_work_runs_outside_poll_in_defer_order() {
    let (world, _guard, mut p) = setup();
    let log = Log::default();
    let keys: Vec<_> = (0..3).map(|i| pending(p.push(logged(&log, i)))).collect();
    p.poll(Some(Duration::from_secs(5))).unwrap();
    // Queued, not run, and the world did not wait with work queued.
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(*world.polls.borrow(), vec![Some(Duration::ZERO)]);
    let keys: Vec<_> = keys
        .into_iter()
        .map(|key| match p.pop(key) {
            PushEntry::Pending(key) => key,
            PushEntry::Ready(_) => panic!("completed before its work ran"),
        })
        .collect();
    // A deferred op is not offered again by later polls.
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(run_blocking(&mut p), 3);
    assert_eq!(*log.lock().unwrap(), vec![0, 1, 2]);
    for (i, key) in keys.into_iter().enumerate() {
        let PushEntry::Ready(BufResult(res, op)) = p.pop(key) else {
            panic!("finished op did not complete");
        };
        assert_eq!(res.unwrap(), i * 10);
        assert_eq!(compio_buf::IntoInner::into_inner(op), i);
    }
    assert_eq!(run_blocking(&mut p), 0);
}

#[test]
fn cancelled_work_still_runs_in_its_turn() {
    let (_world, _guard, mut p) = setup();
    let log = Log::default();
    let a = pending(p.push(logged(&log, 0)));
    let b = pending(p.push(logged(&log, 1)));
    let c = pending(p.push(logged(&log, 2)));
    let d = pending(p.push(logged(&log, 3)));
    p.poll(Some(Duration::ZERO)).unwrap();
    assert!(p.cancel(b).is_none());
    // Cancelling while another job runs: take one, cancel the next.
    let job = p.take_blocking().unwrap();
    assert!(p.cancel(c).is_none());
    p.finish_blocking(job.run());
    // The cancelled jobs run in their turn; only the ops saw the cancel.
    assert_eq!(run_blocking(&mut p), 3);
    assert_eq!(*log.lock().unwrap(), vec![0, 1, 2, 3]);
    assert!(p.pop(a).is_ready());
    assert!(p.pop(d).is_ready());
    assert_eq!(run_blocking(&mut p), 0);
}

#[test]
fn work_cancelled_before_its_turn_runs_in_it() {
    let (_world, _guard, mut p) = setup();
    let log = Log::default();
    let a = pending(p.push(logged(&log, 0)));
    let b = pending(p.push(logged(&log, 1)));
    let c = pending(p.push(logged(&log, 2)));
    // Cancelled before the driver offered it: queued where it would have been.
    assert!(p.cancel(b).is_none());
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(run_blocking(&mut p), 3);
    assert_eq!(*log.lock().unwrap(), vec![0, 1, 2]);
    assert!(p.pop(a).is_ready());
    assert!(p.pop(c).is_ready());
}

#[test]
fn work_of_a_killed_op_never_runs() {
    let (_world, _guard, mut p) = setup();
    let log = Log::default();
    let a = pending(p.push(logged(&log, 0)));
    let b = pending(p.push(logged(&log, 1)));
    assert!(p.cancel_killed(a).is_none());
    p.poll(Some(Duration::ZERO)).unwrap();
    let c = pending(p.push(logged(&log, 2)));
    p.poll(Some(Duration::ZERO)).unwrap();
    // Deferred, then killed: dropped from the queue.
    assert!(p.cancel_killed(c).is_none());
    assert_eq!(run_blocking(&mut p), 1);
    assert_eq!(*log.lock().unwrap(), vec![1]);
    assert!(p.pop(b).is_ready());
}

#[test]
fn a_token_cancel_completes_once_the_work_has_run() {
    for (offered, pop_first) in [(true, true), (true, false), (false, true), (false, false)] {
        let (_world, _guard, mut p) = setup();
        let log = Log::default();
        let key = pending(p.push(logged(&log, 1)));
        if offered {
            p.poll(Some(Duration::ZERO)).unwrap();
        }
        // The caller keeps the key: the token cancels it.
        let token = p.register_cancel(&key);
        assert!(p.cancel_token(token));
        p.poll(Some(Duration::ZERO)).unwrap();
        let key = if pop_first {
            // Not complete while its work waits.
            match p.pop(key) {
                PushEntry::Pending(key) => key,
                PushEntry::Ready(_) => panic!("completed before its work ran"),
            }
        } else {
            key
        };
        assert_eq!(run_blocking(&mut p), 1, "offered {offered}");
        let PushEntry::Ready(BufResult(res, op)) = p.pop(key) else {
            panic!("not complete once its work ran");
        };
        assert_eq!(res.unwrap_err().raw_os_error(), Some(libc::ECANCELED));
        assert_eq!(compio_buf::IntoInner::into_inner(op), 1);
        assert_eq!(*log.lock().unwrap(), vec![1]);
    }
}

#[test]
fn a_cancelled_job_that_panics_is_discarded() {
    let (_world, _guard, mut p) = setup();
    let key = pending(p.push(Asyncify::new(|| -> BufResult<usize, ()> {
        panic!("blocking work panicked")
    })));
    let log = Log::default();
    let next = pending(p.push(logged(&log, 1)));
    p.poll(Some(Duration::ZERO)).unwrap();
    assert!(p.cancel(key).is_none());
    // As on the thread pool, the panic is caught and dropped with the result.
    assert_eq!(run_blocking(&mut p), 2);
    assert_eq!(*log.lock().unwrap(), vec![1]);
    assert!(p.pop(next).is_ready());
}

/// Logs its number when dropped.
struct Dropped(Log, usize);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.lock().unwrap().push(self.1);
    }
}

#[test]
fn dropping_the_driver_drops_queued_work_without_running_it() {
    let ran = Log::default();
    let dropped = Log::default();
    {
        let (_world, _guard, mut p) = setup();
        let keys: Vec<_> = (0..3)
            .map(|i| {
                let (ran, guard) = (ran.clone(), Dropped(dropped.clone(), i));
                pending(p.push(Asyncify::new(move || {
                    let _guard = &guard;
                    ran.lock().unwrap().push(i);
                    BufResult(Ok(i), ())
                })))
            })
            .collect();
        p.poll(Some(Duration::ZERO)).unwrap();
        let mut keys = keys.into_iter();
        let first = keys.next().unwrap();
        assert!(p.cancel(keys.next().unwrap()).is_none());
        let third = keys.next().unwrap();
        // The driver holds the ops alone, as when their tasks were dropped.
        drop((first, third));
        assert!(dropped.lock().unwrap().is_empty());
        drop(p);
    }
    // None ran. The pending ops go in id order with the driver; the
    // cancelled one last, with its cancel, as in dst.6.
    assert!(ran.lock().unwrap().is_empty());
    assert_eq!(*dropped.lock().unwrap(), vec![0, 2, 1]);
}

#[test]
fn panics_resume_at_pop() {
    let (_world, _guard, mut p) = setup();
    let key = pending(p.push(Asyncify::new(|| -> BufResult<usize, ()> {
        panic!("blocking work panicked")
    })));
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(run_blocking(&mut p), 1);
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.pop(key)));
    assert!(res.is_err());
}

#[test]
fn fd_variants_defer_too() {
    let (_world, _guard, mut p) = setup();
    let fd = SharedFd::new(sim::new_fd(SimHandle::new(1)).unwrap());
    let fd2 = SharedFd::new(sim::new_fd(SimHandle::new(2)).unwrap());
    let one = pending(p.push(AsyncifyFd::new(fd.clone(), |_: &_| BufResult(Ok(1), ()))));
    let two = pending(p.push(AsyncifyFd2::new(fd, fd2, |_: &_, _: &_| {
        BufResult(Ok(2), ())
    })));
    p.poll(Some(Duration::ZERO)).unwrap();
    let PushEntry::Pending(one) = p.pop(one) else {
        panic!("ran inside poll")
    };
    let PushEntry::Pending(two) = p.pop(two) else {
        panic!("ran inside poll")
    };
    assert_eq!(run_blocking(&mut p), 2);
    assert_eq!(ready(&mut p, one), 1);
    assert_eq!(ready(&mut p, two), 2);
}

fn ready<T: OpCode>(p: &mut Proactor, key: Key<T>) -> usize {
    match p.pop(key) {
        PushEntry::Ready(BufResult(res, _)) => res.unwrap(),
        PushEntry::Pending(_) => panic!("op did not complete"),
    }
}

#[test]
fn inline_by_default() {
    let world = Rc::new(Idle::default());
    let _guard = sim::install(world).unwrap();
    let mut p = Proactor::new().unwrap();
    let log = Log::default();
    let key = pending(p.push(logged(&log, 4)));
    p.poll(Some(Duration::ZERO)).unwrap();
    assert_eq!(*log.lock().unwrap(), vec![4]);
    assert!(p.take_blocking().is_none());
    assert_eq!(ready(&mut p, key), 40);
}
