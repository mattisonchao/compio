//! Reading into a large buffer in tiny chunks costs time linear in the bytes
//! read, not in the buffer size times the number of reads.
//!
//! Its own test binary, so that the timing is not disturbed by other tests.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::Cell,
    io,
    rc::Rc,
    task::Poll,
    time::{Duration, Instant},
};

use compio_buf::{BufResult, IntoInner, IoBufExt};
use compio_driver::{
    OpCode, Proactor, PushEntry, SharedFd,
    op::{CreateSocket, Recv, RecvFlags},
    sim::{self, OpCx, RecvMeta, SimHandle, SimWorld},
};
use socket2::Socket;

/// A world whose sockets return one byte per read, counting up.
#[derive(Default)]
struct Trickle {
    next: Cell<u8>,
}

impl SimWorld for Trickle {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn socket(&self, _: &mut OpCx<'_>, _: i32, _: i32, _: i32) -> Poll<io::Result<SimHandle>> {
        Poll::Ready(Ok(SimHandle::new(1)))
    }

    fn recv_msg(
        &self,
        _: &mut OpCx<'_>,
        _: SimHandle,
        bufs: &mut [&mut [u8]],
        _: &mut [u8],
        _: RecvFlags,
    ) -> Poll<io::Result<RecvMeta>> {
        let buf = &mut *bufs[0];
        // The world sees initialized, zeroed memory (spot-checked: a full
        // check would make this test quadratic itself).
        assert_eq!(buf[0], 0);
        assert_eq!(buf[buf.len() - 1], 0);
        buf[0] = self.next.get();
        self.next.set(self.next.get().wrapping_add(1));
        Poll::Ready(Ok(RecvMeta::new(1)))
    }
}

fn run<T: OpCode + 'static>(p: &mut Proactor, op: T) -> BufResult<usize, T> {
    let PushEntry::Pending(mut key) = p.push(op) else {
        panic!("op completed inside push");
    };
    loop {
        p.poll(Some(Duration::ZERO)).unwrap();
        match p.pop(key) {
            PushEntry::Ready(res) => return res,
            PushEntry::Pending(k) => key = k,
        }
    }
}

#[test]
fn tiny_reads_into_a_large_buffer_are_linear() {
    const CAPACITY: usize = 16 << 20;
    const READS: usize = 4096;

    let _guard = sim::install(Rc::new(Trickle::default())).unwrap();
    let mut p = Proactor::new().unwrap();
    let BufResult(res, op) = run(
        &mut p,
        CreateSocket::new(libc::AF_INET, libc::SOCK_STREAM, 0),
    );
    res.unwrap();
    let fd = SharedFd::new(Socket::from(op.into_inner()));

    let start = Instant::now();
    let mut buf = Vec::<u8>::with_capacity(CAPACITY);
    for i in 0..READS {
        // Like `read_exact`: each read targets the rest of the buffer.
        let op = Recv::new(fd.clone(), buf.slice(i..), RecvFlags::empty());
        let BufResult(res, op) = run(&mut p, op);
        assert_eq!(res.unwrap(), 1);
        buf = op.into_inner().into_inner();
        // SAFETY: the read filled byte `i`.
        unsafe { buf.set_len(i + 1) };
    }
    let elapsed = start.elapsed();

    assert!(buf.iter().enumerate().all(|(i, b)| *b == i as u8));
    // Zeroing the rest of the buffer on every read would touch 64 GiB here.
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}
