use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    hash::BuildHasherDefault,
    mem::MaybeUninit,
    panic::AssertUnwindSafe,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    Entry,
    panic::catch_unwind_io,
    sim::{Context, IdHasher, IdMap, OpCx, OpId, current_or_err},
    sys::{extra::SimExtra, prelude::*},
};

/// Operations that the simulation driver can forward to the world.
pub trait OpCode {
    /// Type that contains self-references and other needed info during the
    /// operation.
    type Control: Default;

    /// Initialize the control.
    ///
    /// # Safety
    ///
    /// Caller must guarantee that during the lifetime of `ctrl`, `Self` is
    /// unmoved and valid.
    unsafe fn init(&mut self, _: &mut Self::Control) {}

    /// Offer the operation to the world.
    #[doc(hidden)]
    fn operate_sim(&mut self, ctx: &SimCx<'_, '_>) -> Poll<io::Result<usize>>;

    /// Run the blocking part of an operation whose
    /// [`operate_sim`](Self::operate_sim) deferred it, outside of the driver.
    /// Called once, and only for such an operation.
    #[doc(hidden)]
    fn run_blocking_sim(&mut self) -> io::Result<usize> {
        unreachable!("the operation did not defer blocking work")
    }

    /// Whether the operation is blocking work, which a driver that defers
    /// such work always defers. Its work runs although the operation is
    /// cancelled, as on the thread pool.
    #[doc(hidden)]
    fn is_blocking_sim(&self) -> bool {
        false
    }
}

/// What an [`OpCode`] needs to reach the world.
#[doc(hidden)]
pub struct SimCx<'a, 'b> {
    pub(crate) ctx: &'a Context,
    pub(crate) cx: RefCell<OpCx<'b>>,
    // Whether the driver runs blocking work outside of itself.
    pub(crate) defer: bool,
    // Set when the op deferred its blocking work.
    pub(crate) deferred: Cell<bool>,
}

impl<'b> SimCx<'_, 'b> {
    /// Ask to run the blocking part of this op later, outside of the driver,
    /// through [`OpCode::run_blocking_sim`]. Returns `false` when the driver
    /// runs blocking work inline, in which case the op must do it now.
    ///
    /// An op that deferred returns [`Poll::Pending`] and is not offered again.
    pub(crate) fn defer_blocking(&self) -> bool {
        if self.defer {
            self.deferred.set(true);
        }
        self.defer
    }

    /// Call the world with the context of this op.
    pub(crate) fn call<R>(
        &self,
        f: impl FnOnce(&dyn crate::sim::SimWorld, &mut OpCx<'b>) -> R,
    ) -> R {
        f(self.ctx.world(), &mut self.cx.borrow_mut())
    }
}

pub(crate) trait Carry {
    fn operate(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>>;

    fn is_blocking(&self) -> bool;

    fn run_blocking(&mut self) -> io::Result<usize>;

    unsafe fn set_result(&mut self, _: &io::Result<usize>, _: &crate::Extra);
}

impl<T: OpCode> Carry for Carrier<T> {
    fn operate(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        self.as_sim().operate_sim(cx)
    }

    fn is_blocking(&self) -> bool {
        self.as_sim_ref().is_blocking_sim()
    }

    fn run_blocking(&mut self) -> io::Result<usize> {
        self.as_sim().run_blocking_sim()
    }

    unsafe fn set_result(&mut self, _: &io::Result<usize>, _: &crate::Extra) {}
}

#[derive(Debug, Default)]
struct Shared {
    woken: Mutex<Vec<u64>>,
    notified: AtomicBool,
}

struct OpWaker {
    id: u64,
    shared: Arc<Shared>,
}

impl Wake for OpWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref()
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.shared
            .woken
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.id);
    }
}

struct DriverWaker(Arc<Shared>);

impl Wake for DriverWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref()
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.notified.store(true, Ordering::Release);
    }
}

struct Pending {
    key: ErasedKey,
    waker: Waker,
    // The op waits in `Driver::deferred` for its blocking work to run.
    deferred: bool,
}

/// The blocking work of an operation, handed out by
/// [`Proactor::take_blocking`](crate::Proactor::take_blocking) to run while
/// the driver is not borrowed.
pub struct BlockingJob {
    id: u64,
    key: ErasedKey,
}

impl BlockingJob {
    /// Run the work, and hand the result to
    /// [`Proactor::finish_blocking`](crate::Proactor::finish_blocking).
    ///
    /// A panic of the work is caught, and resumed where the operation is
    /// popped, as with the thread pool. The work must not cancel its own
    /// operation.
    pub fn run(self) -> BlockingDone {
        let res = {
            let mut raw = self.key.borrow();
            catch_unwind_io(AssertUnwindSafe(|| raw.carrier.run_blocking()))
        };
        BlockingDone { id: self.id, res }
    }
}

