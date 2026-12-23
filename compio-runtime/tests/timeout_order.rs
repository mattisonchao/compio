//! `timeout` polls its future before its deadline, so when both are ready in
//! the same poll the future's result wins, on every thread and in every run.
//! `select!` would draw the order from a counter shared by the process.

use std::time::Duration;

use compio_runtime::{Runtime, time::timeout};

#[test]
fn a_ready_result_beats_a_due_deadline_on_every_thread() {
    for _ in 0..64 {
        let won = std::thread::spawn(|| {
            let rt = Runtime::new().unwrap();
            rt.block_on(async { timeout(Duration::ZERO, std::future::ready(7)).await })
        })
        .join()
        .unwrap();
        assert_eq!(won, Ok(7));
    }
}
