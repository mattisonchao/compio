use std::{fmt::Debug, ptr::NonNull};

use compio_send_wrapper::SendWrapper;
use slotmap::new_key_type;

use crate::{
    PanicHandler, Runnable, Scheduler, Shared, TaskTag, console::SpawnMeta, task::Task,
    util::assert_not_impl,
};

new_key_type! { pub struct TaskId; }

use compio_log::{instrument, trace};
use slotmap::SlotMap;

use crate::UnsafeCell;

/// A single-threaded dual queue (hot and cold) for scheduling tasks. With a
/// [`Scheduler`], runnable tasks are handed to it instead of the hot queue.
pub struct TaskQueue {
    inner: UnsafeCell<Inner>,
    // Given to every task, for its panic if nobody takes it.
    on_panic: Option<PanicHandler>,
}

assert_not_impl!(TaskQueue, Send);
assert_not_impl!(TaskQueue, Sync);

impl Debug for TaskQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        unsafe {
            self.with_inner(|inner| {
                f.debug_struct("TaskQueue")
                    .field("map", &inner.map)
                    .field("hot", &inner.hot)
                    .field("cold", &inner.cold)
                    .field("scheduler", &inner.scheduler.is_some())
                    .field("queued", &inner.queued)
                    .finish()
            })
        }
    }
}

struct Inner {
    map: SlotMap<TaskId, Item>,
    hot: List,
    cold: List,
    /// Tasks marked by [`TaskQueue::doom_tagged`] and not yet dropped.
    doomed: Vec<TaskId>,
    /// Decides the order of runnable tasks instead of the hot queue.
    scheduler: Option<Box<dyn Scheduler>>,
    /// Number of runnable tasks handed to the scheduler and not yet popped.
    queued: usize,
}

#[derive(Debug, Clone, Copy, Default)]
struct List {
    head: Option<TaskId>,
    tail: Option<TaskId>,
}

#[derive(Debug)]
struct Item {
    prev: Option<TaskId>,
    next: Option<TaskId>,
    task: Option<Task>,
    tag: TaskTag,
    is_hot: bool,
    /// To be dropped instead of polled again.
    doomed: bool,
}

#[derive(Debug)]
pub struct Iter<'a> {
    queue: &'a TaskQueue,
    curr: Option<TaskId>,
}

type QueueMarker = bool;
const HOT: QueueMarker = true;
const COLD: QueueMarker = false;

impl TaskQueue {
    pub fn new(
        size: usize,
        scheduler: Option<Box<dyn Scheduler>>,
        on_panic: Option<PanicHandler>,
    ) -> Self {
        Self {
            inner: UnsafeCell::new(Inner::new(size, scheduler)),
            on_panic,
        }
    }

    /// Clear the map.
    ///
    /// # Safety
    ///
    /// Must only be called by `Executor`.
    pub unsafe fn clear(&self) {
        instrument!(compio_log::Level::DEBUG, "TaskQueue::clear");

        // As on compio's master (#1113): a destructor can spawn, so the tasks are
        // dropped outside the borrow of the queue, until none is left.
        loop {
            let tasks: Vec<Task> = unsafe {
                self.with_inner(|inner| {
                    inner.hot = List::default();
                    inner.cold = List::default();
                    inner.doomed.clear();
                    inner.queued = 0;
                    let Inner { map, scheduler, .. } = inner;
                    map.drain()
                        .filter_map(|(key, item)| {
                            if let Some(scheduler) = scheduler {
                                scheduler.remove(key.into());
                            }
                            item.task
                        })
                        .collect()
                })
            };
            if tasks.is_empty() {
                trace!("Map empty, return");
                return;
            }
            for task in tasks {
                trace!(?task, "Dropping task");
                unsafe { task.drop() };
                task.wait_for_scheduling();
            }
        }
    }

    /// Whether a task is being polled: it is out of its slot then.
    pub fn is_polling(&self) -> bool {
        unsafe { self.with_inner(|inner| inner.map.values().any(|item| item.task.is_none())) }
    }

    pub fn has_hot(&self) -> bool {
        unsafe {
            self.with_inner(|inner| {
                if inner.scheduler.is_some() {
                    inner.queued != 0
                } else {
                    inner.hot.head.is_some()
                }
            })
        }
    }

    /// Number of tasks in the queue, hot and cold.
    pub fn len(&self) -> usize {
        unsafe { self.with_inner(|inner| inner.map.len()) }
    }

    /// Take a task out for polling, together with its tag.
    pub fn take(&self, key: TaskId) -> Option<(Task, TaskTag)> {
        unsafe {
            self.with_inner(|inner| {
                inner.map.get_mut(key).map(|item| {
                    let task = item.task.take().expect("Task has already been taken");
                    (task, item.tag)
                })
            })
        }
    }