impl std::fmt::Debug for BlockingJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockingJob").field("id", &self.id).finish()
    }
}

/// The result of a [`BlockingJob`].
#[derive(Debug)]
pub struct BlockingDone {
    id: u64,
    res: io::Result<usize>,
}

/// The simulation driver: forwards every operation to the thread's
/// [`SimWorld`](crate::sim::SimWorld).
pub(crate) struct Driver {
    ctx: Rc<Context>,
    shared: Arc<Shared>,
    // Never iterated, except in `drop`, which sorts the ids.
    ops: IdMap<u64, Pending>,
    // Ops pushed and not offered to the world yet, in push order.
    fresh: Vec<u64>,
    // The ids of the current round, and those seen in it: kept between
    // rounds so a round does not allocate.
    round: Vec<u64>,
    seen: HashSet<u64, BuildHasherDefault<IdHasher>>,
    // Results of cancelled ops, delivered in the next poll.
    cancelled: Vec<Entry>,
    // Whether blocking work is deferred rather than run inline.
    defer_blocking: bool,
    // Ops whose blocking work waits to be taken, in defer order.
    deferred: VecDeque<u64>,
    // Ops cancelled while their blocking work waited in `deferred`: the work
    // still runs in its turn, as a pool job already handed to a thread does,
    // and its result is discarded.
    orphans: IdMap<u64, ErasedKey>,
    // Blocking ops cancelled before the driver offered them: their work is
    // deferred in the round that reaches them, as it would have been.
    unoffered: IdMap<u64, ErasedKey>,
}

impl Driver {
    pub fn new(_: &ProactorBuilder) -> io::Result<Self> {
        Ok(Self {
            ctx: current_or_err()?,
            shared: Arc::default(),
            ops: IdMap::default(),
            round: Vec::new(),
            seen: HashSet::default(),
            fresh: Vec::new(),
            cancelled: Vec::new(),
            defer_blocking: false,
            deferred: VecDeque::new(),
            orphans: IdMap::default(),
            unoffered: IdMap::default(),
        })
    }

    pub fn driver_type(&self) -> DriverType {
        DriverType::Sim
    }

    pub(in crate::sys) fn default_extra(&self) -> SimExtra {
        SimExtra::new()
    }

    pub fn attach(&mut self, _: RawFd) -> io::Result<()> {
        Ok(())
    }

    pub fn cancel(&mut self, key: ErasedKey) {
        self.cancel_with(key, true);
    }

    /// Cancel an op. With `keep_work`, its blocking work, deferred or about to
    /// be, still runs in its turn, as on the thread pool, which took the job
    /// when the op was pushed: only the op sees the cancel. Without, as for
    /// the task of a killed process, the work is dropped and never runs.
    pub fn cancel_with(&mut self, key: ErasedKey, keep_work: bool) {
        let id = key.borrow().extra().0.op_id();
        if let Some(op) = self.ops.remove(&id) {
            if op.deferred && keep_work {
                self.orphans.insert(id, op.key.clone());
            } else if op.deferred {
                self.deferred.retain(|&d| d != id);
            } else if keep_work && self.defer_blocking && op.key.borrow().carrier.is_blocking() {
                // Not offered yet: its work is queued when the op's turn
                // comes, where it would have been.
                self.unoffered.insert(id, op.key.clone());
            }
            self.ctx.world().cancel(OpId::new(id));
            self.cancelled.push(Entry::new(
                op.key,
                Err(io::Error::from_raw_os_error(libc::ECANCELED)),
            ));
        }
    }

    pub fn push(&mut self, key: ErasedKey) -> Poll<io::Result<usize>> {
        instrument!(compio_log::Level::TRACE, "push", ?key);
        let id = self.ctx.next_op_id().get();
        key.borrow().extra_mut().0.set_op_id(id);
        let waker = Waker::from(Arc::new(OpWaker {
            id,
            shared: self.shared.clone(),
        }));
        self.ops.insert(
            id,
            Pending {
                key,
                waker,
                deferred: false,
            },
        );
        self.fresh.push(id);
        Poll::Pending
    }

    pub fn flush(&mut self) -> bool {
        self.shared.notified.load(Ordering::Acquire)
    }

    pub fn poll(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        instrument!(compio_log::Level::TRACE, "poll", ?timeout);
        self.ctx.reap()?;
        let mut busy = false;
        for entry in self.cancelled.drain(..) {
            entry.notify();
            busy = true;
        }
        busy |= self.run_round();
        // Deferred work runs at the current time, so the world must not wait.
        busy |= !self.fresh.is_empty()
            || !self.deferred.is_empty()
            || self.shared.notified.swap(false, Ordering::AcqRel)
            || !self.woken_is_empty();
        let timeout = if busy { Some(Duration::ZERO) } else { timeout };
        self.ctx.world().poll(timeout)?;
        self.run_round();
        Ok(())
    }

