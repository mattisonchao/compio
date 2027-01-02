use std::{fmt::Debug, ptr::NonNull};

use compio_send_wrapper::SendWrapper;
use slotmap::new_key_type;

use crate::{Shared, console::SpawnMeta, task::Task, util::assert_not_impl};

new_key_type! { pub struct TaskId; }

use compio_log::{instrument, trace};
use slotmap::SlotMap;

use crate::UnsafeCell;

/// Owns all live tasks. Only runnable tasks are linked into the FIFO.
pub struct TaskQueue {
    inner: UnsafeCell<Inner>,
}

assert_not_impl!(TaskQueue, Send);
assert_not_impl!(TaskQueue, Sync);

impl Debug for TaskQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        unsafe {
            self.with_inner(|inner| {
                f.debug_struct("TaskQueue")
                    .field("map", &inner.map)
                    .field("head", &inner.head)
                    .field("tail", &inner.tail)
                    .finish()
            })
        }
    }
}

#[derive(Debug)]
struct Inner {
    map: SlotMap<TaskId, Item>,
    head: Option<TaskId>,
    tail: Option<TaskId>,
}

#[derive(Debug)]
struct Item {
    prev: Option<TaskId>,
    next: Option<TaskId>,
    task: Option<Task>,
    is_hot: bool,
}

impl TaskQueue {
    pub fn new(size: usize) -> Self {
        Self {
            inner: UnsafeCell::new(Inner::new(size)),
        }
    }

    /// Clear the map.
    ///
    /// # Safety
    ///
    /// Must only be called by `Executor`.
    pub unsafe fn clear(&self) {
        instrument!(compio_log::Level::DEBUG, "TaskQueue::clear");

        trace!("Clearing");

        loop {
            let tasks: Vec<Task> = unsafe {
                self.with_inner(|inner| {
                    inner.head = None;
                    inner.tail = None;
                    inner.map.drain().filter_map(|(_, i)| i.task).collect()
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

    pub fn has_hot(&self) -> bool {
        unsafe { self.with_inner(|inner| inner.head.is_some()) }
    }

    /// Number of tasks, including those waiting to be woken.
    pub fn len(&self) -> usize {
        unsafe { self.with_inner(|inner| inner.map.len()) }
    }

    /// Unlink before polling so the task can immediately wake itself again.
    pub fn pop_hot(&self) -> Option<(TaskId, Task)> {
        unsafe {
            self.with_inner(|inner| {
                let key = inner.head?;
                let item = &mut inner.map[key];
                debug_assert!(item.is_hot && item.prev.is_none());
                let task = item.task.take().expect("Task has already been taken");
                item.is_hot = false;
                inner.head = item.next.take();
                if let Some(next) = inner.head {
                    inner.map[next].prev = None;
                } else {
                    inner.tail = None;
                }
                Some((key, task))
            })
        }
    }

    pub fn reset(&self, key: TaskId, task: Task) {
        unsafe {
            self.with_inner(|inner| {
                let place = inner.map.get_mut(key).expect("Invalid key");
                debug_assert!(place.task.is_none(), "Task was not taken");
                place.task = Some(task);
            })
        }
    }

    pub fn insert<F: Future + 'static>(
        &self,
        shared: NonNull<Shared>,
        tracker: SendWrapper<()>,
        future: F,
        meta: SpawnMeta,
    ) -> Task {
        unsafe {
            self.with_inner(|inner| {
                let mut ret = None;
                let key = inner.map.insert_with_key(|key| {
                    let [ptr, r] = Task::new::<F, 2>(key, shared, tracker, future, meta);
                    ret = Some(r);
                    Item {
                        prev: None,
                        next: None,
                        task: Some(ptr),
                        is_hot: false,
                    }
                });
                inner.make_hot(key);
                ret.take().expect("Task was not initialized")
            })
        }
    }

    pub fn make_hot(&self, key: TaskId) {
        unsafe { self.with_inner(|inner| inner.make_hot(key)) }
    }

    /// Take a task out of the ready queue. Return whether it was in it.
    pub fn make_cold(&self, key: TaskId) -> bool {
        unsafe { self.with_inner(|inner| inner.make_cold(key)) }
    }

    pub fn remove(&self, key: TaskId) {
        unsafe {
            self.with_inner(|inner| {
                // A task can wake itself even during its final poll.
                inner.make_cold(key);
                let item = inner.map.remove(key);
                debug_assert!(item.is_none_or(|item| item.task.is_none()));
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
    fn new(size: usize) -> Self {
        Self {
            map: SlotMap::with_capacity_and_key(size),
            head: None,
            tail: None,
        }
    }

    fn make_hot(&mut self, key: TaskId) {
        let Some(item) = self.map.get_mut(key) else {
            // A remote wake may arrive after the task has finished.
            return;
        };
        if item.is_hot {
            return;
        }

        item.is_hot = true;
        item.prev = self.tail;
        if let Some(tail) = self.tail {
            self.map[tail].next = Some(key);
        } else {
            self.head = Some(key);
        }
        self.tail = Some(key);
    }

    fn make_cold(&mut self, key: TaskId) -> bool {
        let Some(item) = self.map.get_mut(key) else {
            return false;
        };
        if !item.is_hot {
            return false;
        }

        item.is_hot = false;
        let (prev, next) = (item.prev.take(), item.next.take());
        if let Some(prev) = prev {
            self.map[prev].next = next;
        } else {
            self.head = next;
        }
        if let Some(next) = next {
            self.map[next].prev = prev;
        } else {
            self.tail = prev;
        }
        true
    }
}
