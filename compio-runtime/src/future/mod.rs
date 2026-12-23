use std::task::Waker;

use compio_buf::BufResult;
use compio_driver::{Extra, Key, OpCode, Proactor, PushEntry};
use compio_log::instrument;

fn poll_task<T: OpCode>(
    driver: &mut Proactor,
    waker: &Waker,
    key: Key<T>,
) -> PushEntry<Key<T>, BufResult<usize, T>> {
    instrument!(compio_log::Level::DEBUG, "poll_task", ?key);
    driver.pop(key).map_pending(|k| {
        driver.update_waker(&k, waker);
        k
    })
}

fn poll_task_with_extra<T: OpCode>(
    driver: &mut Proactor,
    waker: &Waker,
    key: Key<T>,
) -> PushEntry<Key<T>, (BufResult<usize, T>, Extra)> {
    instrument!(compio_log::Level::DEBUG, "poll_task_with_extra", ?key);
    driver.pop_with_extra(key).map_pending(|k| {
        driver.update_waker(&k, waker);
        k
    })
}

fn poll_multishot<T: OpCode>(
    driver: &mut Proactor,
    waker: &Waker,
    key: &Key<T>,
) -> Option<BufResult<usize, Extra>> {
    instrument!(compio_log::Level::DEBUG, "poll_multishot", ?key);
    if let Some(res) = driver.pop_multishot(key) {
        return Some(res);
    }
    driver.update_waker(key, waker);
    None
}

fn submit_raw<T: OpCode + 'static>(
    driver: &mut Proactor,
    op: T,
    extra: Option<Extra>,
) -> PushEntry<Key<T>, BufResult<usize, T>> {
    // The op carries the tag of the task that pushes it, so the blocking work
    // of a cancelled op dies with a killed process.
    #[cfg(all(compio_sim, target_os = "linux"))]
    driver.set_push_tag(crate::Runtime::try_with_current(|rt| rt.current_tag().0).unwrap_or(0));
    match extra {
        Some(e) => driver.push_with_extra(op, e),
        None => driver.push(op),
    }
}

/// Cancel the op of a future that is dropped before it completes. With
/// `--cfg compio_sim`, the op of a task killed with its process (the executor
/// reaps it) drops the blocking work it deferred, as the process's thread
/// pool dies with it; any other cancelled op's work still runs, as on the
/// thread pool.
pub(crate) fn cancel_dropped<T: OpCode>(driver: &std::cell::RefCell<Proactor>, key: Key<T>) {
    #[cfg(all(compio_sim, target_os = "linux"))]
    if crate::Runtime::try_with_current(|rt| rt.executor.is_reaping()).unwrap_or(false) {
        driver.borrow_mut().cancel_killed(key);
        return;
    }
    driver.borrow_mut().cancel(key);
}

mod combinator;
#[allow(clippy::module_inception)]
mod future;
mod stream;

pub use combinator::*;
pub use future::*;
pub use stream::*;