    fn woken_is_empty(&self) -> bool {
        self.shared
            .woken
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Offer every fresh and woken op to the world once. Returns whether any
    /// op completed.
    fn run_round(&mut self) -> bool {
        let mut ids = std::mem::take(&mut self.round);
        ids.append(&mut self.fresh);
        ids.append(&mut self.shared.woken.lock().unwrap_or_else(|e| e.into_inner()));
        self.seen.clear();
        let mut completed = false;
        for &id in &ids {
            if !self.seen.insert(id) {
                continue;
            }
            let Some(op) = self.ops.get(&id) else {
                // A blocking op cancelled before its turn: defer its work now.
                if let Some(key) = self.unoffered.remove(&id) {
                    self.orphans.insert(id, key);
                    self.deferred.push_back(id);
                }
                continue;
            };
            if op.deferred {
                continue;
            }
            let cx = SimCx {
                ctx: &self.ctx,
                cx: RefCell::new(OpCx::new(OpId::new(id), &op.waker)),
                defer: self.defer_blocking,
                deferred: Cell::new(false),
            };
            let res = {
                let mut raw = op.key.borrow();
                catch_unwind_io(AssertUnwindSafe(|| match raw.carrier.operate(&cx) {
                    Poll::Ready(res) => res.map(Some),
                    Poll::Pending => Ok(None),
                }))
            };
            if cx.deferred.get() {
                self.ops.get_mut(&id).expect("op is pending").deferred = true;
                self.deferred.push_back(id);
            }
            let res = match res {
                Ok(None) => continue,
                Ok(Some(n)) => Ok(n),
                Err(e) => Err(e),
            };
            let op = self.ops.remove(&id).expect("op is pending");
            Entry::new(op.key, res).notify();
            completed = true;
        }
        ids.clear();
        self.round = ids;
        completed
    }

    pub fn waker(&self) -> Waker {
        Waker::from(Arc::new(DriverWaker(self.shared.clone())))
    }

    pub fn set_defer_blocking(&mut self, defer: bool) {
        self.defer_blocking = defer;
    }

    pub fn take_blocking(&mut self) -> Option<BlockingJob> {
        let id = self.deferred.pop_front()?;
        let key = match self.ops.get(&id) {
            Some(op) => op.key.clone(),
            None => self
                .orphans
                .remove(&id)
                .expect("a deferred op is pending or cancelled"),
        };
        Some(BlockingJob { id, key })
    }

    pub fn finish_blocking(&mut self, done: BlockingDone) {
        // Gone if the op was cancelled before or while its work ran: the
        // result is discarded, a panic too, as the thread pool does.
        if let Some(op) = self.ops.remove(&done.id) {
            Entry::new(op.key, done.res).notify();
        }
    }

    pub fn pop_multishot(&mut self, _: &ErasedKey) -> Option<BufResult<usize, crate::sys::Extra>> {
        None
    }
}

impl AsRawFd for Driver {
    fn as_raw_fd(&self) -> RawFd {
        self.ctx.epoll_fd()
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // In id order, each op dropped just before its cancel: dropping an op
        // may close its fds, which the world can see. A cancelled op whose
        // blocking work still waits is dropped in its place too, without
        // running the work; the world saw its cancel already.
        let mut ops: Vec<(u64, Option<Pending>, Option<ErasedKey>)> = std::mem::take(&mut self.ops)
            .into_iter()
            .map(|(id, op)| (id, Some(op), None))
            .chain(
                std::mem::take(&mut self.orphans)
                    .into_iter()
                    .chain(std::mem::take(&mut self.unoffered))
                    .map(|(id, key)| (id, None, Some(key))),
            )
            .collect();
        ops.sort_unstable_by_key(|&(id, ..)| id);
        for (id, op, orphan) in ops {
            drop(orphan);
            if let Some(op) = op {
                drop(op);
                self.ctx.world().cancel(OpId::new(id));
            }
        }
    }
}

/// The handle behind an fd an op holds.
pub(crate) fn handle(cx: &SimCx<'_, '_>, fd: &impl AsFd) -> io::Result<crate::sim::SimHandle> {
    cx.ctx.handle(fd.as_fd().as_raw_fd())
}

/// The directory handle behind an fd an op holds; `None` for the current
/// directory.
pub(crate) fn dir(cx: &SimCx<'_, '_>, fd: &impl AsFd) -> io::Result<Option<crate::sim::SimHandle>> {
    cx.ctx.dir(fd.as_fd().as_raw_fd())
}

/// The initialized slices of a vectored buffer.
pub(crate) fn io_slices<T: IoVectoredBuf + ?Sized>(buf: &T) -> Vec<std::io::IoSlice<'_>> {
    buf.iter_slice().map(std::io::IoSlice::new).collect()
}

