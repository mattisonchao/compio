//! `Runtime::first_timer_deadline`: the deadline that `current_timeout`
//! measures from now and `needs_poll_at` finds due, for a simulator that
//! keeps its runtimes' deadlines in a heap.
#![cfg(all(compio_sim, target_os = "linux", feature = "time"))]

use std::{io, rc::Rc, time::Duration};

use compio_driver::sim::{SimContext, SimWorld};
use compio_runtime::Runtime;

struct Idle;

impl SimWorld for Idle {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_first_deadline_is_the_one_that_comes_due() {
    // Closes reported, as a simulator has them: the driver then needs no
    // poll of its own once it has reaped.
    let context = SimContext::new(Rc::new(Idle)).unwrap();
    context.closes_are_reported();
    let _guard = context.enter();
    let rt = Runtime::new().unwrap();
    assert_eq!(rt.first_timer_deadline(), None);
    assert_eq!(rt.current_timeout(), None);

    let late = rt.spawn(compio_runtime::time::sleep(Duration::from_secs(7)));
    let early = rt.spawn(compio_runtime::time::sleep(Duration::from_secs(5)));
    rt.enter(|| rt.run());
    let deadline = rt.first_timer_deadline().expect("two timers");
    let timeout = rt.current_timeout().expect("two timers");
    assert!(timeout <= Duration::from_secs(5) && timeout > Duration::from_secs(4));

    rt.poll_with(Some(Duration::ZERO));
    assert!(
        !rt.needs_poll_at(deadline - Duration::from_nanos(1)),
        "not due before"
    );
    assert!(rt.needs_poll_at(deadline), "due at the deadline");
    drop((late, early));
}
