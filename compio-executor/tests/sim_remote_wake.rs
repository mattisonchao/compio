//! `has_task` under `--cfg compio_sim`: a task woken from another thread
//! counts as scheduled from the moment its wake has been pushed, before the
//! tick that moves it to the hot queue. A simulator decides from `has_task`
//! whether to run another tick, advance time or report a deadlock.
#![cfg(compio_sim)]

use std::{
    future::poll_fn,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Poll, Waker},
    thread,
};

use compio_executor::Executor;

#[test]
fn a_wake_from_another_thread_counts_as_a_task() {
    let exe = Executor::new();
    let ready = Arc::new(AtomicBool::new(false));
    let waker = Arc::new(std::sync::Mutex::new(None::<Waker>));
    let task = exe.spawn({
        let (ready, waker) = (ready.clone(), waker.clone());
        poll_fn(move |cx| {
            if ready.load(Ordering::Acquire) {
                Poll::Ready(())
            } else {
                *waker.lock().unwrap() = Some(cx.waker().clone());
                Poll::Pending
            }
        })
    });
    exe.tick();
    assert!(!task.is_finished());
    assert!(!exe.has_task(), "the task waits");

    // Woken from another thread, which has finished before the check.
    let w = waker.lock().unwrap().take().unwrap();
    let r = ready.clone();
    thread::spawn(move || {
        r.store(true, Ordering::Release);
        w.wake();
    })
    .join()
    .unwrap();
    assert!(exe.has_task(), "a completed remote wake is a scheduled task");

    exe.tick();
    assert!(task.is_finished());
    assert!(!exe.has_task(), "drained and run");
}

#[test]
fn a_remote_wake_of_a_finished_task_is_drained_once() {
    let exe = Executor::new();
    let waker = Arc::new(std::sync::Mutex::new(None::<Waker>));
    let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let task = exe.spawn({
        let (waker, polls) = (waker.clone(), polls.clone());
        poll_fn(move |cx| {
            if polls.fetch_add(1, Ordering::AcqRel) == 0 {
                *waker.lock().unwrap() = Some(cx.waker().clone());
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
    });
    exe.tick();
    // Two wakes from two threads: the second finds the task scheduled.
    let w = waker.lock().unwrap().take().unwrap();
    let w2 = w.clone();
    thread::spawn(move || w.wake()).join().unwrap();
    thread::spawn(move || w2.wake()).join().unwrap();
    assert!(exe.has_task());
    exe.tick();
    assert!(task.is_finished());
    assert_eq!(polls.load(Ordering::Acquire), 2);
    assert!(!exe.has_task(), "no wake left behind");
}
