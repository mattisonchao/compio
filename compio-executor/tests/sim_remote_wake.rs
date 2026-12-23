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
    assert!(
        exe.has_task(),
        "a completed remote wake is a scheduled task"
    );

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

/// Counts the wakes of the executor's waker, the driver's in a runtime.
struct Count(std::sync::atomic::AtomicUsize);

impl std::task::Wake for Count {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref()
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

#[test]
fn a_remote_wake_that_waited_for_a_full_queue_wakes_the_driver_after_its_push() {
    let count = Arc::new(Count(std::sync::atomic::AtomicUsize::new(0)));
    let exe = Executor::with_config(compio_executor::ExecutorConfig {
        sync_queue_size: 1,
        waker: Some(Waker::from(count.clone())),
        ..Default::default()
    });
    let wakers = Arc::new(std::sync::Mutex::new(Vec::<Waker>::new()));
    let tasks: Vec<_> = (0..2)
        .map(|_| {
            let (wakers, mut first) = (wakers.clone(), true);
            exe.spawn(poll_fn(move |cx| {
                if std::mem::take(&mut first) {
                    wakers.lock().unwrap().push(cx.waker().clone());
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }))
        })
        .collect();
    exe.tick();
    let woken = count.0.load(Ordering::Acquire);

    // The first wake fills the queue; the second finds it full, wakes the
    // driver, and waits for the queue to drain before it pushes.
    let ws = std::mem::take(&mut *wakers.lock().unwrap());
    let remote = thread::spawn(move || {
        for w in ws {
            w.wake();
        }
    });
    while count.0.load(Ordering::Acquire) < woken + 2 {
        thread::yield_now();
    }
    // Drains the first wake, which lets the second push; this tick may run
    // the second too, if it lands meanwhile.
    exe.tick();
    remote.join().unwrap();
    assert_eq!(
        count.0.load(Ordering::Acquire),
        woken + 3,
        "the driver is woken again once the second wake is in the queue"
    );
    exe.tick();
    assert!(tasks.iter().all(|t| t.is_finished()));
}

#[test]
fn a_spawn_is_heard_by_the_spawn_hook() {
    let exe = Executor::new();
    let spawned = std::rc::Rc::new(std::cell::Cell::new(0));
    let s = spawned.clone();
    assert!(exe.set_spawn_hook(Box::new(move || s.set(s.get() + 1))));
    assert!(!exe.set_spawn_hook(Box::new(|| {})), "set once");
    let task = exe.spawn(async {});
    assert_eq!(spawned.get(), 1);
    assert!(exe.has_task());
    exe.tick();
    assert!(task.is_finished());
}
