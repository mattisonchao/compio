//! What a task that burns CPU and yields costs the others on its runtime.
//!
//! `tick-bench <scenario> <version> <seconds>` runs one scenario in a process
//! of its own and prints `<scenario> <version> <metric> <value>` lines. The
//! version `rule` needs the binary that is built against the changed executor.

use std::{
    cell::{Cell, RefCell},
    fs,
    future::{Future, poll_fn},
    hint::spin_loop,
    io::{Read, Write},
    net::{Shutdown, SocketAddr, TcpStream as StdStream},
    pin::pin,
    rc::Rc,
    sync::mpsc,
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use compio::{
    BufResult,
    driver::ProactorBuilder,
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWriteAtExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::{self, Runtime},
    time::sleep,
};

const US: Duration = Duration::from_micros(1);
const MS: Duration = Duration::from_millis(1);
/// Requests of the first half second don't count.
const WARMUP: Duration = Duration::from_millis(500);

/// How the job yields.
#[derive(Clone, Copy, PartialEq)]
enum Give {
    /// It wakes itself.
    Wake,
    /// With compio's `yield_now`.
    Compio,
}

async fn give_way(give: Give) {
    if give == Give::Compio {
        return runtime::yield_now().await;
    }
    let mut yielded = false;
    poll_fn(|cx| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await
}

fn burn(piece: Duration) {
    if !piece.is_zero() {
        let start = Instant::now();
        while start.elapsed() < piece {
            spin_loop();
        }
    }
}

/// Counts the looks at the driver, and the pieces between two of them.
#[derive(Default)]
struct Counts {
    looks: Cell<u64>,
    pieces: Cell<u64>,
    /// The look before the last piece, and the pieces since.
    last_look: Cell<u64>,
    run: Cell<u64>,
    runs: Cell<u64>,
    max_run: Cell<u64>,
    /// The pieces before the first look of each burst.
    first_runs: RefCell<Vec<u64>>,
    in_first: Cell<bool>,
}

impl Counts {
    fn piece(&self, piece: Duration) {
        burn(piece);
        self.pieces.set(self.pieces.get() + 1);
        if self.run.get() > 0 && self.last_look.get() == self.looks.get() {
            self.run.set(self.run.get() + 1);
        } else {
            self.end_run();
            self.last_look.set(self.looks.get());
            self.run.set(1);
            self.runs.set(self.runs.get() + 1);
        }
        self.max_run.set(self.max_run.get().max(self.run.get()));
    }

    fn end_run(&self) {
        if self.run.get() > 0 && self.in_first.replace(false) {
            self.first_runs.borrow_mut().push(self.run.get());
        }
        self.run.set(0);
    }

    fn start_burst(&self) {
        self.end_run();
        self.in_first.set(true);
    }
}

struct Bench {
    scenario: String,
    version: String,
    give: Give,
    time: Duration,
}

impl Bench {
    fn say(&self, metric: &str, value: impl std::fmt::Display) {
        println!("{} {} {metric} {value}", self.scenario, self.version);
    }

    fn runtime(&self) -> Runtime {
        let mut builder = Runtime::builder();
        builder.with_proactor(ProactorBuilder::new());
        match self.version.as_str() {
            "interval-250us" => drop(builder.tick_interval(250 * US)),
            "interval-1ms" => drop(builder.tick_interval(MS)),
            _ => {}
        }
        let runtime = builder.build().expect("a runtime");
        assert!(runtime.driver_type().is_iouring(), "not on io_uring");
        runtime
    }

    /// `Runtime::block_on`, with a count of the looks at the driver.
    fn drive<F: Future>(&self, counts: &Counts, future: F) -> F::Output {
        let runtime = self.runtime();
        let start = (Instant::now(), cpu());
        let output = runtime.enter(|| {
            let waker = runtime.waker();
            let mut context = Context::from_waker(&waker);
            let mut future = pin!(future);
            loop {
                if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                    return output;
                }
                if runtime.run() {
                    runtime.poll_with(Some(Duration::ZERO));
                } else {
                    runtime.poll();
                }
                counts.looks.set(counts.looks.get() + 1);
            }
        });
        let (elapsed, used) = (start.0.elapsed(), cpu() - start.1);
        self.say("cpu_share", used.as_secs_f64() / elapsed.as_secs_f64());
        self.say(
            "looks_per_s",
            counts.looks.get() as f64 / elapsed.as_secs_f64(),
        );
        if counts.pieces.get() > 0 {
            counts.end_run();
            self.say(
                "pieces_per_s",
                counts.pieces.get() as f64 / elapsed.as_secs_f64(),
            );
            self.say(
                "pieces_per_look_mean",
                counts.pieces.get() as f64 / counts.runs.get() as f64,
            );
            self.say("pieces_per_look_max", counts.max_run.get());
            self.say(
                "cpu_ns_per_piece",
                used.as_nanos() as f64 / counts.pieces.get() as f64,
            );
        }
        // Tasks and operations are still going on, and nothing needs them
        std::mem::forget(runtime);
        output
    }

    fn latencies(&self, mut all: Vec<Duration>) {
        all.sort();
        let n = all.len();
        self.say("samples", n);
        if n == 0 {
            return;
        }
        let at = |p: f64| all[((n as f64 * p) as usize).min(n - 1)].as_secs_f64() * 1e3;
        self.say("p50_ms", at(0.5));
        // A percentile needs 10 samples above it
        for (name, p) in [("p99_ms", 0.99), ("p99.9_ms", 0.999)] {
            if n as f64 * (1.0 - p) >= 9.0 {
                self.say(name, at(p));
            }
        }
        self.say("max_ms", all[n - 1].as_secs_f64() * 1e3);
    }

    /// A job beside requests: `job` starts it, in the runtime.
    fn beside(&self, requests: Requests, job: impl FnOnce(Rc<Counts>) + Send + 'static) {
        let (address, client) = mpsc::channel();
        let time = self.time;
        let client = thread::spawn(move || {
            let address = client.recv().expect("an address");
            match requests {
                Requests::Echo => echo_client(address, time),
                Requests::File => file_clients(address, time),
            }
        });
        let counts = Rc::new(Counts::default());
        let connections = match requests {
            Requests::Echo => 1,
            Requests::File => FILE_CLIENTS,
        };
        self.drive(&counts, async {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            address
                .send(listener.local_addr().expect("address"))
                .expect("client");
            let mut handlers = Vec::new();
            for i in 0..connections {
                let (stream, _) = listener.accept().await.expect("accept");
                stream.set_nodelay(true).expect("nodelay");
                handlers.push(match requests {
                    Requests::Echo => runtime::spawn(echo(stream)),
                    Requests::File => runtime::spawn(file(stream, i)),
                });
            }
            job(counts.clone());
            for handler in handlers {
                handler.await.expect("a handler");
            }
        });
        let first = counts.first_runs.borrow();
        if !first.is_empty() {
            let mut first = first.clone();
            first.sort();
            self.say("bursts", first.len());
            self.say("pieces_before_first_look_median", first[first.len() / 2]);
            self.say("pieces_before_first_look_max", first[first.len() - 1]);
        }
        self.latencies(client.join().expect("the client"));
    }
}

#[derive(Clone, Copy)]
enum Requests {
    Echo,
    File,
}

/// The CPU time of this thread. The kernel's own workers don't count.
fn cpu() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `t` is valid for the write
    let result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    assert_eq!(result, 0);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

async fn echo(mut stream: TcpStream) {
    let mut buf = Vec::with_capacity(64 * 1024);
    loop {
        let BufResult(read, filled) = stream.read(buf).await;
        if read.expect("read") == 0 {
            return;
        }
        let BufResult(written, mut filled) = stream.write_all(filled).await;
        written.expect("write");
        filled.clear();
        buf = filled;
    }
}

const MESSAGE: usize = 16;

/// Sends messages at random times, 1,000 a second on average, whether or not
/// the earlier ones have been answered, so that a stall counts for each request
/// that comes in it.
fn echo_client(address: SocketAddr, time: Duration) -> Vec<Duration> {
    let stream = StdStream::connect(address).expect("connect");
    stream.set_nodelay(true).expect("nodelay");
    let mut receiving = stream.try_clone().expect("clone");
    let start = Instant::now();
    let receiver = thread::spawn(move || {
        let mut all = Vec::new();
        let mut message = [0; MESSAGE];
        while receiving.read_exact(&mut message).is_ok() {
            let sent = Duration::from_nanos(u64::from_le_bytes(
                message[..8].try_into().expect("8 bytes"),
            ));
            if sent >= WARMUP {
                all.push(start.elapsed() - sent);
            }
        }
        all
    });
    let mut random = 0x9e37_79b9_7f4a_7c15_u64;
    let mut stream = stream;
    while start.elapsed() < time + WARMUP {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        let uniform = ((random >> 11) as f64 + 1.0) / (1u64 << 53) as f64;
        thread::sleep(MS.mul_f64(-uniform.ln()));
        let mut message = [0; MESSAGE];
        message[..8].copy_from_slice(&(start.elapsed().as_nanos() as u64).to_le_bytes());
        stream.write_all(&message).expect("send");
    }
    stream.shutdown(Shutdown::Write).expect("shutdown");
    receiver.join().expect("the receiver")
}

const FILE_CLIENTS: usize = 4;

/// Writes 4 KiB and makes it durable for each message, then answers.
async fn file(mut stream: TcpStream, i: usize) {
    let mut file = File::create(format!("tick-bench-{i}.dat"))
        .await
        .expect("create");
    let mut data = vec![7u8; 4096];
    loop {
        let BufResult(read, message) = stream.read_exact(vec![0u8; MESSAGE]).await;
        if read.is_err() {
            return;
        }
        let BufResult(written, back) = file.write_all_at(data, 0).await;
        written.expect("write to the file");
        data = back;
        file.sync_data().await.expect("sync");
        stream.write_all(message).await.0.expect("answer");
    }
}

/// 4 clients, each with one request at a time.
fn file_clients(address: SocketAddr, time: Duration) -> Vec<Duration> {
    let clients: Vec<_> = (0..FILE_CLIENTS)
        .map(|_| {
            let mut stream = StdStream::connect(address).expect("connect");
            stream.set_nodelay(true).expect("nodelay");
            thread::spawn(move || {
                let start = Instant::now();
                let mut all = Vec::new();
                let mut message = [1; MESSAGE];
                while start.elapsed() < time + WARMUP {
                    let sent = Instant::now();
                    stream.write_all(&message).expect("send");
                    stream.read_exact(&mut message).expect("answer");
                    if sent - start >= WARMUP {
                        all.push(sent.elapsed());
                    }
                }
                all
            })
        })
        .collect();
    clients
        .into_iter()
        .flat_map(|c| c.join().expect("a client"))
        .collect()
}

/// A job that never ends.
fn steady(give: Give, piece: Duration) -> impl FnOnce(Rc<Counts>) + Send {
    move |counts| {
        runtime::spawn(async move {
            loop {
                counts.piece(piece);
                give_way(give).await;
            }
        })
        .detach()
    }
}

/// A job of `pieces` pieces, again and again. Before each, 50 ms of quiet and
/// then 2,000 light tasks, which let an adaptive poll limit grow.
fn bursts(give: Give, piece: Duration, pieces: u32) -> impl FnOnce(Rc<Counts>) + Send {
    move |counts| {
        runtime::spawn(async move {
            loop {
                sleep(50 * MS).await;
                let light: Vec<_> = (0..2000).map(|_| runtime::spawn(async {})).collect();
                for task in light {
                    task.await.expect("a light task");
                }
                counts.start_burst();
                for _ in 0..pieces {
                    counts.piece(piece);
                    give_way(give).await;
                }
            }
        })
        .detach()
    }
}

/// 16 tasks, of which 4 are always ready. Each one works for one piece, wakes
/// another one, and waits until it is woken itself: nobody yields.
fn ring(piece: Duration) -> impl FnOnce(Rc<Counts>) + Send {
    const TASKS: usize = 16;
    const READY: usize = 4;
    move |counts| {
        let turns: Rc<Vec<(Cell<bool>, RefCell<Option<Waker>>)>> = Rc::new(
            (0..TASKS)
                .map(|i| (Cell::new(i < READY), RefCell::new(None)))
                .collect(),
        );
        for i in 0..TASKS {
            let (turns, counts) = (turns.clone(), counts.clone());
            runtime::spawn(async move {
                loop {
                    poll_fn(|cx| {
                        if turns[i].0.replace(false) {
                            return Poll::Ready(());
                        }
                        *turns[i].1.borrow_mut() = Some(cx.waker().clone());
                        Poll::Pending
                    })
                    .await;
                    counts.piece(piece);
                    let next = &turns[(i + READY) % TASKS];
                    next.0.set(true);
                    let waker = next.1.borrow_mut().take();
                    if let Some(waker) = waker {
                        waker.wake();
                    }
                }
            })
            .detach();
        }
    }
}

/// 64 connections inside one runtime, both ends of each, one message of 64
/// bytes at a time. No job.
fn messages(bench: &Bench) {
    let counts = Counts::default();
    let count = Rc::new(Cell::new(0u64));
    let time = bench.time;
    let start = cpu();
    bench.drive(&counts, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        for _ in 0..64 {
            let mut near = TcpStream::connect(address).await.expect("connect");
            let (far, _) = listener.accept().await.expect("accept");
            near.set_nodelay(true).expect("nodelay");
            far.set_nodelay(true).expect("nodelay");
            runtime::spawn(echo(far)).detach();
            let count = count.clone();
            runtime::spawn(async move {
                let mut buf = vec![7u8; 64];
                loop {
                    let BufResult(sent, back) = near.write_all(buf).await;
                    sent.expect("send");
                    let BufResult(read, back) = near.read_exact(back).await;
                    read.expect("answer");
                    buf = back;
                    count.set(count.get() + 1);
                }
            })
            .detach();
        }
        sleep(time).await;
    });
    bench.say("roundtrips_per_s", count.get() as f64 / time.as_secs_f64());
    bench.say(
        "cpu_us_per_roundtrip",
        (cpu() - start).as_secs_f64() * 1e6 / count.get() as f64,
    );
}

