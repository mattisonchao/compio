//! `connect_now` of a socket the world cannot connect at once, as a stream
//! socket whose handshake takes time.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    io,
    net::SocketAddr,
    os::fd::AsRawFd,
    rc::Rc,
    task::Poll,
    time::Duration,
};

use compio_driver::sim::{self, OpCx, OpId, SimHandle, SimWorld};
use socket2::SockAddr;

/// A world whose handshakes end when `established` is set.
#[derive(Default)]
struct World {
    established: Cell<bool>,
    cancelled: RefCell<Vec<u64>>,
}

impl SimWorld for World {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn cancel(&self, op: OpId) {
        self.cancelled.borrow_mut().push(op.get());
    }

    fn socket(&self, _: &mut OpCx<'_>, _: i32, _: i32, _: i32) -> Poll<io::Result<SimHandle>> {
        Poll::Ready(Ok(SimHandle::new(1)))
    }

    fn connect(&self, _: &mut OpCx<'_>, _: SimHandle, _: &SockAddr) -> Poll<io::Result<()>> {
        if self.established.get() {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
}

#[test]
fn a_connect_that_waits_goes_on_in_the_world() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let fd = sim::new_socket(libc::AF_INET, libc::SOCK_STREAM, 0).unwrap();
    let addr = SockAddr::from("10.0.0.1:80".parse::<SocketAddr>().unwrap());

    let err = sim::connect_now(fd.as_raw_fd(), &addr).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EINPROGRESS));
    // The handshake is not aborted.
    assert!(world.cancelled.borrow().is_empty());

    world.established.set(true);
    sim::connect_now(fd.as_raw_fd(), &addr).unwrap();
    assert!(world.cancelled.borrow().is_empty());
}