    /// Put a task back after a poll that did not complete it.
    ///
    /// Returns the task instead if it was doomed meanwhile; it is then removed
    /// and must be killed by the caller.
    pub fn reset(&self, key: TaskId, task: Task) -> Option<Task> {
        unsafe {
            self.with_inner(|inner| {
                let place = inner.map.get_mut(key).expect("Invalid key");
                debug_assert!(place.task.is_none(), "Task was not taken");
                if place.doomed {
                    inner.detach(key);
                    inner.map.remove(key);
                    return Some(task);
                }
                place.task = Some(task);
                None
            })
        }
    }

    pub fn insert<F: Future + 'static>(
        &self,
        shared: NonNull<Shared>,
        tracker: SendWrapper<()>,
        future: F,
        meta: SpawnMeta,
        tag: TaskTag,
        doomed: bool,
    ) -> Task {
        unsafe {
            self.with_inner(|inner| {
                let mut ret = None;
                let key = inner.map.insert_with_key(|key| {
                    let [ptr, r] = Task::new::<F, 2>(
                        key,
                        shared,
                        tracker,
                        future,
                        meta,
                        self.on_panic.clone(),
                    );
                    ret = Some(r);
                    Item {
                        prev: None,
                        next: None,
                        task: Some(ptr),
                        tag,
                        is_hot: true,
                        doomed,
                    }
                });
                #[cfg(compio_sim)]
                if let Some(scheduler) = &mut inner.scheduler {
                    scheduler.spawned(key.into(), meta.location());
                }
                if doomed {
                    // Never polled: it waits on the cold queue to be dropped.
                    inner.link_tail::<COLD>(key);
                    inner.doomed.push(key);
                } else {
                    inner.ready(key);
                }
                ret.take().expect("Task was not initialized")
            })
        }
    }

    pub fn make_hot(&self, key: TaskId) {
        unsafe { self.with_inner(|inner| inner.make_hot(key)) }
    }

    /// Whether a [`Scheduler`] orders the runnable tasks.
    pub fn has_scheduler(&self) -> bool {
        unsafe { self.with_inner(|inner| inner.scheduler.is_some()) }
    }

    /// The next task the scheduler picks, taken out for polling with its tag.
    pub fn pop_scheduled(&self) -> Option<(TaskId, Task, TaskTag)> {
        unsafe { self.with_inner(|inner| inner.pop_scheduled()) }
    }

    pub fn make_cold(&self, key: TaskId) {
        unsafe { self.with_inner(|inner| inner.make_cold(key)) }
    }

    pub fn next_hot(&self, key: TaskId) -> Option<TaskId> {
        unsafe {
            self.with_inner(|inner| {
                inner.map.get(key).and_then(|item| {
                    debug_assert!(item.is_hot);
                    item.next
                })
            })
        }
    }

    pub fn hot_head(&self) -> Option<TaskId> {
        unsafe { self.with_inner(|inner| inner.hot.head) }
    }

    pub fn iter_hot(&self) -> Iter<'_> {
        Iter {
            queue: self,
            curr: self.hot_head(),
        }
    }

    pub fn remove(&self, key: TaskId) -> Option<Task> {
        unsafe {
            self.with_inner(|inner| {
                inner.map.get(key)?;
                inner.detach(key);
                inner.map.remove(key)?.task
            })
        }
    }

    /// Mark every task tagged `tag` to be dropped by [`take_doomed`], and
    /// return how many were newly marked.
    ///
    /// [`take_doomed`]: Self::take_doomed
    pub fn doom_tagged(&self, tag: TaskTag) -> usize {
        unsafe {
            self.with_inner(|inner| {
                let mut count = 0;
                for (key, item) in &mut inner.map {
                    if item.tag == tag && !item.doomed {
                        item.doomed = true;
                        inner.doomed.push(key);
                        count += 1;
                    }
                }
                count
            })
        }
    }

    /// Remove the doomed tasks that are not being polled and return them, in
    /// the order they were marked.
    ///
    /// A doomed task that is being polled stays; [`reset`] returns it instead
    /// once its poll is over.
    ///
    /// [`reset`]: Self::reset
    pub fn take_doomed(&self) -> Vec<Task> {
        unsafe {
            self.with_inner(|inner| {
                let doomed = std::mem::take(&mut inner.doomed);
                let mut tasks = Vec::with_capacity(doomed.len());
                for key in doomed {
                    if inner.map.get(key).is_some_and(|item| item.task.is_some()) {
                        inner.detach(key);
                        tasks.extend(inner.map.remove(key).and_then(|item| item.task));
                    }
                }
                tasks
            })
        }
    }

    /// # Safety
    ///
    /// The caller must ensure that no concurrent access to the queue occurs
    /// while this reference is active.
    #[inline(always)]
    unsafe fn with_inner<R, F: FnOnce(&mut Inner) -> R>(&self, f: F) -> R {
        // SAFETY: Caller must ensure no concurrent access to the queue.
        self.inner.with_mut(|inner| f(unsafe { &mut *inner }))
    }
}

