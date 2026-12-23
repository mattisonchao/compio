//! The simulation backend.
//!
//! With `--cfg compio_sim` the driver does no real I/O. Every operation is
//! forwarded to the [`SimWorld`] installed on the current thread with
//! [`install`], which models sockets, files and time in memory.
//!
//! # Completion model
//!
//! The world is polled like a future: an operation method returns
//! [`Poll::Ready`] with the result, or [`Poll::Pending`] after storing the
//! waker of the [`OpCx`]. Waking it makes the driver offer the operation again
//! during this or the next driver poll. An operation never completes inside
//! [`Proactor::push`](crate::Proactor::push).
//!
//! # Handles
//!
//! The world names its objects with [`SimHandle`]s and never sees kernel fd
//! numbers. For each handle the driver gives the program a placeholder fd,
//! which is safe to drop like any other fd. When the program closes it, by an
//! explicit close operation or by dropping it, the driver calls
//! [`SimWorld::close`]. A handle may have several placeholders (see
//! [`new_fd`] and [`share_fd`]); the world hears of the close once the last
//! of them is closed.
//!
//! A dropped placeholder is found when the driver next polls: by default it
//! checks every placeholder then. A simulator that interposes `close(2)` can
//! [report](report_close) each close instead and let the driver
//! [check only after one](SimContext::closes_are_reported).
//!
//! # Buffers
//!
//! The world copies bytes in and out during a call and never keeps a pointer
//! to a buffer. Read buffers are zero-filled before they are handed over.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::CStr,
    fmt,
    hash::{BuildHasherDefault, Hasher},
    io::{self, IoSlice},
    net::{Shutdown, SocketAddr},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    task::{Poll, Waker},
    time::Duration,
};

use rustix::{
    fs::{Mode, OFlags},
    net::{RecvFlags, ReturnFlags, SendFlags},
};
use socket2::SockAddr;

use crate::op::Stat;

/// A world object: a socket, a file or a directory.
///
/// The world assigns handles. They should be deterministic (for example a
/// counter), because the driver reports dropped handles in handle order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SimHandle(u64);

impl SimHandle {
    /// Create a handle from its id.
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// The id of the handle.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The id of an operation, unique per thread and assigned in push order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpId(u64);

impl OpId {
    /// Create an op id.
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// The numeric value of the id.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The context of an operation offered to the world.
pub struct OpCx<'a> {
    id: OpId,
    waker: &'a Waker,
}

impl<'a> OpCx<'a> {
    /// Create a context.
    pub fn new(id: OpId, waker: &'a Waker) -> Self {
        Self { id, waker }
    }

    /// The id of the operation.
    pub fn id(&self) -> OpId {
        self.id
    }

    /// The waker of the operation. Wake it when the operation can make
    /// progress; the driver then offers the operation again.
    pub fn waker(&self) -> &'a Waker {
        self.waker
    }
}

impl fmt::Debug for OpCx<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpCx").field("id", &self.id).finish()
    }
}

/// What [`SimWorld::recv_msg`] received.
#[derive(Debug, Clone)]
pub struct RecvMeta {
    /// Number of bytes written into the buffers, in order.
    pub len: usize,
    /// The source address, if any.
    pub addr: Option<SockAddr>,
    /// Number of bytes written into the control buffer.
    pub control_len: usize,
    /// Flags as returned in `msg_flags`.
    pub flags: ReturnFlags,
}

impl RecvMeta {
    /// Received `len` bytes with no address, control data or flags.
    pub fn new(len: usize) -> Self {
        Self {
            len,
            addr: None,
            control_len: 0,
            flags: ReturnFlags::empty(),
        }
    }
}

/// An entry of [`SimWorld::read_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimDirEntry {
    /// The file name, without the directory.
    pub name: std::ffi::OsString,
    /// The file type bits of `st_mode` (`S_IFREG`, `S_IFDIR`, ...).
    pub file_type: u32,
    /// The inode number.
    pub ino: u64,
}

/// The kind of an advisory file lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockKind {
    /// Many holders may share it.
    Shared,
    /// One holder only.
    Exclusive,
}

/// The error returned by the default implementation of every method.
pub fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "operation is not supported by the SimWorld",
    )
}

fn unsupported_op<T>() -> Poll<io::Result<T>> {
    Poll::Ready(Err(unsupported()))
}

pub(crate) fn first_mut<'a>(bufs: &'a mut [&mut [u8]]) -> &'a mut [u8] {
    match bufs.iter_mut().find(|b| !b.is_empty()) {
        Some(b) => b,
        None => &mut [],
    }
}