thread_local! {
    // Zeroed memory lent to the world in place of an op's read buffer, so a
    // safe world never sees uninitialized bytes, and so the driver does not
    // zero a whole buffer each time it offers a read.
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Offer a read to the world. `f` gets initialized scratch slices as long as
/// the `data` and `control` destinations, and `filled` says how many bytes of
/// each it wrote (from the start, across the data slices in order); only
/// those are copied into the destinations. The cost is linear in the bytes
/// read, not in the size of the buffers.
pub(crate) fn read_into<R>(
    data: Vec<&mut [MaybeUninit<u8>]>,
    control: Option<&mut [MaybeUninit<u8>]>,
    f: impl FnOnce(&mut [&mut [u8]], &mut [u8]) -> Poll<io::Result<R>>,
    filled: impl FnOnce(&R) -> (usize, usize),
) -> Poll<io::Result<R>> {
    let data_len: usize = data.iter().map(|d| d.len()).sum();
    let control_len = control.as_ref().map_or(0, |c| c.len());
    // Take the scratch out, so a re-entrant call cannot alias it.
    let mut scratch = SCRATCH.take();
    if scratch.len() < data_len + control_len {
        scratch.resize(data_len + control_len, 0);
    }
    let (mut rest, tail) = scratch.split_at_mut(data_len);
    let control_scratch = &mut tail[..control_len];
    let mut slices = Vec::with_capacity(data.len());
    for d in &data {
        let (head, next) = rest.split_at_mut(d.len());
        slices.push(head);
        rest = next;
    }
    let res = f(&mut slices, control_scratch);
    if let Poll::Ready(Ok(r)) = &res {
        let (n, c) = filled(r);
        let mut left = n.min(data_len);
        for (dst, src) in data.into_iter().zip(slices.iter_mut()) {
            let k = left.min(dst.len());
            copy_out(&mut dst[..k], &mut src[..k]);
            left -= k;
            if left == 0 {
                break;
            }
        }
        if let Some(dst) = control {
            let k = c.min(control_len);
            copy_out(&mut dst[..k], &mut control_scratch[..k]);
        }
    }
    SCRATCH.set(scratch);
    res
}

/// Copy `src` into `dst` and zero `src` again for the next read.
fn copy_out(dst: &mut [MaybeUninit<u8>], src: &mut [u8]) {
    for (d, s) in dst.iter_mut().zip(src.iter_mut()) {
        d.write(std::mem::take(s));
    }
}

/// [`read_into`] for one buffer; the result is clamped to its capacity.
pub(crate) fn read_buf<T: IoBufMut + ?Sized>(
    buf: &mut T,
    f: impl FnOnce(&mut [u8]) -> Poll<io::Result<usize>>,
) -> Poll<io::Result<usize>> {
    // `read_into` writes only initialized bytes into it.
    let dst = buf.as_uninit();
    let cap = dst.len();
    read_into(vec![dst], None, |b, _| f(&mut *b[0]), |n| (*n, 0)).map_ok(|n| n.min(cap))
}

/// [`read_into`] for a vectored buffer; the result is clamped to its
/// capacity.
pub(crate) fn read_bufs<T: IoVectoredBufMut + ?Sized>(
    buf: &mut T,
    f: impl FnOnce(&mut [&mut [u8]]) -> Poll<io::Result<usize>>,
) -> Poll<io::Result<usize>> {
    // `read_into` writes only initialized bytes into them.
    let dst: Vec<_> = buf.iter_uninit_slice().collect();
    let cap = dst.iter().map(|d| d.len()).sum::<usize>();
    read_into(dst, None, |b, _| f(b), |n| (*n, 0)).map_ok(|n| n.min(cap))
}

/// The uninitialized capacity of one buffer and of a vectored buffer, for
/// [`read_into`].
pub(crate) fn uninit_of<T: IoBufMut + ?Sized>(buf: &mut T) -> &mut [MaybeUninit<u8>] {
    // `read_into` writes only initialized bytes into it.
    buf.as_uninit()
}

/// See [`uninit_of`].
pub(crate) fn uninit_of_vec<T: IoVectoredBufMut + ?Sized>(
    buf: &mut T,
) -> Vec<&mut [MaybeUninit<u8>]> {
    // `read_into` writes only initialized bytes into them.
    buf.iter_uninit_slice().collect()
}

/// Store an address in the raw storage of an op.
pub(crate) fn store_addr(
    storage: &mut SockAddrStorage,
    len: &mut socklen_t,
    addr: Option<SockAddr>,
) {
    match addr {
        Some(addr) => {
            *len = addr.len();
            *storage = addr.as_storage();
        }
        None => *len = 0,
    }
}
