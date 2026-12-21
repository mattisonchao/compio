use std::{
    any::Any,
    future::Future,
    pin::pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

use compio_executor::{Executor, ExecutorConfig, JoinError, PanicHandler};

/// An executor whose unobserved panics are collected by their message.
fn executor() -> (Executor, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let exe = Executor::with_config(ExecutorConfig {
        on_unobserved_panic: Some(PanicHandler::new(move |_, panic: Box<dyn Any + Send>| {
            let msg = panic.downcast_ref::<&str>().copied().unwrap_or("?");
            sink.lock().unwrap().push(msg.to_string());
        })),
        ..ExecutorConfig::default()
    });
    (exe, seen)
}

fn taken(seen: &Mutex<Vec<String>>) -> Vec<String> {
    std::mem::take(&mut seen.lock().unwrap())
}

fn block_on<F: Future>(exe: &Executor, f: F) -> F::Output {
    let cx = &mut Context::from_waker(Waker::noop());
    let mut f = pin!(f);
    loop {
        if let Poll::Ready(res) = f.as_mut().poll(cx) {
            return res;
        }
        exe.tick();
    }
}

#[test]
fn a_detached_panic_is_reported_when_it_happens() {
    let (exe, seen) = executor();
    exe.spawn(async { panic!("lost") }).detach();
    assert!(taken(&seen).is_empty());
    exe.tick();
    assert_eq!(taken(&seen), ["lost"]);
}

#[test]
fn an_awaited_panic_is_not_reported() {
    let (exe, seen) = executor();
    let task = exe.spawn(async { panic!("seen") });
    let res = block_on(&exe, task);
    assert!(matches!(res, Err(JoinError::Panicked(_))));
    drop(exe);
    assert!(taken(&seen).is_empty());
}

#[test]
fn a_cancelled_panic_is_not_reported() {
    let (exe, seen) = executor();
    let task = exe.spawn(async { panic!("seen") });
    exe.tick();
    assert_eq!(block_on(&exe, task.cancel()), None);
    assert!(taken(&seen).is_empty());
}

#[test]
fn a_panic_is_reported_when_its_handle_is_dropped_unread() {
    let (exe, seen) = executor();
    let task = exe.spawn(async { panic!("dropped") });
    exe.tick();
    assert!(task.is_finished());
    // The handle could still return it.
    assert!(taken(&seen).is_empty());
    drop(task);
    assert_eq!(taken(&seen), ["dropped"]);
}

#[test]
fn a_panic_is_reported_when_its_handle_outlives_the_executor() {
    let (exe, seen) = executor();
    let task = exe.spawn(async { panic!("late") });
    exe.tick();
    drop(exe);
    assert!(taken(&seen).is_empty());
    drop(task);
    assert_eq!(taken(&seen), ["late"]);
}

#[test]
fn a_value_dropped_unread_is_not_reported() {
    let (exe, seen) = executor();
    exe.spawn(async { 1 }).detach();
    let task = exe.spawn(async { 2 });
    exe.tick();
    drop(task);
    assert!(taken(&seen).is_empty());
}
