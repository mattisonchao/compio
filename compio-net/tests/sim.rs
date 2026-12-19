//! The sync calls of compio-net under `--cfg compio_sim`: addresses, socket
//! options and DNS go to the simulation world.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    net::SocketAddr,
    rc::Rc,
    task::Poll,
    time::Duration,
};

use compio_driver::sim::{self, OpCx, SimHandle, SimWorld};
use compio_net::{TcpStream, UdpSocket};
use compio_runtime::Runtime;
use socket2::SockAddr;

#[derive(Default)]
struct World {
    next: Cell<u64>,
    local: RefCell<HashMap<SimHandle, SockAddr>>,
    peer: RefCell<HashMap<SimHandle, SockAddr>>,
    options: RefCell<HashMap<(SimHandle, i32, i32), Vec<u8>>>,
    resolved: RefCell<Vec<(String, u16)>>,
    closed: RefCell<Vec<SimHandle>>,
}

impl SimWorld for World {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn close(&self, h: SimHandle) {
        self.closed.borrow_mut().push(h);
    }

    fn socket(&self, _: &mut OpCx<'_>, _: i32, _: i32, _: i32) -> Poll<io::Result<SimHandle>> {
        self.next.set(self.next.get() + 1);
        Poll::Ready(Ok(SimHandle::new(self.next.get())))
    }

    fn bind(&self, _: &mut OpCx<'_>, h: SimHandle, addr: &SockAddr) -> Poll<io::Result<()>> {
        self.local.borrow_mut().insert(h, addr.clone());
        Poll::Ready(Ok(()))
    }

    fn connect(&self, _: &mut OpCx<'_>, h: SimHandle, addr: &SockAddr) -> Poll<io::Result<()>> {
        self.peer.borrow_mut().insert(h, addr.clone());
        Poll::Ready(Ok(()))
    }

    fn local_addr(&self, h: SimHandle) -> io::Result<SockAddr> {
        self.local
            .borrow()
            .get(&h)
            .cloned()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))
    }

    fn peer_addr(&self, h: SimHandle) -> io::Result<SockAddr> {
        self.peer
            .borrow()
            .get(&h)
            .cloned()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOTCONN))
    }

    fn getsockopt(&self, h: SimHandle, level: i32, name: i32, buf: &mut [u8]) -> io::Result<usize> {
        let options = self.options.borrow();
        let value = options
            .get(&(h, level, name))
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOPROTOOPT))?;
        let n = value.len().min(buf.len());
        buf[..n].copy_from_slice(&value[..n]);
        Ok(n)
    }

    fn setsockopt(&self, h: SimHandle, level: i32, name: i32, value: &[u8]) -> io::Result<()> {
        self.options
            .borrow_mut()
            .insert((h, level, name), value.to_vec());
        Ok(())
    }

    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        self.resolved.borrow_mut().push((host.to_string(), port));
        match host {
            "db.sim" => Ok(vec![SocketAddr::from(([10, 0, 0, 2], port))]),
            _ => Err(io::ErrorKind::NotFound.into()),
        }
    }
}

fn run<F: Future>(f: impl FnOnce(Rc<World>) -> F) -> F::Output {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    let rt = Runtime::new().unwrap();
    rt.block_on(f(world))
}

#[test]
fn udp_addresses_and_connect() {
    run(async |_| {
        let socket = UdpSocket::bind("10.0.0.1:5000").await.unwrap();
        assert_eq!(
            socket.local_addr().unwrap(),
            "10.0.0.1:5000".parse().unwrap()
        );
        assert!(socket.peer_addr().is_err());
        socket.connect("10.0.0.2:6000").await.unwrap();
        assert_eq!(
            socket.peer_addr().unwrap(),
            "10.0.0.2:6000".parse().unwrap()
        );
    });
}

#[test]
fn tcp_options_are_raw_triples() {
    run(async |world| {
        let stream = TcpStream::connect("10.0.0.2:80").await.unwrap();
        let h = SimHandle::new(1);

        stream.set_nodelay(true).unwrap();
        assert_eq!(
            world.options.borrow()[&(h, libc::IPPROTO_TCP, libc::TCP_NODELAY)],
            1i32.to_ne_bytes()
        );
        assert!(stream.nodelay().unwrap());

        stream.set_ttl_v4(42).unwrap();
        assert_eq!(stream.ttl_v4().unwrap(), 42);

        // Never set and not modelled: the world's error comes back.
        let err = stream.linger().unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOPROTOOPT));
        stream.set_zero_linger().unwrap();
        assert_eq!(stream.linger().unwrap(), Some(Duration::ZERO));

        assert_eq!(stream.peer_addr().unwrap(), "10.0.0.2:80".parse().unwrap());
    });
}

#[test]
fn dns_goes_to_the_world() {
    run(async |world| {
        let stream = TcpStream::connect("db.sim:7000").await.unwrap();
        assert_eq!(
            stream.peer_addr().unwrap(),
            "10.0.0.2:7000".parse().unwrap()
        );
        assert_eq!(*world.resolved.borrow(), vec![("db.sim".to_string(), 7000)]);
        // IP literals are not resolved.
        TcpStream::connect("10.0.0.3:1").await.unwrap();
        assert_eq!(world.resolved.borrow().len(), 1);
        let err = TcpStream::connect("nowhere.sim:1").await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    });
}

#[test]
fn dropped_stream_is_closed() {
    run(async |world| {
        let stream = TcpStream::connect("10.0.0.2:80").await.unwrap();
        drop(stream);
        // The driver reports the drop on its next poll.
        compio_runtime::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(*world.closed.borrow(), vec![SimHandle::new(1)]);
    });
}
