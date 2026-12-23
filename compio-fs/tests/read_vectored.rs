//! A vectored read uses the whole capacity of each buffer, as a read into one
//! buffer does: `IoBufMut` counts initialized and uninitialized bytes alike,
//! and the read fills each buffer from its start. On every driver.
#![cfg(unix)]

use std::io::Write;

use compio_fs::File;
use compio_io::{AsyncRead, AsyncReadAt};
use compio_runtime::fd::AsyncFd;

/// A buffer that already holds `b"xy"` and has spare capacity after it.
fn partly_filled() -> Vec<u8> {
    let mut buf = Vec::with_capacity(4);
    buf.extend_from_slice(b"xy");
    buf
}

/// Check that a read of `data` filled `bufs`, whose capacities were `caps`, in
/// order and from the start of each, and returned how much it read.
fn check_filled(n: usize, bufs: &[Vec<u8>], caps: &[usize], data: &[u8]) {
    assert_eq!(n, caps.iter().sum::<usize>().min(data.len()));
    let mut at = 0;
    for (buf, &cap) in bufs.iter().zip(caps) {
        let len = cap.min(n - at);
        assert_eq!(&buf[..len], &data[at..at + len]);
        at += len;
    }
    assert_eq!(at, n);
}

#[compio_macros::test]
async fn read_vectored_at_into_a_partly_filled_buffer() {
    let data = b"abcdefgh";
    let mut input = tempfile::NamedTempFile::new().unwrap();
    input.write_all(data).unwrap();
    let file = File::open(input.path()).await.unwrap();

    let bufs = [partly_filled(), Vec::with_capacity(2)];
    let caps = [bufs[0].capacity(), bufs[1].capacity()];
    let (n, bufs) = file.read_vectored_at(bufs, 0).await.unwrap();

    // The read covers the first buffer's capacity, not just its two bytes.
    check_filled(n, &bufs, &caps, data);
}

#[compio_macros::test]
async fn async_fd_read_vectored_on_a_pipe() {
    let data = b"abcd";
    let (rx, mut tx) = std::io::pipe().unwrap();
    tx.write_all(data).unwrap();
    let mut rx = AsyncFd::new(rx).unwrap();

    let bufs = [Vec::with_capacity(2), Vec::with_capacity(2)];
    let caps = [bufs[0].capacity(), bufs[1].capacity()];
    let (n, bufs) = rx.read_vectored(bufs).await.unwrap();

    // Empty buffers with capacity take the data; a read of 0 would mean EOF.
    check_filled(n, &bufs, &caps, data);
}

#[compio_macros::test]
async fn async_fd_read_vectored_into_a_partly_filled_buffer() {
    let data = b"abcdef";
    let (rx, mut tx) = std::io::pipe().unwrap();
    tx.write_all(data).unwrap();
    let mut rx = AsyncFd::new(rx).unwrap();

    let bufs = [partly_filled(), Vec::with_capacity(2)];
    let caps = [bufs[0].capacity(), bufs[1].capacity()];
    let (n, bufs) = rx.read_vectored(bufs).await.unwrap();

    check_filled(n, &bufs, &caps, data);
}
