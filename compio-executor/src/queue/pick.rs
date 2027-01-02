//! How the queue asks a [`Picker`] for the next task.

use std::{
    cell::{Cell, RefCell},
    iter::successors,
};

use crate::{
    Picker, TaskKey,
    queue::{Inner, TaskId, TaskQueue},
};

#[derive(Default)]
pub(super) struct PickerSlot {
    /// Spares a queue without a picker everything but this check.
    is_set: Cell<bool>,
    picker: RefCell<Option<Box<dyn Picker>>>,
}

impl TaskQueue {
    pub fn set_picker(&self, picker: Box<dyn Picker>) {
        let slot = &self.picker;
        // Dropped after the borrow ends.
        let _old = slot
            .picker
            .try_borrow_mut()
            .expect("set_picker was called from Picker::pick")
            .replace(picker);
        slot.is_set.set(true);
    }

    /// Move the task that the picker picks, if there is one, to the front of
    /// the ready list.
    #[inline(always)]
    pub(super) fn pick(&self) {
        if self.picker.is_set.get() {
            self.pick_cold();
        }
    }

    #[cold]
    #[inline(never)]
    fn pick_cold(&self) {
        let mut picker = self.picker.picker.borrow_mut();
        let Some(picker) = &mut *picker else {
            return;
        };
        let ready = unsafe { self.with_inner(|inner| inner.ready()) };
        if ready.is_empty() {
            return;
        }
        // The queue is not borrowed here, in case `pick` wakes a task.
        let key = picker.pick(&ready).into();
        unsafe { self.with_inner(|inner| inner.move_to_front(key)) }
    }
}

impl Inner {
    fn ready(&self) -> Vec<TaskKey> {
        successors(self.head, |&key| self.map[key].next)
            .map(TaskKey::from)
            .collect()
    }

    fn move_to_front(&mut self, key: TaskId) {
        let Some(item) = self.map.get(key).filter(|item| item.is_hot) else {
            panic!("Picker::pick returned a task that is not ready");
        };
        // The first task has nobody before it, and stays where it is.
        let Some(prev) = item.prev else { return };
        let next = item.next;
        self.map[prev].next = next;
        match next {
            Some(next) => self.map[next].prev = Some(prev),
            None => self.tail = Some(prev),
        }

        let old = self.head.replace(key).expect("the list is not empty");
        self.map[old].prev = Some(key);
        let item = &mut self.map[key];
        item.prev = None;
        item.next = Some(old);
    }
}
