//! Under the simulated driver, a blocking closure runs on the runtime's thread
//! but outside of the driver, so it can use the runtime.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{cell::RefCell, io, rc::Rc, time::Duration};

use compio_driver::sim::{self, SimWorld};
use compio_runtime::{JoinHandle, Runtime};

struct Idle;

impl SimWorld for Idle {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }
}

thread_local! {
    static INNER: RefCell<Option<JoinHandle<usize>>> = const { RefCell::new(None) };
}

#[test]
fn blocking_closure_can_use_the_runtime() {
    let _guard = sim::install(Rc::new(Idle)).unwrap();
    let rt = Runtime::new().unwrap();
    let thread = std::thread::current().id();
    let n = rt.block_on(async move {
        compio_runtime::spawn_blocking(move || {
            assert_eq!(std::thread::current().id(), thread);
            // Both borrow the driver, which panicked while it ran the closure.
            Runtime::with_current(|rt| {
                rt.flush();
                // A nested blocking closure, queued from inside the first one.
                let inner =
                    rt.spawn(async { compio_runtime::spawn_blocking(|| 2).await.unwrap() + 3 });
                INNER.set(Some(inner));
            });
            1
        })
        .await
        .unwrap()
    });
    assert_eq!(n, 1);
    let inner = INNER.take().expect("the closure did not run");
    assert_eq!(rt.block_on(inner).unwrap(), 5);
}

#[test]
fn blocking_closures_run_in_spawn_order() {
    let _guard = sim::install(Rc::new(Idle)).unwrap();
    let rt = Runtime::new().unwrap();
    let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    rt.block_on(async {
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let order = order.clone();
                compio_runtime::spawn_blocking(move || order.lock().unwrap().push(i))
            })
            .collect();
        for h in handles {
            h.await.unwrap();
        }
    });
    assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3]);
}

/// Returns `Pending` once, so that the tasks spawned before it run.
async fn yield_now() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if yielded {
            std::task::Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await
}

type Log = std::sync::Arc<std::sync::Mutex<Vec<u32>>>;

/// A task that pushes `n` to `log` from a blocking closure.
fn push_later(log: &Log, n: u32) -> JoinHandle<()> {
    let log = log.clone();
    compio_runtime::spawn(async move {
        compio_runtime::spawn_blocking(move || log.lock().unwrap().push(n))
            .await
            .unwrap();
    })
}

#[test]
fn a_dropped_task_still_runs_the_closure_it_submitted() {
    let _guard = sim::install(Rc::new(Idle)).unwrap();
    let rt = Runtime::new().unwrap();
    let log = Log::default();
    rt.block_on(async {
        // Submitted, and dropped before the driver reached it, then after.
        let first = push_later(&log, 1);
        yield_now().await;
        drop(first);
        let second = push_later(&log, 2);
        yield_now().await;
        rt.flush();
        compio_runtime::spawn(async {}).await.unwrap();
        drop(second);
        push_later(&log, 3).await.unwrap();
    });
    // As on the thread pool, which took each job as it was submitted.
    assert_eq!(*log.lock().unwrap(), vec![1, 2, 3]);
}

#[test]
fn a_killed_task_runs_no_closure_it_submitted() {
    let _guard = sim::install(Rc::new(Idle)).unwrap();
    let rt = Runtime::new().unwrap();
    let log = Log::default();
    let tag = compio_runtime::TaskTag(7);
    rt.block_on(async {
        let killed = rt.with_tag(tag, || push_later(&log, 1));
        yield_now().await;
        // Killed with its process, whose thread pool dies with it.
        rt.cancel_tagged(tag);
        assert!(killed.await.is_err());
        push_later(&log, 2).await.unwrap();
    });
    assert_eq!(*log.lock().unwrap(), vec![2]);
}
