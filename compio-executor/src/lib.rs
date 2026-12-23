//! Executor for compio runtime.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![allow(unused_features)]
#![warn(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]
#![doc(
    html_logo_url = "https://github.com/compio-rs/compio-logo/raw/refs/heads/master/generated/colored-bold.svg"
)]
#![doc(
    html_favicon_url = "https://github.com/compio-rs/compio-logo/raw/refs/heads/master/generated/colored-bold.svg"
)]

use std::{any::Any, cell::Cell, fmt::Debug, ptr::NonNull, sync::Arc, task::Waker};

use crate::{
    queue::{TaskId, TaskQueue},
    task::Task,
};

pub mod console;
mod join_handle;
mod queue;
mod scheduler;
mod tag;
mod task;
mod util;
mod waker;

use compio_log::{instrument, trace};
use compio_send_wrapper::SendWrapper;
pub use console::SpawnMeta;
use crossbeam_queue::ArrayQueue;
pub use join_handle::{JoinError, JoinHandle, ResumeUnwind};
pub use scheduler::{Runnable, Scheduler, SchedulerFactory, TaskKey};
pub use tag::TaskTag;
use util::panic_guard;

cfg_select! {
    loom => {
        use loom::{cell::UnsafeCell, hint, sync::atomic::*, thread::yield_now};
    }
    _ => {
        use std::{hint, sync::atomic::*, thread::yield_now};

        #[repr(transparent)]
        struct UnsafeCell<T>(std::cell::UnsafeCell<T>);

        impl<T> UnsafeCell<T> {
            pub fn new(value: T) -> Self {
                Self(std::cell::UnsafeCell::new(value))
            }

            #[inline(always)]
            pub fn with_mut<F, R>(&self, f: F) -> R
            where
                F: FnOnce(*mut T) -> R,
            {
                f(self.0.get())
            }

            #[inline(always)]
            pub fn with<F, R>(&self, f: F) -> R
            where
                F: FnOnce(*const T) -> R,
            {
                f(self.0.get())
            }
        }
    }
}

pub(crate) type PanicResult<T> = Result<T, Panic>;
pub(crate) type Panic = Box<dyn Any + Send + 'static>;

/// A dual-queue executor optimized for singlethreaded usecase, with support for
/// multithreaded wakes.
///
/// Same-thread wakes ([`Waker::wake`]) will schedule tasks within the queue
/// directly; cross-thread wakes will send task id's to a channel, and
/// piggybacked to singlethreaded wakes or ticks. This ensures maximum
/// performance for singlethreaded scenario at the trade-off of worse tail
/// latency for multithreaded wake-ups.
///
/// Optionally, all [`Waker`]s generated from this executor can contain an extra
/// data, parameterized as `E`.
///
/// [`Waker`]: std::task::Waker
/// [`Waker::wake`]: std::task::Waker::wake
#[derive(Debug)]
pub struct Executor {
    ptr: NonNull<Shared>,
    config: ExecutorConfig,
    current_tag: Cell<TaskTag>,
    /// Whether killed tasks are being dropped, so that tasks spawned by their
    /// destructors are killed as well.
    reaping: Cell<bool>,
    /// Whether `cancel_tagged` marked tasks that have not been dropped yet.
    doomed: Cell<bool>,
}

/// Configuration for [`Executor`].
#[derive(Debug, Clone)]
pub struct ExecutorConfig {
    /// The size of the sync queue, which holds task id's for cross-thread
    /// wakes.
    ///
    /// This is fixed and will create backpressure when full.
    pub sync_queue_size: usize,

    /// The size of the local queues, which hold tasks for same-thread
    /// execution.
    ///
    /// This is dynamically resized to avoid blocking.
    pub local_queue_size: usize,

    /// The maximum number of hot tasks to run in each tick.
    pub max_interval: u32,

    /// A waker to be woken when a task is scheduled.
    ///
    /// This is useful for waking up drivers that switch to kernel state when
    /// idle.
    pub waker: Option<Waker>,

