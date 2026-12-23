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

thread_local! {
    static TOKEN: RefCell<Option<compio_runtime::CancelToken>> = const { RefCell::new(None) };
}

/// The result of an Asyncify op that pushes `n` to `log`, awaited with
/// `token`: its errno, and its data if the closure ran.
async fn asyncify_with(log: Log, n: u32, token: compio_runtime::CancelToken) -> (Option<i32>, u32) {
    use compio_runtime::FutureExt;
    let op = compio_driver::op::Asyncify::new(move || {
        log.lock().unwrap().push(n);
        compio_buf::BufResult(Ok(0), n)
    });
    let compio_buf::BufResult(res, op) = compio_runtime::submit(op).with_cancel(token).await;
    (
        res.err().and_then(|e| e.raw_os_error()),
        compio_buf::IntoInner::into_inner(op),
    )
}

#[test]
fn a_token_cancel_lets_the_closure_run_once() {
    let _guard = sim::install(Rc::new(Idle)).unwrap();
    let rt = Runtime::new().unwrap();
    let log = Log::default();
    let res = rt.block_on(async {
        let token = compio_runtime::CancelToken::new();
        let waiter = compio_runtime::spawn(asyncify_with(log.clone(), 1, token.clone()));
        // The op is pushed, and cancelled in the same round, before the driver
        // reaches it.
        compio_runtime::spawn(async move { token.cancel() }).detach();
        waiter.await.unwrap()
    });
    // As in dst.6 the awaiter sees the cancel; the closure ran, once.
    assert_eq!(res, (Some(libc::ECANCELED), 1));
    assert_eq!(*log.lock().unwrap(), vec![1]);
}

#[test]
fn a_closure_cancels_a_later_queued_op() {
    let _guard = sim::install(Rc::new(Idle)).unwrap();
    let rt = Runtime::new().unwrap();
    let log = Log::default();
    let (first, second) = rt.block_on(async {
        let token = compio_runtime::CancelToken::new();
        TOKEN.set(Some(token.clone()));
        let l = log.clone();
        // Submitted directly, so that its op is queued before the second.
        let first = compio_runtime::spawn(async move {
            let op = compio_driver::op::Asyncify::new(move || {
                l.lock().unwrap().push(1);
                TOKEN.take().unwrap().cancel();
                compio_buf::BufResult(Ok(0), ())
            });
            compio_runtime::submit(op).await.0.unwrap()
        });
        let second = compio_runtime::spawn(asyncify_with(log.clone(), 2, token));
        (first.await.unwrap(), second.await.unwrap())
    });
    assert_eq!(first, 0);
    // The second was queued behind the first: cancelled, but its closure ran.
    assert_eq!(second, (Some(libc::ECANCELED), 2));
    assert_eq!(*log.lock().unwrap(), vec![1, 2]);
}
