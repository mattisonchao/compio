use std::{future::poll_fn, hint::black_box, task::Poll};

use compio_executor::Executor;

#[cfg(with_picker)]
struct First;
#[cfg(with_picker)]
impl compio_executor::Picker for First {
    fn pick(&mut self, ready: &[compio_executor::TaskKey]) -> compio_executor::TaskKey {
        ready[0]
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let n: u64 = args[2].parse().unwrap();
    let exe = Executor::new();
    #[cfg(with_picker)]
    if args.len() > 3 {
        exe.set_picker(First);
    }
    match args[1].as_str() {
        "wake" => {
            let mut left = black_box(n);
            exe.spawn(poll_fn(move |cx| {
                if left == 0 {
                    return Poll::Ready(());
                }
                left -= 1;
                cx.waker().wake_by_ref();
                Poll::Pending
            }))
            .detach();
            while exe.tick() {}
        }
        "spawn" => {
            for i in 0..n {
                exe.spawn(async move { black_box(i) }).detach();
                exe.tick();
            }
        }
        // Many ready tasks at once, as in the schedule benchmark.
        "batch" => {
            for _ in 0..n / 1000 {
                for i in 0..1000 {
                    exe.spawn(async move { black_box(i) }).detach();
                }
                while exe.tick() {}
            }
        }
        _ => unreachable!(),
    }
}