    /// Decides the order in which runnable tasks are polled. Defaults to
    /// `None`, which polls them in FIFO order.
    ///
    /// The factory is called once, when the executor is created.
    pub scheduler: Option<SchedulerFactory>,

    /// Called with the panic of a task that nobody observed. Defaults to
    /// `None`, which drops such panics silently.
    ///
    /// See [`PanicHandler`] for when it is called.
    pub on_unobserved_panic: Option<PanicHandler>,
}

/// Receives the panic of a task whose result was dropped unread.
///
/// A task that panics stores the panic as its result, for its [`JoinHandle`]
/// to return as [`JoinError::Panicked`]. When nobody takes that result, the
/// handler is called once, with the key of the task and the panic payload:
///
/// - when the task panics, if its handle was [detached](JoinHandle::detach)
///   or dropped before, on the thread of the executor;
/// - when its handle is dropped without being awaited, if the task panicked
///   before, on the thread that drops the handle.
///
/// It is not called for a panic that was observed, by awaiting the handle
/// or with [`JoinHandle::cancel`], nor for a result dropped while the thread
/// is already panicking, which is leaked instead.
///
/// The handler is called while no state of the executor is borrowed. It must
/// not panic, which aborts the process, and should return quickly: record
/// the payload, and act on it later.
///
/// Only tasks spawned after the executor is created with it carry it; with
/// none, tasks carry nothing.
#[derive(Clone)]
pub struct PanicHandler(Arc<dyn Fn(TaskKey, Box<dyn Any + Send>) + Send + Sync>);

impl PanicHandler {
    /// Creates a handler that calls `f`.
    pub fn new(f: impl Fn(TaskKey, Box<dyn Any + Send>) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    pub(crate) fn call(&self, key: TaskKey, panic: Panic) {
        (self.0)(key, panic)
    }
}

impl Debug for PanicHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PanicHandler").finish_non_exhaustive()
    }
}

impl Default for ExecutorConfig {
    fn default() -> Self {
        Self {
            sync_queue_size: 64,
            local_queue_size: 64,
            max_interval: 61,
            waker: None,
            scheduler: None,
            on_unobserved_panic: None,
        }
    }
}

pub(crate) struct Shared {
    waker: Option<Waker>,
    sync: ArrayQueue<TaskId>,
    pending: AtomicUsize,
    queue: SendWrapper<TaskQueue>,
    /// Set whenever [`Executor::has_task`] may have turned true; see
    /// [`Executor::became_ready`].
    #[cfg(compio_sim)]
    became_ready: Arc<std::sync::atomic::AtomicBool>,
}

impl Shared {
    /// Note that [`Executor::has_task`] may have turned true: after a task
    /// was made runnable, a wake from another thread was pushed, or tasks
    /// were doomed. `Release`, so that a simulator that reads the flag with
    /// `Acquire` then sees the change.
    #[inline]
    pub(crate) fn note_ready(&self) {
        #[cfg(compio_sim)]
        self.became_ready
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Drain all pending cross-thread wakes into the local hot `queue`.
    ///
    /// Skips the expensive [`ArrayQueue::pop`] entirely when nothing has been
    /// pushed, using a single relaxed-ish load of [`Shared::pending`] instead
    /// of crossbeam's `SeqCst` empty check.
    #[inline]
    pub(crate) fn drain_sync(&self, queue: &TaskQueue) {
        if self.pending.load(Ordering::Acquire) == 0 {
            return;
        }

        let mut drained: usize = 0;
        while let Some(id) = self.sync.pop() {
            queue.make_hot(id);
            drained += 1;
        }

        if drained != 0 {
            self.pending.fetch_sub(drained, Ordering::Release);
        }
    }
}

impl Executor {
    /// Create a new executor.
    pub fn new() -> Self {
        Self::with_config(ExecutorConfig::default())
    }

