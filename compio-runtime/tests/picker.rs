#![cfg(compio_unstable)]

use std::{cell::RefCell, rc::Rc};

use compio_runtime::{Picker, Runtime, TaskKey, spawn, yield_now};

/// Picks the task that became ready last.
struct Newest;

impl Picker for Newest {
    fn pick(&mut self, ready: &[TaskKey]) -> TaskKey {
        ready[ready.len() - 1]
    }
}

/// The order of three tasks that yield once.
fn order(rt: &Runtime) -> Vec<(u32, &'static str)> {
    let order = Rc::new(RefCell::new(Vec::new()));
    let log = order.clone();
    rt.block_on(async move {
        let tasks: Vec<_> = (1..=3)
            .map(|task| {
                let log = log.clone();
                spawn(async move {
                    log.borrow_mut().push((task, "before"));
                    yield_now().await;
                    log.borrow_mut().push((task, "after"));
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
    });
    order.take()
}

#[test]
fn picker_orders_the_tasks_but_not_their_yields() {
    let rt = Runtime::new().unwrap();
    let before = |task| (task, "before");
    let after = |task| (task, "after");
    assert_eq!(
        order(&rt),
        [
            before(1),
            before(2),
            before(3),
            after(1),
            after(2),
            after(3)
        ]
    );

    rt.set_picker(Newest);
    // No task runs again before the driver was polled, so before the others
    // have run. They are then ready in the order they yielded: 3, 2, 1.
    assert_eq!(
        order(&rt),
        [
            before(3),
            before(2),
            before(1),
            after(1),
            after(2),
            after(3)
        ]
    );
}
