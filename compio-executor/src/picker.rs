use slotmap::{Key, KeyData};

use crate::queue::TaskId;

/// Chooses which ready task is polled next.
///
/// Without a picker, ready tasks are polled in FIFO order.
///
/// This is unstable, and only available with
/// `RUSTFLAGS="--cfg compio_unstable"`.
///
/// ```
/// use compio_executor::{Executor, Picker, TaskKey};
///
/// /// Polls the task that became ready last.
/// struct Newest;
///
/// impl Picker for Newest {
///     fn pick(&mut self, ready: &[TaskKey]) -> TaskKey {
///         ready[ready.len() - 1]
///     }
/// }
///
/// let exe = Executor::new();
/// exe.set_picker(Newest);
/// ```
#[cfg_attr(docsrs, doc(cfg(compio_unstable)))]
pub trait Picker: 'static {
    /// Returns one of the `ready` tasks.
    ///
    /// They are in FIFO order, and there is always at least one. A task that is
    /// never picked is never polled. The executor panics if the returned task
    /// is not ready.
    fn pick(&mut self, ready: &[TaskKey]) -> TaskKey;
}

/// Identifies a task within its executor.
///
/// A key is not reused while the executor lives. The same program polled in
/// the same order gets the same keys.
#[cfg_attr(docsrs, doc(cfg(compio_unstable)))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TaskKey(u64);

impl TaskKey {
    /// The key as an integer, for logging.
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

impl From<TaskId> for TaskKey {
    fn from(id: TaskId) -> Self {
        Self(id.data().as_ffi())
    }
}

impl From<TaskKey> for TaskId {
    fn from(key: TaskKey) -> Self {
        KeyData::from_ffi(key.0).into()
    }
}