    /// Create a new executor with config.
    pub fn with_config(mut config: ExecutorConfig) -> Self {
        let ptr = Box::into_raw(Box::new(Shared {
            waker: config.waker.take(),
            sync: ArrayQueue::new(config.sync_queue_size),
            pending: AtomicUsize::new(0),
            queue: SendWrapper::new(TaskQueue::new(
                config.local_queue_size,
                config.scheduler.as_ref().map(SchedulerFactory::build),
                config.on_unobserved_panic.clone(),
            )),
            #[cfg(compio_sim)]
            became_ready: Arc::default(),
        }));

        Self {
            config,
            ptr: unsafe { NonNull::new_unchecked(ptr) },
            current_tag: Cell::new(TaskTag::NONE),
            reaping: Cell::new(false),
            doomed: Cell::new(false),
        }
    }

    /// Spawn a future onto the executor.
    ///
    /// The task gets the [current tag](Self::current_tag).
    #[track_caller]
    pub fn spawn<F: Future + 'static>(&self, fut: F) -> JoinHandle<F::Output> {
        self.spawn_at(fut, SpawnMeta::capture())
    }

    /// Spawn a future onto the executor, attributing it to `meta`.
    ///
    /// This is only useful for wrappers around [`spawn`] that want
    /// [`tokio-console`] to blame their own caller instead of themselves;
    /// [`SpawnMeta`] is a zero-sized no-op without the `console` feature.
    ///
    /// [`spawn`]: Self::spawn
    /// [`tokio-console`]: crate::console
    pub fn spawn_at<F: Future + 'static>(&self, fut: F, meta: SpawnMeta) -> JoinHandle<F::Output> {
        let shared = self.shared();
        let tracker = shared.queue.tracker();
        // SAFETY: Executor cannot be sent to ther thread
        let queue = unsafe { shared.queue.get_unchecked() };
        let task = queue.insert(
            self.ptr,
            tracker,
            fut,
            meta,
            self.current_tag.get(),
            self.reaping.get(),
        );
        shared.note_ready();

