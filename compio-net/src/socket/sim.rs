//! Socket calls that do not go through the driver, answered by the
//! [`SimWorld`](compio_driver::sim::SimWorld) when built with
//! `--cfg compio_sim`.
//!
//! [`SimSocket`] offers the part of the `socket2::Socket` API that this crate
//! uses. Every option becomes the raw `(level, name, value)` triple that
//! `getsockopt(2)`/`setsockopt(2)` would get.

use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr},
    os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd},
    time::Duration,
};

use compio_driver::sim;
use socket2::{SockAddr, Socket as Socket2, Type};

/// A simulated socket: the placeholder fd, with socket2's query and option
/// methods answered by the world.
#[derive(Debug)]
pub struct SimSocket(pub(super) Socket2);

fn get_raw(fd: RawFd, level: i32, name: i32, buf: &mut [u8]) -> io::Result<usize> {
    let h = sim::handle_of(fd)?;
    sim::with_world(|w| w.getsockopt(h, level, name, buf))
}

pub(crate) fn set_raw(fd: RawFd, level: i32, name: i32, value: &[u8]) -> io::Result<()> {
    let h = sim::handle_of(fd)?;
    sim::with_world(|w| w.setsockopt(h, level, name, value))
}

pub(crate) fn get_into(fd: RawFd, level: i32, name: i32, buf: &mut [u8]) -> io::Result<()> {
    let n = get_raw(fd, level, name, buf)?;
    if n == buf.len() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "socket option has an unexpected length",
        ))
    }
}

impl SimSocket {
    fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    fn get_int(&self, level: i32, name: i32) -> io::Result<libc::c_int> {
        let mut buf = [0; size_of::<libc::c_int>()];
        get_into(self.fd(), level, name, &mut buf)?;
        Ok(libc::c_int::from_ne_bytes(buf))
    }

    fn set_int(&self, level: i32, name: i32, value: libc::c_int) -> io::Result<()> {
        set_raw(self.fd(), level, name, &value.to_ne_bytes())
    }

    fn get_bool(&self, level: i32, name: i32) -> io::Result<bool> {
        self.get_int(level, name).map(|v| v != 0)
    }

    fn set_bool(&self, level: i32, name: i32, value: bool) -> io::Result<()> {
        self.set_int(level, name, value as libc::c_int)
    }

    fn get_u32(&self, level: i32, name: i32) -> io::Result<u32> {
        self.get_int(level, name).map(|v| v as u32)
    }

    fn set_u32(&self, level: i32, name: i32, value: u32) -> io::Result<()> {
        self.set_int(level, name, value as libc::c_int)
    }

    /// See [`Socket2::local_addr`].
    pub fn local_addr(&self) -> io::Result<SockAddr> {
        let h = sim::handle_of(self.fd())?;
        sim::with_world(|w| w.local_addr(h))
    }

    /// See [`Socket2::peer_addr`].
    pub fn peer_addr(&self) -> io::Result<SockAddr> {
        let h = sim::handle_of(self.fd())?;
        sim::with_world(|w| w.peer_addr(h))
    }

    /// See [`Socket2::connect`]. A connect the world cannot finish at once, as
    /// for a stream socket, fails with `EINPROGRESS` and goes on in the world.
    pub fn connect(&self, addr: &SockAddr) -> io::Result<()> {
        sim::connect_now(self.fd(), addr)
    }

