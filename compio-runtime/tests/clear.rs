use std::{
    cell::{Cell, RefCell},
    future::pending,
    rc::Rc,
    time::Duration,
};

use compio_runtime::{JoinError, Runtime, spawn, yield_now};

struct CountDrop(Rc<Cell<usize>>);

impl Drop for CountDrop {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

fn poll_once(rt: &Runtime) {
    rt.enter(|| rt.run());
    rt.poll_with(Some(Duration::ZERO));
}

#[test]
fn clear_drops_tasks_that_hold_the_runtime() {
    let rt = Runtime::new().unwrap();
    let drops = Rc::new(Cell::new(0));
    let guard = CountDrop(drops.clone());
    rt.spawn(async move {
        let _guard = guard;
        let _rt = Runtime::current();
        pending::<()>().await;
    })
    .detach();
    poll_once(&rt);

    rt.clear();
    assert_eq!(drops.get(), 1);
    assert_eq!(rt.num_alive_tasks(), 0);
    assert_eq!(
        rt.block_on(async { spawn(async { 42 }).await }).unwrap(),
        42
    );
}

#[test]
fn clear_leaves_nothing_behind() {
    struct SpawnOnDrop {
        left: usize,
        _count: CountDrop,
    }

    impl Drop for SpawnOnDrop {
        fn drop(&mut self) {
            if self.left == 0 {
                return;
            }
            let next = SpawnOnDrop {
                left: self.left - 1,
                _count: CountDrop(self._count.0.clone()),
            };
            spawn(async move {
                let _next = next;
                unreachable!("the runtime was cleared");
            })
            .detach();
        }
    }

    let (cleared, other) = (Runtime::new().unwrap(), Runtime::new().unwrap());
    let drops = Rc::new(Cell::new(0));
    let guard = SpawnOnDrop {
        left: 3,
        _count: CountDrop(drops.clone()),
    };
    let handle = cleared.spawn(async move {
        let _guard = guard;
        pending::<()>().await;
    });
    // Its wake is deferred until the next driver poll.
    cleared
        .spawn(async {
            yield_now().await;
            unreachable!("the runtime was cleared");
        })
        .detach();

    let result = Rc::new(RefCell::new(None));
    let out = result.clone();
    other
        .spawn(async move { *out.borrow_mut() = Some(handle.await) })
        .detach();
    cleared.enter(|| cleared.run());
    poll_once(&other);
    assert!(result.borrow().is_none());

    cleared.clear();
    assert_eq!(drops.get(), 4);
    assert_eq!(cleared.num_alive_tasks(), 0);
    poll_once(&cleared);
    poll_once(&cleared);

    // A task of another runtime waited for the dropped one.
    poll_once(&other);
    assert!(matches!(*result.borrow(), Some(Err(JoinError::Cancelled))));
}

#[test]
fn a_task_cannot_clear_its_own_runtime() {
    let rt = Runtime::new().unwrap();
    let drops = Rc::new(Cell::new(0));
    let guard = CountDrop(drops.clone());
    let task = rt.spawn(async move {
        let _guard = guard;
        Runtime::current().clear();
    });
    let other = rt.spawn(async { 42 });

    // The panic is the task's own, and the runtime is still whole.
    let Err(JoinError::Panicked(panic)) = rt.block_on(task) else {
        panic!("the task did not panic");
    };
    assert_eq!(
        *panic.downcast_ref::<&str>().unwrap(),
        "Runtime::clear was called by a task of the same runtime"
    );
    assert_eq!(drops.get(), 1);
    assert_eq!(rt.block_on(other).unwrap(), 42);
}