/// `jobs` jobs and nothing else.
fn alone(bench: &Bench, jobs: usize, piece: Duration) {
    let counts = Rc::new(Counts::default());
    bench.drive(&counts, async {
        for _ in 0..jobs {
            steady(bench.give, piece)(counts.clone());
        }
        sleep(bench.time).await;
    });
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, scenario, version, seconds] = args.as_slice() else {
        panic!("tick-bench <scenario> <version> <seconds>");
    };
    let give = if version == "yield_now" {
        Give::Compio
    } else {
        Give::Wake
    };
    let bench = Bench {
        scenario: scenario.clone(),
        version: version.clone(),
        give,
        time: Duration::from_secs_f64(seconds.parse().expect("seconds")),
    };
    match scenario.as_str() {
        "echo-200us" => bench.beside(Requests::Echo, steady(give, 200 * US)),
        "echo-5ms" => bench.beside(Requests::Echo, steady(give, 5 * MS)),
        "file-200us" => bench.beside(Requests::File, steady(give, 200 * US)),
        "file-5ms" => bench.beside(Requests::File, steady(give, 5 * MS)),
        "burst-200us" => bench.beside(Requests::Echo, bursts(give, 200 * US, 200)),
        "burst-5ms" => bench.beside(Requests::Echo, bursts(give, 5 * MS, 20)),
        "many-200us" => bench.beside(Requests::Echo, ring(200 * US)),
        "many-1ms" => bench.beside(Requests::Echo, ring(MS)),
        "messages" => messages(&bench),
        "empty-1" => alone(&bench, 1, Duration::ZERO),
        "empty-32" => alone(&bench, 32, Duration::ZERO),
        "work-10us" => alone(&bench, 1, 10 * US),
        _ => panic!("unknown scenario {scenario}"),
    }
    for i in 0..FILE_CLIENTS {
        let _ = fs::remove_file(format!("tick-bench-{i}.dat"));
    }
    // Without the destructors of what still runs
    std::process::exit(0);
}