    /// See [`Socket2::type`].
    pub fn r#type(&self) -> io::Result<Type> {
        self.get_int(libc::SOL_SOCKET, libc::SO_TYPE)
            .map(Type::from)
    }

    /// See [`Socket2::protocol`].
    pub fn protocol(&self) -> io::Result<Option<socket2::Protocol>> {
        self.get_int(libc::SOL_SOCKET, libc::SO_PROTOCOL)
            .map(|p| (p != 0).then(|| socket2::Protocol::from(p)))
    }

    /// See [`Socket2::take_error`].
    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        self.get_int(libc::SOL_SOCKET, libc::SO_ERROR)
            .map(|e| (e != 0).then(|| io::Error::from_raw_os_error(e)))
    }

    /// The placeholder is not a kernel socket; there is nothing to change.
    pub fn set_nonblocking(&self, _: bool) -> io::Result<()> {
        Ok(())
    }

    /// See [`Socket2::tcp_nodelay`].
    pub fn tcp_nodelay(&self) -> io::Result<bool> {
        self.get_bool(libc::IPPROTO_TCP, libc::TCP_NODELAY)
    }

    /// See [`Socket2::set_tcp_nodelay`].
    pub fn set_tcp_nodelay(&self, on: bool) -> io::Result<()> {
        self.set_bool(libc::IPPROTO_TCP, libc::TCP_NODELAY, on)
    }

    /// See [`Socket2::tcp_quickack`].
    pub fn tcp_quickack(&self) -> io::Result<bool> {
        self.get_bool(libc::IPPROTO_TCP, libc::TCP_QUICKACK)
    }

    /// See [`Socket2::set_tcp_quickack`].
    pub fn set_tcp_quickack(&self, on: bool) -> io::Result<()> {
        self.set_bool(libc::IPPROTO_TCP, libc::TCP_QUICKACK, on)
    }

    /// See [`Socket2::keepalive`].
    pub fn keepalive(&self) -> io::Result<bool> {
        self.get_bool(libc::SOL_SOCKET, libc::SO_KEEPALIVE)
    }

    /// See [`Socket2::set_keepalive`].
    pub fn set_keepalive(&self, on: bool) -> io::Result<()> {
        self.set_bool(libc::SOL_SOCKET, libc::SO_KEEPALIVE, on)
    }

    /// See [`Socket2::reuse_address`].
    pub fn reuse_address(&self) -> io::Result<bool> {
        self.get_bool(libc::SOL_SOCKET, libc::SO_REUSEADDR)
    }

    /// See [`Socket2::set_reuse_address`].
    pub fn set_reuse_address(&self, on: bool) -> io::Result<()> {
        self.set_bool(libc::SOL_SOCKET, libc::SO_REUSEADDR, on)
    }

    /// See [`Socket2::reuse_port`].
    pub fn reuse_port(&self) -> io::Result<bool> {
        self.get_bool(libc::SOL_SOCKET, libc::SO_REUSEPORT)
    }

    /// See [`Socket2::set_reuse_port`].
    pub fn set_reuse_port(&self, on: bool) -> io::Result<()> {
        self.set_bool(libc::SOL_SOCKET, libc::SO_REUSEPORT, on)
    }

    /// See [`Socket2::broadcast`].
    pub fn broadcast(&self) -> io::Result<bool> {
        self.get_bool(libc::SOL_SOCKET, libc::SO_BROADCAST)
    }

    /// See [`Socket2::set_broadcast`].
    pub fn set_broadcast(&self, on: bool) -> io::Result<()> {
        self.set_bool(libc::SOL_SOCKET, libc::SO_BROADCAST, on)
    }

    /// See [`Socket2::send_buffer_size`].
    pub fn send_buffer_size(&self) -> io::Result<usize> {
        self.get_u32(libc::SOL_SOCKET, libc::SO_SNDBUF)
            .map(|n| n as usize)
    }

    /// See [`Socket2::set_send_buffer_size`].
    pub fn set_send_buffer_size(&self, size: usize) -> io::Result<()> {
        self.set_u32(libc::SOL_SOCKET, libc::SO_SNDBUF, size as u32)
    }

    /// See [`Socket2::recv_buffer_size`].
    pub fn recv_buffer_size(&self) -> io::Result<usize> {
        self.get_u32(libc::SOL_SOCKET, libc::SO_RCVBUF)
            .map(|n| n as usize)
    }

    /// See [`Socket2::set_recv_buffer_size`].
    pub fn set_recv_buffer_size(&self, size: usize) -> io::Result<()> {
        self.set_u32(libc::SOL_SOCKET, libc::SO_RCVBUF, size as u32)
    }

    /// See [`Socket2::linger`].
    pub fn linger(&self) -> io::Result<Option<Duration>> {
        let mut buf = [0; 2 * size_of::<libc::c_int>()];
        get_into(self.fd(), libc::SOL_SOCKET, libc::SO_LINGER, &mut buf)?;
        let (onoff, secs) = buf.split_at(size_of::<libc::c_int>());
        let onoff = libc::c_int::from_ne_bytes(onoff.try_into().unwrap());
        let secs = libc::c_int::from_ne_bytes(secs.try_into().unwrap());
        Ok((onoff != 0).then(|| Duration::from_secs(secs as u64)))
    }

    /// See [`Socket2::set_linger`].
    pub fn set_linger(&self, linger: Option<Duration>) -> io::Result<()> {
        let onoff = linger.is_some() as libc::c_int;
        let secs = linger.map_or(0, |d| d.as_secs() as libc::c_int);
        let mut buf = [0; 2 * size_of::<libc::c_int>()];
        buf[..size_of::<libc::c_int>()].copy_from_slice(&onoff.to_ne_bytes());
        buf[size_of::<libc::c_int>()..].copy_from_slice(&secs.to_ne_bytes());
        set_raw(self.fd(), libc::SOL_SOCKET, libc::SO_LINGER, &buf)
    }

    /// See [`Socket2::ttl_v4`].
    pub fn ttl_v4(&self) -> io::Result<u32> {
        self.get_u32(libc::IPPROTO_IP, libc::IP_TTL)
    }

    /// See [`Socket2::set_ttl_v4`].
    pub fn set_ttl_v4(&self, ttl: u32) -> io::Result<()> {
        self.set_u32(libc::IPPROTO_IP, libc::IP_TTL, ttl)
    }

    /// See [`Socket2::tos_v4`].
    pub fn tos_v4(&self) -> io::Result<u32> {
        self.get_u32(libc::IPPROTO_IP, libc::IP_TOS)
    }

    /// See [`Socket2::set_tos_v4`].
    pub fn set_tos_v4(&self, tos: u32) -> io::Result<()> {
        self.set_u32(libc::IPPROTO_IP, libc::IP_TOS, tos)
    }

    /// See [`Socket2::tclass_v6`].
    pub fn tclass_v6(&self) -> io::Result<u32> {
        self.get_u32(libc::IPPROTO_IPV6, libc::IPV6_TCLASS)
    }

    /// See [`Socket2::set_tclass_v6`].
    pub fn set_tclass_v6(&self, tclass: u32) -> io::Result<()> {
        self.set_u32(libc::IPPROTO_IPV6, libc::IPV6_TCLASS, tclass)
    }

    /// See [`Socket2::multicast_loop_v4`].
    pub fn multicast_loop_v4(&self) -> io::Result<bool> {
        self.get_bool(libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP)
    }

    /// See [`Socket2::set_multicast_loop_v4`].
    pub fn set_multicast_loop_v4(&self, on: bool) -> io::Result<()> {
        self.set_bool(libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP, on)
    }

    /// See [`Socket2::multicast_ttl_v4`].
    pub fn multicast_ttl_v4(&self) -> io::Result<u32> {
        self.get_u32(libc::IPPROTO_IP, libc::IP_MULTICAST_TTL)
    }

    /// See [`Socket2::set_multicast_ttl_v4`].
    pub fn set_multicast_ttl_v4(&self, ttl: u32) -> io::Result<()> {
        self.set_u32(libc::IPPROTO_IP, libc::IP_MULTICAST_TTL, ttl)
    }

    /// See [`Socket2::multicast_loop_v6`].
    pub fn multicast_loop_v6(&self) -> io::Result<bool> {
        self.get_bool(libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_LOOP)
    }

    /// See [`Socket2::set_multicast_loop_v6`].
    pub fn set_multicast_loop_v6(&self, on: bool) -> io::Result<()> {
        self.set_bool(libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_LOOP, on)
    }

    fn mreq_v4(multiaddr: &Ipv4Addr, interface: &Ipv4Addr) -> [u8; 8] {
        // `struct ip_mreq`: two `in_addr` in network byte order.
        let mut buf = [0; 8];
        buf[..4].copy_from_slice(&multiaddr.octets());
        buf[4..].copy_from_slice(&interface.octets());
        buf
    }

    fn mreq_v6(multiaddr: &Ipv6Addr, interface: u32) -> [u8; 20] {
        // `struct ipv6_mreq`: an `in6_addr` and an interface index.
        let mut buf = [0; 20];
        buf[..16].copy_from_slice(&multiaddr.octets());
        buf[16..].copy_from_slice(&interface.to_ne_bytes());
        buf
    }

    /// See [`Socket2::join_multicast_v4`].
    pub fn join_multicast_v4(&self, multiaddr: &Ipv4Addr, interface: &Ipv4Addr) -> io::Result<()> {
        let mreq = Self::mreq_v4(multiaddr, interface);
        set_raw(self.fd(), libc::IPPROTO_IP, libc::IP_ADD_MEMBERSHIP, &mreq)
    }

    /// See [`Socket2::leave_multicast_v4`].
    pub fn leave_multicast_v4(&self, multiaddr: &Ipv4Addr, interface: &Ipv4Addr) -> io::Result<()> {
        let mreq = Self::mreq_v4(multiaddr, interface);
        set_raw(self.fd(), libc::IPPROTO_IP, libc::IP_DROP_MEMBERSHIP, &mreq)
    }

    /// See [`Socket2::join_multicast_v6`].
    pub fn join_multicast_v6(&self, multiaddr: &Ipv6Addr, interface: u32) -> io::Result<()> {
        let mreq = Self::mreq_v6(multiaddr, interface);
        set_raw(
            self.fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_ADD_MEMBERSHIP,
            &mreq,
        )
    }

    /// See [`Socket2::leave_multicast_v6`].
    pub fn leave_multicast_v6(&self, multiaddr: &Ipv6Addr, interface: u32) -> io::Result<()> {
        let mreq = Self::mreq_v6(multiaddr, interface);
        set_raw(
            self.fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_DROP_MEMBERSHIP,
            &mreq,
        )
    }

    /// See [`Socket2::device`].
    pub fn device(&self) -> io::Result<Option<Vec<u8>>> {
        let mut buf = [0; libc::IFNAMSIZ];
        let n = get_raw(self.fd(), libc::SOL_SOCKET, libc::SO_BINDTODEVICE, &mut buf)?;
        let name = &buf[..n.min(buf.len())];
        let name = name.split(|&b| b == 0).next().unwrap_or_default();
        Ok((!name.is_empty()).then(|| name.to_vec()))
    }

    /// See [`Socket2::bind_device`].
    pub fn bind_device(&self, interface: Option<&[u8]>) -> io::Result<()> {
        set_raw(
            self.fd(),
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            interface.unwrap_or_default(),
        )
    }
}

impl AsFd for SimSocket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl AsRawFd for SimSocket {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}