impl Inner {
    fn new(size: usize, scheduler: Option<Box<dyn Scheduler>>) -> Self {
        Self {
            map: SlotMap::with_capacity_and_key(size),
            hot: List::default(),
            cold: List::default(),
            doomed: Vec::new(),
            scheduler,
            queued: 0,
        }
    }

    /// Make a task runnable: link it to the hot queue, or hand it to the
    /// scheduler.
    fn ready(&mut self, key: TaskId) {
        if self.scheduler.is_some() {
            self.schedule(key);
        } else {
            self.link_tail::<HOT>(key);
        }
    }

    #[cold]
    fn schedule(&mut self, key: TaskId) {
        let item = &mut self.map[key];
        item.is_hot = true;
        item.prev = None;
        item.next = None;
        let tag = item.tag;
        if let Some(scheduler) = &mut self.scheduler {
            self.queued += 1;
            scheduler.schedule(Runnable {
                key: key.into(),
                tag,
            });
        }
    }

    /// Ask the scheduler for the next runnable task, skipping tasks that have
    /// left the queue since they were scheduled, and move it to the cold
    /// queue.
    #[cold]
    fn pop_scheduled(&mut self) -> Option<(TaskId, Task, TaskTag)> {
        while self.queued != 0 {
            let Some(key) = self.scheduler.as_mut()?.next() else {
                debug_assert!(false, "Scheduler::next returned None with tasks queued");
                return None;
            };
            let key = TaskId::from(key);
            let Some(item) = self.map.get_mut(key) else {
                continue;
            };
            if !item.is_hot {
                continue;
            }
            item.is_hot = false;
            self.queued -= 1;
            self.link_tail::<COLD>(key);
            let item = &mut self.map[key];
            let task = item.task.take().expect("Task has already been taken");
            return Some((key, task, item.tag));
        }
        None
    }

    /// Take a task that is about to leave the map off its queue.
    fn detach(&mut self, key: TaskId) {
        if !self.map[key].is_hot {
            self.unlink::<COLD>(key);
        } else if self.scheduler.is_some() {
            self.queued -= 1;
        } else {
            self.unlink::<HOT>(key);
        }
        if let Some(scheduler) = &mut self.scheduler {
            scheduler.remove(key.into());
        }
    }

    /// Link a task to the end of a queue
    fn link_tail<const HOT: QueueMarker>(&mut self, key: TaskId) {
        let list = if HOT { &mut self.hot } else { &mut self.cold };
        let old_tail = list.tail;

        list.tail = Some(key);
        if list.head.is_none() {
            list.head = Some(key);
        }

        let item = self.map.get_mut(key).expect("item exists");
        item.prev = old_tail;
        item.next = None;
        item.is_hot = HOT;

        if let Some(tail_key) = old_tail
            && let Some(tail_item) = self.map.get_mut(tail_key)
        {
            tail_item.next = Some(key);
        }
    }

    fn unlink<const HOT: QueueMarker>(&mut self, key: TaskId) {
        let list = if HOT { &mut self.hot } else { &mut self.cold };

        let (prev, next) = {
            let item = self.map.get(key).expect("item exists");
            debug_assert_eq!(item.is_hot, HOT);
            (item.prev, item.next)
        };

        if list.head == Some(key) {
            list.head = next;
        }
        if list.tail == Some(key) {
            list.tail = prev;
        }

        if let Some(prev_key) = prev
            && let Some(prev_item) = self.map.get_mut(prev_key)
        {
            prev_item.next = next;
        }
        if let Some(next_key) = next
            && let Some(next_item) = self.map.get_mut(next_key)
        {
            next_item.prev = prev;
        }
    }

    fn make_hot(&mut self, key: TaskId) {
        let Some(item) = self.map.get(key) else {
            return;
        };

        if item.is_hot {
            return;
        }

        self.unlink::<COLD>(key);
        self.ready(key);
    }

    fn make_cold(&mut self, key: TaskId) {
        let Some(item) = self.map.get(key) else {
            return;
        };

        debug_assert!(item.is_hot);

        self.unlink::<HOT>(key);
        self.link_tail::<COLD>(key);
    }
}

impl<'a> Iterator for Iter<'a> {
    type Item = TaskId;

    fn next(&mut self) -> Option<Self::Item> {
        let curr = self.curr?;
        self.curr = self.queue.next_hot(curr);
        Some(curr)
    }
}