pub(crate) fn first<'a>(bufs: &'a [IoSlice<'_>]) -> &'a [u8] {
    bufs.iter().find(|b| !b.is_empty()).map_or(&[], |b| b)
}

/// An in-memory model of the network, the file systems and time, that the
/// simulation driver forwards every operation to.
///
/// All methods take `&self`; the driver never calls the world re-entrantly.
/// Every method except [`poll`](Self::poll) has a default that reports
/// [`Unsupported`](io::ErrorKind::Unsupported), or forwards to a more general
/// method, so the trait can grow without breaking implementations.
///
/// A directory argument of `None` means the current directory of the caller.
#[allow(unused_variables)]
pub trait SimWorld {
    /// Deliver due events and wake the operations they complete.
    ///
    /// With nothing due, the world may advance its clock by up to `timeout`
    /// (`None`: until its next event). The driver passes `Some(ZERO)` when it
    /// has other work to do.
    fn poll(&self, timeout: Option<Duration>) -> io::Result<()>;

    /// The operation was cancelled, or its driver dropped. Its waker will not
    /// be used again.
    fn cancel(&self, op: OpId) {}

    /// The program closed the handle, explicitly or by dropping its fd.
    fn close(&self, handle: SimHandle) {}

    /// Create a socket.
    fn socket(
        &self,
        cx: &mut OpCx<'_>,
        domain: i32,
        ty: i32,
        protocol: i32,
    ) -> Poll<io::Result<SimHandle>> {
        unsupported_op()
    }

    /// Bind a socket.
    fn bind(&self, cx: &mut OpCx<'_>, h: SimHandle, addr: &SockAddr) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Listen on a socket.
    fn listen(&self, cx: &mut OpCx<'_>, h: SimHandle, backlog: i32) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Accept a connection, returning the new socket and the peer address.
    fn accept(&self, cx: &mut OpCx<'_>, h: SimHandle) -> Poll<io::Result<(SimHandle, SockAddr)>> {
        unsupported_op()
    }

    /// Connect a socket. It is called again after each wake until it returns
    /// `Ready`.
    fn connect(&self, cx: &mut OpCx<'_>, h: SimHandle, addr: &SockAddr) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Shut down a socket.
    fn shutdown(&self, cx: &mut OpCx<'_>, h: SimHandle, how: Shutdown) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Send data, with optional control data and destination. The other send
    /// methods forward here by default.
    fn send_msg(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        bufs: &[IoSlice<'_>],
        control: &[u8],
        addr: Option<&SockAddr>,
        flags: SendFlags,
    ) -> Poll<io::Result<usize>> {
        unsupported_op()
    }

    /// Receive data, with control data and the source address. The other
    /// receive methods forward here by default.
    fn recv_msg(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        bufs: &mut [&mut [u8]],
        control: &mut [u8],
        flags: RecvFlags,
    ) -> Poll<io::Result<RecvMeta>> {
        unsupported_op()
    }

    /// Send data on a connected socket.
    fn send(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        buf: &[u8],
        flags: SendFlags,
    ) -> Poll<io::Result<usize>> {
        self.send_msg(cx, h, &[IoSlice::new(buf)], &[], None, flags)
    }

    /// Send vectored data on a connected socket.
    fn send_vectored(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        bufs: &[IoSlice<'_>],
        flags: SendFlags,
    ) -> Poll<io::Result<usize>> {
        self.send_msg(cx, h, bufs, &[], None, flags)
    }

    /// Send data to an address.
    fn send_to(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        buf: &[u8],
        addr: &SockAddr,
        flags: SendFlags,
    ) -> Poll<io::Result<usize>> {
        self.send_msg(cx, h, &[IoSlice::new(buf)], &[], Some(addr), flags)
    }

    /// Send vectored data to an address.
    fn send_to_vectored(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        bufs: &[IoSlice<'_>],
        addr: &SockAddr,
        flags: SendFlags,
    ) -> Poll<io::Result<usize>> {
        self.send_msg(cx, h, bufs, &[], Some(addr), flags)
    }

    /// Receive data on a socket.
    fn recv(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        buf: &mut [u8],
        flags: RecvFlags,
    ) -> Poll<io::Result<usize>> {
        self.recv_msg(cx, h, &mut [buf], &mut [], flags)
            .map_ok(|m| m.len)
    }

    /// Receive vectored data on a socket.
    fn recv_vectored(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        bufs: &mut [&mut [u8]],
        flags: RecvFlags,
    ) -> Poll<io::Result<usize>> {
        self.recv_msg(cx, h, bufs, &mut [], flags).map_ok(|m| m.len)
    }

    /// Receive data and the source address.
    fn recv_from(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        buf: &mut [u8],
        flags: RecvFlags,
    ) -> Poll<io::Result<(usize, Option<SockAddr>)>> {
        self.recv_msg(cx, h, &mut [buf], &mut [], flags)
            .map_ok(|m| (m.len, m.addr))
    }

    /// Receive vectored data and the source address.
    fn recv_from_vectored(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        bufs: &mut [&mut [u8]],
        flags: RecvFlags,
    ) -> Poll<io::Result<(usize, Option<SockAddr>)>> {
        self.recv_msg(cx, h, bufs, &mut [], flags)
            .map_ok(|m| (m.len, m.addr))
    }

    /// Read from a handle without an offset (`read(2)`).
    fn read(&self, cx: &mut OpCx<'_>, h: SimHandle, buf: &mut [u8]) -> Poll<io::Result<usize>> {
        self.recv(cx, h, buf, RecvFlags::empty())
    }

    /// Write to a handle without an offset (`write(2)`).
    fn write(&self, cx: &mut OpCx<'_>, h: SimHandle, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.send(cx, h, buf, SendFlags::empty())
    }

    /// Open or create a file or directory.
    fn open(
        &self,
        cx: &mut OpCx<'_>,
        dir: Option<SimHandle>,
        path: &CStr,
        flags: OFlags,
        mode: Mode,
    ) -> Poll<io::Result<SimHandle>> {
        unsupported_op()
    }

    /// Read from a file at an offset.
    fn read_at(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        offset: u64,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        unsupported_op()
    }

    /// Write to a file at an offset.
    fn write_at(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        offset: u64,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        unsupported_op()
    }

    /// Read from a file at an offset into vectored buffers. By default only
    /// the first non-empty buffer is filled.
    fn read_vectored_at(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        offset: u64,
        bufs: &mut [&mut [u8]],
    ) -> Poll<io::Result<usize>> {
        self.read_at(cx, h, offset, first_mut(bufs))
    }

    /// Write to a file at an offset from vectored buffers. By default only the
    /// first non-empty buffer is written.
    fn write_vectored_at(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        offset: u64,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.write_at(cx, h, offset, first(bufs))
    }

    /// Flush a file to durable storage (`fsync`, or `fdatasync` when
    /// `datasync`).
    fn sync(&self, cx: &mut OpCx<'_>, h: SimHandle, datasync: bool) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Metadata of an open handle.
    fn stat(&self, cx: &mut OpCx<'_>, h: SimHandle) -> Poll<io::Result<Stat>> {
        unsupported_op()
    }

    /// Metadata of a path.
    fn path_stat(
        &self,
        cx: &mut OpCx<'_>,
        dir: Option<SimHandle>,
        path: &CStr,
        follow_symlink: bool,
    ) -> Poll<io::Result<Stat>> {
        unsupported_op()
    }

    /// Truncate or extend a file.
    fn truncate(&self, cx: &mut OpCx<'_>, h: SimHandle, size: u64) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Create a directory.
    fn mkdir(
        &self,
        cx: &mut OpCx<'_>,
        dir: Option<SimHandle>,
        path: &CStr,
        mode: Mode,
    ) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Rename a file or directory.
    fn rename(
        &self,
        cx: &mut OpCx<'_>,
        old_dir: Option<SimHandle>,
        old_path: &CStr,
        new_dir: Option<SimHandle>,
        new_path: &CStr,
    ) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Remove a file, or an empty directory when `is_dir`.
    fn unlink(
        &self,
        cx: &mut OpCx<'_>,
        dir: Option<SimHandle>,
        path: &CStr,
        is_dir: bool,
    ) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Create a hard link `dst` to `src`.
    fn hard_link(
        &self,
        cx: &mut OpCx<'_>,
        src_dir: Option<SimHandle>,
        src: &CStr,
        dst_dir: Option<SimHandle>,
        dst: &CStr,
    ) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Create a symlink `link` pointing to `target`.
    fn symlink(
        &self,
        cx: &mut OpCx<'_>,
        target: &CStr,
        dir: Option<SimHandle>,
        link: &CStr,
    ) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// The local address of a socket.
    fn local_addr(&self, h: SimHandle) -> io::Result<SockAddr> {
        Err(unsupported())
    }

    /// The peer address of a connected socket.
    fn peer_addr(&self, h: SimHandle) -> io::Result<SockAddr> {
        Err(unsupported())
    }

    /// Read a socket option into `buf`, returning its length. The arguments are
    /// those `getsockopt(2)` would get.
    fn getsockopt(&self, h: SimHandle, level: i32, name: i32, buf: &mut [u8]) -> io::Result<usize> {
        Err(unsupported())
    }

    /// Set a socket option. The arguments are those `setsockopt(2)` would get.
    fn setsockopt(&self, h: SimHandle, level: i32, name: i32, value: &[u8]) -> io::Result<()> {
        Err(unsupported())
    }

    /// Resolve a host name.
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        Err(unsupported())
    }

    /// Set the permission bits of a path (`chmod`).
    fn set_permissions(&self, dir: Option<SimHandle>, path: &CStr, mode: u32) -> io::Result<()> {
        Err(unsupported())
    }

    /// Set the permission bits of an open file (`fchmod`).
    fn set_file_permissions(&self, h: SimHandle, mode: u32) -> io::Result<()> {
        Err(unsupported())
    }

    /// List a directory. The order is the world's; `.` and `..` are not
    /// included.
    fn read_dir(
        &self,
        cx: &mut OpCx<'_>,
        dir: Option<SimHandle>,
        path: &CStr,
    ) -> Poll<io::Result<Vec<SimDirEntry>>> {
        unsupported_op()
    }

    /// Take an advisory lock on an open file, as `flock(2)` does: the lock
    /// belongs to the open handle, and a second handle of the same file
    /// conflicts. Without `wait`, a conflict fails with `EWOULDBLOCK`; with
    /// it, the op stays pending until the lock can be taken.
    fn lock(
        &self,
        cx: &mut OpCx<'_>,
        h: SimHandle,
        kind: LockKind,
        wait: bool,
    ) -> Poll<io::Result<()>> {
        unsupported_op()
    }

    /// Release the lock held through a handle. Closing the handle releases it
    /// too.
    fn unlock(&self, cx: &mut OpCx<'_>, h: SimHandle) -> Poll<io::Result<()>> {
        unsupported_op()
    }
}

/// The per-thread simulation state: the world and the fd table.
pub(crate) struct Context {
    world: Rc<dyn SimWorld>,
    fds: RefCell<FdTable>,
    next_op: Cell<u64>,
}

thread_local! {
    static CONTEXT: RefCell<Option<Rc<Context>>> = const { RefCell::new(None) };
}

/// A world together with its fd table: what a thread runs against while the
/// context is [entered](SimContext::enter).
#[derive(Clone)]
pub struct SimContext(Rc<Context>);

impl SimContext {
    /// Create a context for `world`, with an empty fd table.
    pub fn new(world: Rc<dyn SimWorld>) -> io::Result<Self> {
        Ok(Self(Rc::new(Context {
            world,
            fds: RefCell::new(FdTable::new()?),
            next_op: Cell::new(1),
        })))
    }

    /// The world of this context.
    pub fn world(&self) -> Rc<dyn SimWorld> {
        self.0.world.clone()
    }

    /// Look for closed placeholders only after a close was reported with
    /// [`report_close`], instead of checking every placeholder on every
    /// driver poll.
    ///
    /// A placeholder closed with no report is then not noticed until a later
    /// report, so the caller must report every close of an fd that may be a
    /// placeholder, including one that `dup2` or `dup3` closes. Closes are
    /// still noticed at the first driver poll after their report, in handle
    /// order, exactly as without this call.
    pub fn closes_are_reported(&self) {
        let mut fds = self.0.fds.borrow_mut();
        fds.closes_reported = true;
        // Check once at the next poll, for anything closed before this call.
        fds.seen = None;
    }

    /// Make this the current context of the thread until the guard drops,
    /// which restores the previous one. Contexts may nest.
    ///
    /// Drivers built while it is current use it for their whole life; the
    /// sync calls of compio-net and compio-fs use whichever is current.
    pub fn enter(&self) -> WorldGuard {
        let previous = CONTEXT.with_borrow_mut(|slot| slot.replace(self.0.clone()));
        WorldGuard {
            previous,
            _p: std::marker::PhantomData,
        }
    }
}

impl fmt::Debug for SimContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SimContext").finish_non_exhaustive()
    }
}

/// Install `world` on the current thread, in a new [`SimContext`], until the
/// guard drops. Drivers built on this thread, and the sync calls of
/// compio-net and compio-fs, use it.
pub fn install(world: Rc<dyn SimWorld>) -> io::Result<WorldGuard> {
    Ok(SimContext::new(world)?.enter())
}

/// Restores the previous context of the thread when dropped.
#[must_use = "dropping the guard leaves the context"]
pub struct WorldGuard {
    previous: Option<Rc<Context>>,
    _p: std::marker::PhantomData<*const ()>,
}

impl fmt::Debug for WorldGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorldGuard").finish_non_exhaustive()
    }
}

impl Drop for WorldGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CONTEXT.with_borrow_mut(|slot| *slot = previous);
    }
}

/// The world installed on the current thread.
pub fn world() -> Option<Rc<dyn SimWorld>> {
    current().map(|ctx| ctx.world.clone())
}

pub(crate) fn current() -> Option<Rc<Context>> {
    CONTEXT.with_borrow(|slot| slot.clone())
}

fn not_installed() -> io::Error {
    io::Error::other("no SimWorld is installed on this thread")
}

pub(crate) fn current_or_err() -> io::Result<Rc<Context>> {
    current().ok_or_else(not_installed)
}

/// Call `f` with the world installed on the current thread.
pub fn with_world<R>(f: impl FnOnce(&dyn SimWorld) -> io::Result<R>) -> io::Result<R> {
    let ctx = current_or_err()?;
    f(&*ctx.world)
}

/// The handle behind a placeholder fd.
///
/// Fails with `EBADF` for an fd the simulation did not create, or one the
/// program closed, even if its number was reused before the driver noticed.
pub fn handle_of(fd: RawFd) -> io::Result<SimHandle> {
    current_or_err()?.handle(fd)
}

/// What a simulator gives a simulated driver to hear when it comes to need a
/// poll from outside one of its own (see [`Proactor::set_wake_hook`]). It
/// may be called from any thread, and must not call back into the driver.
///
/// [`Proactor::set_wake_hook`]: crate::Proactor::set_wake_hook
pub type WakeHook = Box<dyn Fn() + Send + Sync>;

/// How many of the latest closes reported on a thread it remembers by fd.
const CLOSE_LOG: usize = 64;

/// The fd of a report that named none: whoever reads it looks at every fd.
const UNKNOWN_FD: RawFd = -1;

thread_local! {
    // Closes reported on this thread, while a context was entered.
    static CLOSES: Cell<u64> = const { Cell::new(0) };
    // The fd each of the last `CLOSE_LOG` of them named, report `n` at
    // `n % CLOSE_LOG`.
    static CLOSED_FDS: [Cell<RawFd>; CLOSE_LOG] =
        const { [const { Cell::new(UNKNOWN_FD) }; CLOSE_LOG] };
}

/// Whether a reap that last saw the close counts `seen` may look at only
/// the fds reported closed since, now that they are `now`, in a table of
/// `placeholders` that last looked at every one at this thread's count
/// `last_full`. Not when a close was reported on a thread with no context
/// entered. Otherwise the reap also looks at every placeholder now and
/// then, so that a close that was never reported (a raw system call the
/// simulator can't see) is still found:
/// - with at most [`CLOSE_LOG`] placeholders, whenever the count on this
///   thread crosses a multiple of [`CLOSE_LOG`]: such a close is found
///   within [`CLOSE_LOG`] reports;
/// - with more, once the reports since `last_full` reach the number of
///   placeholders, counted at that reap: such a close is found within that
///   many reports, so a look at every placeholder costs O(1) per report.
///
/// Apart from this, a reap that has fallen more than [`CLOSE_LOG`] reports
/// behind looks at every placeholder whatever their number, as
/// [`closed_since`] no longer knows the fds.
fn targeted(seen: (u64, u64), now: (u64, u64), placeholders: usize, last_full: u64) -> bool {
    if seen.1 != now.1 {
        return false;
    }
    if placeholders <= CLOSE_LOG {
        seen.0 / CLOSE_LOG as u64 == now.0 / CLOSE_LOG as u64
    } else {
        now.0.wrapping_sub(last_full) < placeholders as u64
    }
}

/// Calls `f` with the fd of each close reported on this thread from report
/// `from` to report `to`, and returns whether they were all known: none
/// named no fd, and the log still holds them all.
fn closed_since(from: u64, to: u64, mut f: impl FnMut(RawFd)) -> bool {
    let n = to.wrapping_sub(from);
    if n > CLOSE_LOG as u64 {
        return false;
    }
    CLOSED_FDS
        .try_with(|log| {
            (0..n).all(|i| {
                let fd = log[(from.wrapping_add(i) % CLOSE_LOG as u64) as usize].get();
                if fd != UNKNOWN_FD {
                    f(fd);
                }
                fd != UNKNOWN_FD
            })
        })
        .unwrap_or(false)
}

// Closes reported on threads with no context entered: any context may own
// the fd, so every context looks.
static FOREIGN_CLOSES: AtomicU64 = AtomicU64::new(0);

/// The close count a context compares against to see whether a close was
/// reported since its last check.
fn closes_reported() -> (u64, u64) {
    (
        CLOSES.with(Cell::get),
        FOREIGN_CLOSES.load(Ordering::Acquire),
    )
}

/// Whether a driver of the context entered on this thread would look for
/// closed placeholders at its next poll, which is part of what
/// `Proactor::needs_poll` asks. The context's drivers share it, so it is
/// the same for each of them until one polls: a simulator asks it once, not
/// once per driver. `false` with no context entered.
#[doc(hidden)]
pub fn reap_due() -> bool {
    current().is_some_and(|ctx| ctx.reap_due())
}

/// Report that an fd which may be a placeholder was just closed, for a
/// context that [expects reports](SimContext::closes_are_reported).
///
/// Call it after the fd is closed, from the thread that closed it. It does
/// nothing else, so reporting an fd that is no placeholder only costs one
/// extra check at the next driver poll.
///
/// It never panics, so a libc hook may call it at any time, even while the
/// thread is torn down.
pub fn report_close() {
    report(UNKNOWN_FD);
}

/// Report that `fd`, which may be a placeholder, was just closed: as
/// [`report_close`], but the driver then looks only at `fd` (and at the
/// other fds reported), not at every placeholder.
///
/// It never panics, as [`report_close`].
pub fn report_close_fd(fd: RawFd) {
    report(fd);
}

fn report(fd: RawFd) {
    // A context that is being entered or left counts as none: a context
    // on another thread may own the fd. The fd is logged before the count
    // moves on, so a count always covers a logged fd.
    let local = CONTEXT
        .try_with(|slot| slot.try_borrow().is_ok_and(|slot| slot.is_some()))
        .unwrap_or(false)
        && CLOSES
            .try_with(|count| {
                let n = count.get();
                let logged = CLOSED_FDS
                    .try_with(|log| log[(n % CLOSE_LOG as u64) as usize].set(fd))
                    .is_ok();
                if logged {
                    count.set(n.wrapping_add(1));
                }
                logged
            })
            .unwrap_or(false);
    if !local {
        FOREIGN_CLOSES.fetch_add(1, Ordering::Release);
    }
}

/// Make a placeholder fd for `handle`, an object the world already made, as
/// the driver does for the result of an op: the same kind of fd, closed by
/// dropping it, and reported to [`SimWorld::close`] once it and every other
/// placeholder of `handle` are closed.
///
/// This lets code outside a driver op hand a world object to the program,
/// for example a connection that a blocking `accept(2)` took from the
/// world. If the fd cannot be made and `handle` has no other placeholder,
/// the world is told to close `handle`.
pub fn new_fd(handle: SimHandle) -> io::Result<OwnedFd> {
    current_or_err()?.new_fd(handle)
}

/// Record `new` as another placeholder of the handle behind placeholder `fd`,
/// after the caller made `new` with `dup(2)`, `dup2`, `dup3` or
/// `fcntl(F_DUPFD)` of `fd`.
///
/// The handle stays open in the world until every placeholder of it is
/// closed. A placeholder that `new` replaced (with `dup2` onto it) is
/// reported closed at the next driver poll. Fails with `EBADF` if `fd` is
/// not a placeholder; `new == fd` changes nothing.
pub fn share_fd(fd: RawFd, new: RawFd) -> io::Result<()> {
    current_or_err()?.share_fd(fd, new)
}

/// Whether the handle behind placeholder `fd` has another placeholder that is
/// still open. A simulator closing `fd` uses it to tell the last close of a
/// socket, which frees its address, from the close of a duplicate. Fails
/// with `EBADF` if `fd` is not a placeholder.
pub fn has_other_fds(fd: RawFd) -> io::Result<bool> {
    current_or_err()?.has_other_fds(fd)
}

/// The directory handle behind `fd`: `None` for `AT_FDCWD`.
pub fn dir_of(fd: RawFd) -> io::Result<Option<SimHandle>> {
    current_or_err()?.dir(fd)
}

/// Connect a socket without waiting, as a non-blocking `connect(2)` does.
///
/// A world that cannot connect immediately, as for a stream socket whose
/// handshake takes time, keeps connecting: the call fails with `EINPROGRESS`
/// and the attempt is never cancelled. Its outcome is read later, as from
/// the kernel: by a new connect, `SO_ERROR` or the peer address.
pub fn connect_now(fd: RawFd, addr: &SockAddr) -> io::Result<()> {
    let ctx = current_or_err()?;
    let h = ctx.handle(fd)?;
    let id = ctx.next_op_id();
    let mut cx = OpCx::new(id, Waker::noop());
    match ctx.world.connect(&mut cx, h, addr) {
        Poll::Ready(res) => res,
        Poll::Pending => Err(io::Error::from_raw_os_error(libc::EINPROGRESS)),
    }
}

/// Create a socket without a driver op, as `socket(2)` does, and return its
/// placeholder fd: the same kind of fd that the `CreateSocket` op gives, so
/// it can be adopted with `from_std` and is closed by dropping it.
///
/// This lets code that builds a socket outside compio (with `socket2` or
/// `std::net`) get a simulated one. It fails if no world is installed, and
/// never creates a kernel socket. A world that cannot create the socket
/// immediately gets the attempt cancelled, and the call fails with
/// [`WouldBlock`](io::ErrorKind::WouldBlock).
pub fn new_socket(domain: i32, ty: i32, protocol: i32) -> io::Result<OwnedFd> {
    let ctx = current_or_err()?;
    let h = ctx.call_now(|w, cx| w.socket(cx, domain, ty, protocol))?;
    ctx.new_fd(h)
}

/// Bind a socket without waiting, as `bind(2)` does. A world that cannot
/// bind immediately gets the attempt cancelled, and the call fails with
/// [`WouldBlock`](io::ErrorKind::WouldBlock).
pub fn bind_now(fd: RawFd, addr: &SockAddr) -> io::Result<()> {
    let ctx = current_or_err()?;
    let h = ctx.handle(fd)?;
    ctx.call_now(|w, cx| w.bind(cx, h, addr))
}

/// Listen on a socket without waiting, as `listen(2)` does. A world that
/// cannot listen immediately gets the attempt cancelled, and the call fails
/// with [`WouldBlock`](io::ErrorKind::WouldBlock).
pub fn listen_now(fd: RawFd, backlog: i32) -> io::Result<()> {
    let ctx = current_or_err()?;
    let h = ctx.handle(fd)?;
    ctx.call_now(|w, cx| w.listen(cx, h, backlog))
}

impl Context {
    pub(crate) fn world(&self) -> &dyn SimWorld {
        &*self.world
    }

    pub(crate) fn next_op_id(&self) -> OpId {
        let id = self.next_op.get();
        self.next_op.set(id + 1);
        OpId(id)
    }

    /// Offer `f` to the world once, outside any driver op. If it is not
    /// ready, the attempt is cancelled and the call fails with `WouldBlock`.
    fn call_now<T>(
        &self,
        f: impl FnOnce(&dyn SimWorld, &mut OpCx<'_>) -> Poll<io::Result<T>>,
    ) -> io::Result<T> {
        let id = self.next_op_id();
        let mut cx = OpCx::new(id, Waker::noop());
        match f(&*self.world, &mut cx) {
            Poll::Ready(res) => res,
            Poll::Pending => {
                self.world.cancel(id);
                Err(io::ErrorKind::WouldBlock.into())
            }
        }
    }

    /// The handle behind placeholder `fd`.
    ///
    /// Fails with `EBADF` for an fd the simulation did not create, and also
    /// while the fd table is being changed: a libc `close` hook may call this
    /// for an fd the driver itself closes then, and none of those is a
    /// placeholder.
    pub(crate) fn handle(&self, fd: RawFd) -> io::Result<SimHandle> {
        let fds = self.fds.try_borrow().map_err(|_| ebadf())?;
        fds.entry(fd).map(|e| e.handle)
    }

    pub(crate) fn dir(&self, fd: RawFd) -> io::Result<Option<SimHandle>> {
        if fd == libc::AT_FDCWD {
            Ok(None)
        } else {
            self.handle(fd).map(Some)
        }
    }

    /// Create a placeholder fd for `handle`.
    pub(crate) fn new_fd(&self, handle: SimHandle) -> io::Result<OwnedFd> {
        // The pipe is made, and dropped on failure, before the table is
        // borrowed: closing an fd may call back into the driver.
        let made = FdEntry::new(handle);
        let (fd, entry) = match made {
            Ok(made) => made,
            Err(e) => {
                if self.fds.borrow().fds_of(handle) == 0 {
                    self.world.close(handle);
                }
                return Err(e);
            }
        };
        self.fds.borrow_mut().insert(fd.as_raw_fd(), entry);
        Ok(fd)
    }

    /// Record `new`, a duplicate the caller made of placeholder `fd`.
    pub(crate) fn share_fd(&self, fd: RawFd, new: RawFd) -> io::Result<()> {
        if new == fd {
            return self.handle(fd).map(drop);
        }
        let mut fds = self.fds.borrow_mut();
        let entry = fds.entry(fd)?;
        let entry = FdEntry {
            handle: entry.handle,
            pipe: entry.pipe,
            watch: entry.watch.clone(),
        };
        fds.insert(new, entry);
        Ok(())
    }

    /// Whether the handle behind placeholder `fd` has another open
    /// placeholder.
    pub(crate) fn has_other_fds(&self, fd: RawFd) -> io::Result<bool> {
        let fds = self.fds.try_borrow().map_err(|_| ebadf())?;
        let handle = fds.entry(fd)?.handle;
        if fds.fds_of(handle) < 2 {
            return Ok(false);
        }
        Ok(fds.entries.iter().any(|(&raw, entry)| {
            raw != fd && entry.handle == handle && pipe_of(raw) == Some(entry.pipe)
        }))
    }

    /// Close a placeholder fd explicitly.
    pub(crate) fn close_fd(&self, fd: OwnedFd) {
        let last = self.fds.borrow_mut().remove(fd.as_raw_fd());
        if let Some(handle) = last {
            self.world.close(handle);
        }
        drop(fd);
    }

    /// Whether a [`reap`](Self::reap) now could find a closed placeholder:
    /// `false` only when closes are reported and none was since the last one.
    pub(crate) fn reap_due(&self) -> bool {
        self.fds.borrow().reap_due()
    }

    /// Report the handles whose placeholders the program all dropped, in
    /// handle order.
    pub(crate) fn reap(&self) -> io::Result<()> {
        // The entries are dropped, closing their pipes' write ends, only
        // after the table is released: closing an fd may call back into the
        // driver.
        let Some((closed, handles)) = self.fds.borrow_mut().reap() else {
            return Ok(());
        };
        for handle in handles {
            self.world.close(handle);
        }
        drop(closed);
        Ok(())
    }

    /// The fd the driver offers for polling. Nothing is registered on it,
    /// so it is made only when first asked for, and then kept for the
    /// context's life, which may hold several drivers: a caller always sees
    /// the same number. A simulation that never asks saves the
    /// `epoll_create1` and the `close`.
    ///
    /// # Panics
    ///
    /// If the fd cannot be made (no fd is left) when first asked for.
    pub(crate) fn epoll_fd(&self) -> RawFd {
        let mut fds = self.fds.borrow_mut();
        let epoll = fds.epoll.get_or_insert_with(|| {
            let fd = crate::syscall!(libc::epoll_create1(libc::EPOLL_CLOEXEC))
                .unwrap_or_else(|e| panic!("compio-dst: cannot make the driver's epoll fd: {e}"));
            // SAFETY: `epoll_create1` returned a new fd.
            unsafe { OwnedFd::from_raw_fd(fd as RawFd) }
        });
        epoll.as_raw_fd()
    }
}

fn ebadf() -> io::Error {
    io::Error::from_raw_os_error(libc::EBADF)
}

struct FdEntry {
    handle: SimHandle,
    // The pipe behind the placeholder (device and inode).
    pipe: (libc::dev_t, libc::ino_t),
    // The write end of the placeholder pipe, shared by the duplicates of a
    // placeholder. It keeps the pipe alive, so no other pipe can get the
    // same inode number while an entry for it exists.
    watch: Rc<OwnedFd>,
}

impl FdEntry {
    /// Create a placeholder pipe for `handle`: the read end for the program,
    /// and the entry that records it.
    fn new(handle: SimHandle) -> io::Result<(OwnedFd, Self)> {
        // The program gets the read end. It is non-blocking, so a stray real
        // `read` fails instead of hanging.
        let (fd, watch) = rustix::pipe::pipe_with(
            rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
        )?;
        let pipe = pipe_of(fd.as_raw_fd()).ok_or_else(io::Error::last_os_error)?;
        let entry = Self {
            handle,
            pipe,
            watch: Rc::new(watch),
        };
        Ok((fd, entry))
    }
}

/// The device and inode that `fd` names, or `None` if it is not open.
fn pipe_of(fd: RawFd) -> Option<(libc::dev_t, libc::ino_t)> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fstat` only writes `stat`, and fails on a number that is not
    // open.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `fstat` succeeded, so it filled `stat`.
    let stat = unsafe { stat.assume_init() };
    Some((stat.st_dev, stat.st_ino))
}

struct FdTable {
    // The fd the driver offers for polling, made when first asked for; see
    // `Context::epoll_fd`.
    epoll: Option<OwnedFd>,
    entries: IdMap<RawFd, FdEntry>,
    // How many entries, in `entries` and `stale`, each handle has.
    counts: IdMap<SimHandle, usize>,
    // Dropped placeholders found when their number came back, reported with
    // the next reap so that kernel fd numbering cannot change when the world
    // learns about a close. Their pipes are closed then too, outside any
    // borrow of the table.
    stale: Vec<FdEntry>,
    // Whether closes are reported with `report_close`, so that a reap only
    // looks at the placeholders after a report.
    closes_reported: bool,
    // The reported closes as of the last reap; `None` to look at the next.
    seen: Option<(u64, u64)>,
    // This thread's close count at the last reap that looked at every
    // placeholder; see `targeted`.
    last_full: u64,
}

impl FdTable {
    fn new() -> io::Result<Self> {
        Ok(Self {
            epoll: None,
            entries: IdMap::default(),
            counts: IdMap::default(),
            stale: Vec::new(),
            closes_reported: false,
            seen: None,
            last_full: 0,
        })
    }

    /// Whether [`reap`](Self::reap) would look at anything: the same test as
    /// its early return.
    fn reap_due(&self) -> bool {
        !(self.closes_reported && self.stale.is_empty() && self.seen == Some(closes_reported()))
    }

    /// Whether `fd` is known to be open still without looking: closes are
    /// reported, and none was since the last reap, or none of those reported
    /// names `fd`.
    fn unclosed(&self, fd: RawFd) -> bool {
        if !self.closes_reported {
            return false;
        }
        let now = closes_reported();
        let Some(seen) = self.seen else {
            return false;
        };
        if seen == now {
            return true;
        }
        let mut named = false;
        targeted(seen, now, self.entries.len(), self.last_full)
            && closed_since(seen.0, now.0, |closed| named |= closed == fd)
            && !named
    }

    /// The entry of placeholder `fd`, or `EBADF` if `fd` is not one.
    ///
    /// The entry of a placeholder the program closed stays until the next
    /// reap, and by then its number may name another file. So an entry only
    /// counts while its number still names its pipe, which is not looked at
    /// when it is known to be open still (see `unclosed`).
    fn entry(&self, fd: RawFd) -> io::Result<&FdEntry> {
        let entry = self.entries.get(&fd).ok_or_else(ebadf)?;
        if self.unclosed(fd) || pipe_of(fd) == Some(entry.pipe) {
            Ok(entry)
        } else {
            Err(ebadf())
        }
    }

    /// How many entries `handle` has.
    fn fds_of(&self, handle: SimHandle) -> usize {
        self.counts.get(&handle).copied().unwrap_or(0)
    }

    /// Record placeholder `raw`, made by [`FdEntry::new`] or as a duplicate.
    fn insert(&mut self, raw: RawFd, entry: FdEntry) {
        *self.counts.entry(entry.handle).or_insert(0) += 1;
        // The program closed the old placeholder with this number, and we have
        // not reaped it yet. It is kept for the reap, not dropped here.
        if let Some(stale) = self.entries.insert(raw, entry) {
            self.stale.push(stale);
        }
    }

    /// Forget one entry of `handle`. Returns `handle` if it was its last.
    fn release(&mut self, handle: SimHandle) -> Option<SimHandle> {
        let count = self
            .counts
            .get_mut(&handle)
            .expect("every entry is counted");
        *count -= 1;
        if *count == 0 {
            self.counts.remove(&handle);
            Some(handle)
        } else {
            None
        }
    }

    /// Remove the entry of placeholder `raw`, closed explicitly. Returns its
    /// handle if that was its last entry.
    fn remove(&mut self, raw: RawFd) -> Option<SimHandle> {
        let entry = self.entries.remove(&raw)?;
        self.release(entry.handle)
    }

    /// Take the entries whose placeholder the program closed, and the
    /// handles left with none, in handle order. The caller drops the entries
    /// once it no longer borrows the table. `None` if nothing can have been
    /// closed since the last reap.
    ///
    /// A placeholder is closed once its number no longer names its pipe. This
    /// looks only at the fd numbers, never at whether the pipe is still open
    /// somewhere: a process forked on any thread holds a copy of every fd
    /// until it execs, for a time no simulation controls.
    fn reap(&mut self) -> Option<(Vec<FdEntry>, Vec<SimHandle>)> {
        // The fds reported closed since the last reap, when they are known:
        // only those need a look.
        let mut reported = None;
        if self.closes_reported {
            let now = closes_reported();
            if self.stale.is_empty() && self.seen == Some(now) {
                return None;
            }
            if let Some(seen) = self.seen
                && targeted(seen, now, self.entries.len(), self.last_full)
            {
                let mut fds = Vec::new();
                if closed_since(seen.0, now.0, |fd| fds.push(fd)) {
                    fds.sort_unstable();
                    fds.dedup();
                    reported = Some(fds);
                }
            }
            // Taken before looking, so a close reported while we look is
            // looked at again next time.
            self.seen = Some(now);
            if reported.is_none() {
                self.last_full = now.0;
            }
        }
        let mut closed = std::mem::take(&mut self.stale);
        let gone: Vec<RawFd> = match reported {
            Some(fds) => fds
                .into_iter()
                .filter(|raw| {
                    self.entries
                        .get(raw)
                        .is_some_and(|entry| pipe_of(*raw) != Some(entry.pipe))
                })
                .collect(),
            None => self
                .entries
                .iter()
                .filter(|&(&raw, entry)| pipe_of(raw) != Some(entry.pipe))
                .map(|(&raw, _)| raw)
                .collect(),
        };
        for raw in gone {
            if let Some(entry) = self.entries.remove(&raw) {
                closed.push(entry);
            }
        }
        let mut handles: Vec<SimHandle> = closed
            .iter()
            .filter_map(|entry| self.release(entry.handle))
            .collect();
        handles.sort_unstable();
        Some((closed, handles))
    }
}

/// An operation that calls the world directly, for compio crates whose calls
/// have no kernel op (listing a directory, file locks).
///
/// `f` is offered to the world like any op: it returns `Pending` after storing
/// the waker, and is called again after a wake. Its value is available from
/// [`IntoInner`](compio_buf::IntoInner) once the op completed.
pub struct WorldCall<F, T> {
    f: F,
    value: Option<T>,
}

impl<F, T> WorldCall<F, T>
where
    F: FnMut(&dyn SimWorld, &mut OpCx<'_>) -> Poll<io::Result<T>>,
{
    /// Create the op.
    pub fn new(f: F) -> Self {
        Self { f, value: None }
    }

    pub(crate) fn call(
        &mut self,
        world: &dyn SimWorld,
        cx: &mut OpCx<'_>,
    ) -> Poll<io::Result<usize>> {
        match (self.f)(world, cx) {
            Poll::Ready(Ok(value)) => {
                self.value = Some(value);
                Poll::Ready(Ok(0))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<F, T> compio_buf::IntoInner for WorldCall<F, T> {
    type Inner = Option<T>;

    fn into_inner(self) -> Self::Inner {
        self.value
    }
}

/// A hash map keyed by small integers: fd numbers, handles, op ids.
///
/// Nothing iterates one in a way that can change a run, so its order does not
/// matter, and the keys are not chosen by an adversary.
pub(crate) type IdMap<K, V> = HashMap<K, V, BuildHasherDefault<IdHasher>>;

/// A multiplicative hasher for integer keys, much cheaper than the default
/// SipHash.
#[derive(Default)]
pub(crate) struct IdHasher(u64);

impl IdHasher {
    fn add(&mut self, n: u64) {
        // The table takes the bucket from the low bits and a tag from the top
        // seven. Multiplying by an odd constant keeps consecutive keys apart
        // in the low bits and carries them into the top ones; the rotation
        // mixes the words of a multi-word key.
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

impl Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.add(b.into());
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.add(n.into());
    }

    fn write_i32(&mut self, n: i32) {
        self.add(n as u32 as u64);
    }

    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}