        JoinHandle::new(task)
    }

    /// Retrieve all sync tasks, schedule those to the tail of `hot` queue
    /// and run at most [`max_interval`] tasks, in FIFO order or in the order
    /// of the [scheduler](ExecutorConfig::scheduler).
    ///
    /// Running start with `hot` tasks, then `cold` ones. Finished tasks will
    /// be pushed back to tail of `cold` queue.
    ///
    /// Return whether there are still hot tasks after the tick.
    ///
    /// [`max_interval`]: ExecutorConfig::max_interval
    pub fn tick(&self) -> bool {
        let queue = self.queue();

        self.shared().drain_sync(queue);
        if self.doomed.get() {
            self.reap(queue);
        }

        // Each poll makes the tag of the polled task current. Give the caller
        // its own tag back afterwards.
        let outer = self.current_tag.get();
        let more = self.run(queue);
        self.current_tag.set(outer);
        more
    }

    fn run(&self, queue: &TaskQueue) -> bool {
        if queue.has_scheduler() {
            self.run_scheduled(queue);
            return queue.has_hot();
        }
        for id in queue.iter_hot().take(self.config.max_interval as _) {
            queue.make_cold(id);
            // The task may have been cancelled with its tag, and dropped, after the
            // iterator moved on to it.
            let Some((task, tag)) = queue.take(id) else {
                continue;
            };
            self.poll(queue, id, task, tag);
        }

        queue.has_hot()
    }

    /// Poll up to `max_interval` tasks in the order of the scheduler.
    #[cold]
    fn run_scheduled(&self, queue: &TaskQueue) {
        for _ in 0..self.config.max_interval {
            let Some((id, task, tag)) = queue.pop_scheduled() else {
                return;
            };
            self.poll(queue, id, task, tag);
        }
    }

    /// Poll one task that was taken out of the queue.
    fn poll(&self, queue: &TaskQueue, id: TaskId, task: Task, tag: TaskTag) {
        self.current_tag.set(tag);

        // SAFETY: Only the owning executor polls this task. Completed
        // tasks are removed from the queue before they can be run again.
        let res = unsafe { task.run() };
        if res.is_ready() {
            // SAFETY: We're removing it soon, so drop will only be called once.
            // The shared pointer is kept valid until the Executor is dropped,
            // to avoid use-after-free issues with concurrent wakers.
            unsafe { task.drop() };
            // A waker on another thread may still be scheduling this task and
            // reading `Shared`. Once removed, the task is no longer in the
            // queue for `Executor::drop` to wait on, so wait here: `drop`
            // marked it cancelled, so later wakes return before they load
            // `Shared`.
            task.wait_for_scheduling();
            queue.remove(id);
        } else if let Some(task) = queue.reset(id, task) {
            // The task was killed while it was being polled.
            self.kill(task);
        }

        if self.doomed.get() {
            self.reap(queue);
        }
    }

    /// Drop the tasks marked by [`cancel_tagged`](Self::cancel_tagged).
    #[cold]
    fn reap(&self, queue: &TaskQueue) {
        self.doomed.set(false);
        loop {
            let tasks = queue.take_doomed();
            if tasks.is_empty() {
                return;
            }
            for task in tasks {
                self.kill(task);
            }
        }
    }

    /// Drop the future of a task that was removed from the queue, and wake its
    /// `JoinHandle`.
    #[cold]
    fn kill(&self, task: Task) {
        trace!(?task, "Killing task");
        let reaping = self.reaping.replace(true);
        // SAFETY: The task has been removed from the queue, so this is the
        // only time the executor finalizes it.
        unsafe { task.kill() };
        // As in `poll`, the task has left the queue, so wait for wakes that
        // are still scheduling it.
        task.wait_for_scheduling();
        self.reaping.set(reaping);
    }

    /// Cancels every task tagged `tag`, and returns how many there are.
    ///
    /// This includes tasks waiting to be woken, and the calling task itself
    /// if it has the tag. Their futures are not dropped right away but before
    /// the executor polls anything else: when the current poll returns, or at
    /// the start of the next [`tick`](Self::tick). Their [`JoinHandle`]s are
    /// woken then and return [`JoinError::Cancelled`]. Tasks spawned by the
    /// destructors of these futures are cancelled as well. Tasks spawned
    /// afterwards are not affected, even with the same tag.
    ///
    /// ```
    /// use compio_executor::{Executor, TaskTag};
    ///
    /// let exe = Executor::new();
    /// let task = exe.with_tag(TaskTag(1), || exe.spawn(std::future::pending::<()>()));
    /// exe.tick();
    ///
    /// assert_eq!(exe.cancel_tagged(TaskTag(1)), 1);
    /// exe.tick();
    /// assert!(task.is_finished());
    /// assert_eq!(exe.num_alive_tasks(), 0);
    /// ```
    pub fn cancel_tagged(&self, tag: TaskTag) -> usize {
        let count = self.queue().doom_tagged(tag);
        if count != 0 {
            self.doomed.set(true);
            self.shared().note_ready();
            if let Some(waker) = &self.shared().waker {
                // Get a driver that is waiting for I/O to tick again.
                waker.wake_by_ref();
            }
        }
        count
    }

    /// Whether the executor is dropping a killed task (see
    /// [`cancel_tagged`](Self::cancel_tagged)): what the task's future drops
    /// now goes with the task.
    #[doc(hidden)]
    pub fn is_reaping(&self) -> bool {
        self.reaping.get()
    }

    /// Returns the tag that a task spawned now gets.
    ///
    /// This is the tag of the task being polled, inside
    /// [`with_tag`](Self::with_tag) the tag passed to it, and
    /// [`TaskTag::NONE`] otherwise.
    pub fn current_tag(&self) -> TaskTag {
        self.current_tag.get()
    }

    /// Runs `f` with `tag` as the [current tag](Self::current_tag), so that
    /// the tasks it spawns, and in turn the tasks those spawn, carry `tag`.
    ///
    /// ```
    /// use compio_executor::{Executor, TaskTag};
    ///
    /// let exe = Executor::new();
    /// exe.with_tag(TaskTag(1), || {
    ///     assert_eq!(exe.current_tag(), TaskTag(1));
    ///     exe.spawn(async {}).detach();
    /// });
    /// assert_eq!(exe.current_tag(), TaskTag::NONE);
    /// ```
    pub fn with_tag<R>(&self, tag: TaskTag, f: impl FnOnce() -> R) -> R {
        struct Restore<'a>(&'a Cell<TaskTag>, TaskTag);

        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }

        let _restore = Restore(&self.current_tag, self.current_tag.replace(tag));
        f()
    }

    /// Check if there's still scheduled task that needs to be ran.
    ///
    /// Under `--cfg compio_sim` a task woken from another thread counts once
    /// its wake has been pushed, though only the next [`tick`](Self::tick)
    /// moves it to the hot queue: a simulator that asks before it advances
    /// time or reports a deadlock must not miss it. A wake still being pushed
    /// may be missed, as on any check made while another thread runs.
    #[doc(hidden)]
    pub fn has_task(&self) -> bool {
        self.doomed.get() || self.queue().has_hot() || self.has_remote_wakes()
    }

    /// A flag this executor sets whenever [`has_task`](Self::has_task) may
    /// have turned true: a task was spawned or woken, a wake from another
    /// thread was pushed, or tasks were doomed. Only the caller clears it.
    ///
    /// A simulator that drives many runtimes keeps the set of those that
    /// may have tasks from it instead of asking each: it clears the flag,
    /// then asks `has_task`, and asks again only once the flag is set again.
    /// Between a `false` from `has_task` and the next change that makes it
    /// true, the flag is set, so no runtime with a task is missed.
    #[cfg(compio_sim)]
    #[doc(hidden)]
    pub fn became_ready(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.shared().became_ready.clone()
    }

    /// Whether a wake from another thread waits in the sync queue.
    #[cfg(compio_sim)]
    fn has_remote_wakes(&self) -> bool {
        let shared = self.shared();
        // `pending` is reserved before each push: zero means none is queued,
        // without crossbeam's costlier check.
        shared.pending.load(Ordering::Acquire) != 0 && !shared.sync.is_empty()
    }

    /// Outside a simulation `tick` drains the wakes anyway, as the driver
    /// waker that each one calls makes the runtime poll.
    #[cfg(not(compio_sim))]
    fn has_remote_wakes(&self) -> bool {
        false
    }

    /// Returns the number of alive tasks in the executor.
    ///
    /// A task is alive from the moment it is spawned until the [`tick`] where
    /// it completes or where its cancellation is processed. It does not
    /// matter whether the task is scheduled to run or waiting to be woken.
    ///
    /// [`tick`]: Self::tick
    pub fn num_alive_tasks(&self) -> usize {
        self.queue().len()
    }

    /// Clear the executor, drop all tasks.
    ///
    /// This should be called only in context of the runtime, if any future may
    /// use it. Any panic happened during dropping the future will cause the
    /// process to abort. If this was not called before dropping, all tasks will
    /// be leakded.
    pub fn clear(&self) {
        instrument!(compio_log::Level::TRACE, "Executor::drop");
        trace!("Dropping Executor");

        while self.shared().sync.pop().is_some() {}
        unsafe { self.queue().clear() };
    }

    #[inline(always)]
    fn shared(&self) -> &Shared {
        unsafe { self.ptr.as_ref() }
    }

    #[inline(always)]
    fn queue(&self) -> &TaskQueue {
        // SAFETY: Executor is single threaded
        unsafe { self.shared().queue.get_unchecked() }
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        self.clear();
        unsafe { drop(Box::from_raw(self.ptr.as_ptr())) };
    }
}

impl Default for Executor {
    fn default() -> Self {
        Self::new()
    }
}
