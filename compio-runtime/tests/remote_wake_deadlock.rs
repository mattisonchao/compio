//! Two runtimes that wake each other's tasks never block each other.
//!
//! A task on each runtime wakes every task of the other one, from its own
//! runtime thread, more of them than a small sync queue holds. If a waker
//! blocks while the other runtime's queue is full, both threads wait for each
//! other and nothing drains either queue. Neither thread can be rescued, so
//! the watchdog reports and ends the process.
//!
//! `REMOTE_WAKE_DEADLOCK_ITERS`, `REMOTE_WAKE_QUEUE` and `REMOTE_WAKE_TASKS`
//! change the defaults.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll, Waker},
    thread,
    time::Duration,
};

use compio_runtime::Runtime;

fn env(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

type Slots = Arc<Vec<Mutex<Option<Waker>>>>;

/// Pending until woken once.
struct WaitForWake {
    slots: Slots,
    index: usize,
    registered: Arc<AtomicUsize>,
    armed: bool,
}

impl Future for WaitForWake {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.armed {
            return Poll::Ready(());
        }
        self.armed = true;
        *self.slots[self.index].lock().unwrap() = Some(cx.waker().clone());
        self.registered.fetch_add(1, Ordering::SeqCst);
        Poll::Pending
    }
}

/// One side: `tasks` tasks of its own wait in `mine`; once both sides are
/// ready, a task of it wakes every task waiting in `theirs`.
fn side(
    queue: usize,
    tasks: usize,
    mine: Slots,
    theirs: Slots,
    my_registered: Arc<AtomicUsize>,
    their_registered: Arc<AtomicUsize>,
    ready: Arc<Barrier>,
) {
    #[allow(deprecated)]
    let rt = Runtime::builder().sync_queue_size(queue).build().unwrap();
    rt.block_on(async move {
        let handles: Vec<_> = (0..tasks)
            .map(|index| {
                compio_runtime::spawn(WaitForWake {
                    slots: mine.clone(),
                    index,
                    registered: my_registered.clone(),
                    armed: false,
                })
            })
            .collect();
        let waker_task = compio_runtime::spawn(async move {
            // Both sides have all their tasks waiting, and start together.
            while their_registered.load(Ordering::SeqCst) < tasks {
                thread::yield_now();
            }
            ready.wait();
            for slot in theirs.iter() {
                if let Some(waker) = slot.lock().unwrap().take() {
                    waker.wake();
                }
            }
        });
        // Let our own tasks register before the waker task starts waiting.
        for handle in handles {
            handle.await.unwrap();
        }
        waker_task.await.unwrap();
    });
}

#[test]
fn runtimes_waking_each_other_do_not_deadlock() {
    let iters = env("REMOTE_WAKE_DEADLOCK_ITERS", 20);
    let queue = env("REMOTE_WAKE_QUEUE", 1);
    let tasks = env("REMOTE_WAKE_TASKS", 64);

    for iter in 0..iters {
        let a: Slots = Arc::new((0..tasks).map(|_| Mutex::new(None)).collect());
        let b: Slots = Arc::new((0..tasks).map(|_| Mutex::new(None)).collect());
        let (ra, rb) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let ready = Arc::new(Barrier::new(2));
        let (tx, rx) = mpsc::channel();
        for (mine, theirs, my_reg, their_reg) in [
            (a.clone(), b.clone(), ra.clone(), rb.clone()),
            (b.clone(), a.clone(), rb.clone(), ra.clone()),
        ] {
            let (tx, ready) = (tx.clone(), ready.clone());
            thread::spawn(move || {
                side(queue, tasks, mine, theirs, my_reg, their_reg, ready);
                tx.send(()).unwrap();
            });
        }
        for _ in 0..2 {
            if rx.recv_timeout(Duration::from_secs(10)).is_err() {
                eprintln!(
                    "remote_wake_deadlock: queue {queue}, tasks {tasks}: the two runtimes \
                     deadlocked in iteration {iter} of {iters}"
                );
                // The runtime threads are stuck waking each other: end here.
                std::process::exit(1);
            }
        }
    }
    println!("remote_wake_deadlock: queue {queue}, tasks {tasks}: {iters} iterations, no deadlock");
}
