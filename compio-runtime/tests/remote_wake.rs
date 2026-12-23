//! A wake from another thread is never lost, even when many arrive at once.
//!
//! Each round spawns tasks that wait for a wake, then several threads wake
//! them all at the same time, more than a small sync queue holds. Nothing else
//! can wake the runtime: there are no timers and no I/O. A watchdog counts a
//! round that takes longer than a few seconds as a lost wake, and rescues it by
//! waking the runtime, so the test reports instead of hanging.
//!
//! `REMOTE_WAKE_ROUNDS`, `REMOTE_WAKE_QUEUE`, `REMOTE_WAKE_THREADS` and
//! `REMOTE_WAKE_TASKS` and `REMOTE_WAKE_LIMIT_MS` change the defaults, to measure
//! how often it happens.

use std::{
    future::{Future, poll_fn},
    pin::Pin,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use compio_runtime::Runtime;

fn env(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Pending until woken once.
struct WaitForWake {
    slot: Arc<Mutex<Option<Waker>>>,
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
        *self.slot.lock().unwrap() = Some(cx.waker().clone());
        self.registered.fetch_add(1, Ordering::SeqCst);
        Poll::Pending
    }
}

/// Yield to the other tasks once.
async fn yield_now() {
    let mut yielded = false;
    poll_fn(|cx| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await
}

#[test]
fn a_remote_wake_into_a_full_sync_queue_is_not_lost() {
    let rounds = env("REMOTE_WAKE_ROUNDS", 300);
    // Measuring runs every round; a plain test stops at the first lost wake.
    let measuring = std::env::var_os("REMOTE_WAKE_ROUNDS").is_some();
    let queue = env("REMOTE_WAKE_QUEUE", 1);
    let threads = env("REMOTE_WAKE_THREADS", 4);
    let tasks = env("REMOTE_WAKE_TASKS", 64);
    let limit = Duration::from_millis(env("REMOTE_WAKE_LIMIT_MS", 3000) as u64);

    #[allow(deprecated)]
    let rt = Runtime::builder().sync_queue_size(queue).build().unwrap();

    // One slot per task, refilled every round.
    let slots: Vec<Arc<Mutex<Option<Waker>>>> = (0..tasks).map(|_| Arc::default()).collect();
    let start = Arc::new(Barrier::new(threads + 1));
    let stop = Arc::new(AtomicBool::new(false));
    let wakers: Vec<_> = (0..threads)
        .map(|t| {
            let slots = slots.clone();
            let start = start.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                loop {
                    start.wait();
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    for slot in slots.iter().skip(t).step_by(threads) {
                        if let Some(waker) = slot.lock().unwrap().take() {
                            waker.wake();
                        }
                    }
                }
            })
        })
        .collect();

    // The watchdog: a round running past the limit lost a wake. It wakes the
    // runtime so that the round can finish and the next one start.
    let round_started = Arc::new(Mutex::new(None::<Instant>));
    let main_waker = Arc::new(Mutex::new(None::<Waker>));
    let lost = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let (round_started, main_waker, lost, done) = (
            round_started.clone(),
            main_waker.clone(),
            lost.clone(),
            done.clone(),
        );
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(50));
                let mut started = round_started.lock().unwrap();
                if started.is_some_and(|s| s.elapsed() > limit) {
                    // Rescue again later if this round lost more than one.
                    *started = Some(Instant::now());
                    lost.fetch_add(1, Ordering::SeqCst);
                    if let Some(waker) = main_waker.lock().unwrap().as_ref() {
                        waker.wake_by_ref();
                    }
                }
            }
        })
    };

    let rounds = rt.block_on(async {
        poll_fn(|cx| {
            *main_waker.lock().unwrap() = Some(cx.waker().clone());
            Poll::Ready(())
        })
        .await;
        let mut run = 0;
        for _ in 0..rounds {
            if !measuring && lost.load(Ordering::SeqCst) > 0 {
                break;
            }
            run += 1;
            let registered = Arc::new(AtomicUsize::new(0));
            let handles: Vec<_> = slots
                .iter()
                .map(|slot| {
                    compio_runtime::spawn(WaitForWake {
                        slot: slot.clone(),
                        registered: registered.clone(),
                        armed: false,
                    })
                })
                .collect();
            while registered.load(Ordering::SeqCst) < tasks {
                yield_now().await;
            }
            *round_started.lock().unwrap() = Some(Instant::now());
            start.wait();
            for handle in handles {
                handle.await.unwrap();
            }
            *round_started.lock().unwrap() = None;
        }
        run
    });

    done.store(true, Ordering::SeqCst);
    stop.store(true, Ordering::SeqCst);
    start.wait();
    for waker in wakers {
        waker.join().unwrap();
    }
    watchdog.join().unwrap();

    let lost = lost.load(Ordering::SeqCst);
    println!(
        "remote_wake: queue {queue}, threads {threads}, tasks {tasks}: lost a wake in {lost} of \
         {rounds} rounds"
    );
    assert_eq!(lost, 0, "{lost} of {rounds} rounds lost a remote wake");
}
