//! An accept that completes after its op was cancelled, and that nobody
//! receives because the driver is dropped, must close the accepted socket.

#![cfg(all(target_os = "linux", not(compio_sim)))]

use std::{
    io::{ErrorKind, Read},
    net::{TcpListener, TcpStream},
    os::fd::{AsFd, BorrowedFd},
    time::Duration,
};

use compio_driver::{AsSocketState, DriverType, Proactor, PushEntry, SharedFd, op::Accept};

struct Listener(TcpListener);

impl AsFd for Listener {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl AsSocketState for Listener {}

fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

fn drop_driver_with_cancelled_accept(driver_type: DriverType) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let listener = SharedFd::new(Listener(listener));

    let before = open_fds();
    let mut driver = Proactor::builder()
        .driver_type(driver_type)
        .build()
        .unwrap();
    let key = match driver.push(Accept::new(listener.clone())) {
        PushEntry::Pending(key) => key,
        PushEntry::Ready(_) => unreachable!("nobody has connected yet"),
    };
    // Submit the accept, then connect. The kernel completes the accept while
    // this thread sleeps, but the driver is not polled again to receive it.
    match driver.poll(Some(Duration::ZERO)) {
        Err(e) if e.kind() == ErrorKind::TimedOut => {}
        res => res.unwrap(),
    }
    let mut client = TcpStream::connect(addr).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(driver.cancel(key).is_none());
    drop(driver);
    drop(listener);

    // The server side of the connection is gone: it was closed, or it was
    // never accepted and went away with the listener.
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let res = loop {
        match client.read(&mut [0; 1]) {
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            res => break res,
        }
    };
    match res {
        Ok(0) => {}
        Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
        res => panic!("the accepted socket is still open: {res:?}"),
    }
    drop(client);
    assert_eq!(open_fds(), before - 1, "an fd leaked");
}

// One test, so that no other test opens fds while it counts them.
#[test]
fn dropped_driver_closes_unreceived_accept() {
    #[cfg(feature = "io-uring")]
    drop_driver_with_cancelled_accept(DriverType::IoUring);
    #[cfg(feature = "polling")]
    drop_driver_with_cancelled_accept(DriverType::Poll);
}
