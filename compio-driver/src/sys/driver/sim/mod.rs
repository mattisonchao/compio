use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    hash::BuildHasherDefault,
    mem::MaybeUninit,
    panic::AssertUnwindSafe,
    rc::Rc,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    Entry,
    panic::catch_unwind_io,
    sim::{Context, IdHasher, IdMap, OpCx, OpId, WakeHook, current_or_err},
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
    // Set, under the lock, when an id is pushed to `woken`, and cleared
    // before it is emptied, so that an idle poll need not take the lock.
    has_woken: AtomicBool,
    notified: AtomicBool,
    hook: Hook,
}

/// The simulator's [`WakeHook`], once set.
#[derive(Default)]
struct Hook(OnceLock<WakeHook>);

impl std::fmt::Debug for Hook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Hook").field(&self.0.get().is_some()).finish()
    }
}

impl Shared {
    /// The driver came to need a poll from outside one of its own: tell the
    /// simulator, if it asked.
    fn heard(&self) {
        if let Some(hook) = self.hook.0.get() {
            hook();
        }
    }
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
        let mut woken = self.shared.woken.lock().unwrap_or_else(|e| e.into_inner());
        woken.push(self.id);
        self.shared.has_woken.store(true, Ordering::Release);
        drop(woken);
        self.shared.heard();
    }
}

struct DriverWaker(Arc<Shared>);

impl Wake for DriverWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref()
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.notified.store(true, Ordering::Release);
        self.0.heard();
    }
}

struct Pending {
    key: ErasedKey,
    waker: Waker,
    // The op waits in `Driver::deferred` for its blocking work to run.
    deferred: bool,
    // The tag of the task that pushed it (see `Driver::set_push_tag`).
    tag: u64,
    // Cancelled with its blocking work kept: the work runs in its turn, and
    // the op then completes with `ECANCELED`. The number orders the cancel
    // among the others, for `drop`.
    cancelled: Option<u64>,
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
    // Results of cancelled ops, delivered in the next poll, each with the
    // number of its cancel.
    cancelled: Vec<(u64, Entry)>,
    // Cancels so far, to order them.
    cancels: u64,
    // The tag of the ops pushed now.
    push_tag: u64,
    // Whether blocking work is deferred rather than run inline.
    defer_blocking: bool,
    // Ops whose blocking work waits to be taken, in defer order.
    deferred: VecDeque<u64>,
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
            cancels: 0,
            push_tag: 0,
            defer_blocking: false,
            deferred: VecDeque::new(),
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

    /// Cancel an op. With `keep_work`, the blocking work of an op that has it,
    /// deferred or about to be, still runs in its turn, as on the thread
    /// pool, which took the job when the op was pushed: the op stays pending
    /// and completes with `ECANCELED` once the work has run, its result
    /// discarded. Without, as for the task of a killed process, the work is
    /// dropped and never runs.
    pub fn cancel_with(&mut self, key: ErasedKey, keep_work: bool) {
        let id = key.borrow().extra().0.op_id();
        let Some(op) = self.ops.get_mut(&id) else {
            return;
        };
        let blocking =
            op.deferred || (self.defer_blocking && op.key.borrow().carrier.is_blocking());
        if keep_work && blocking {
            if op.cancelled.is_none() {
                op.cancelled = Some(self.cancels);
                self.cancels += 1;
                self.ctx.world().cancel(OpId::new(id));
            }
            return;
        }
        let op = self.ops.remove(&id).expect("op is pending");
        if op.deferred {
            self.deferred.retain(|&d| d != id);
        }
        // An op whose cancel already reached the world is not cancelled again.
        let seq = match op.cancelled {
            Some(seq) => seq,
            None => {
                self.ctx.world().cancel(OpId::new(id));
                self.cancels += 1;
                self.cancels - 1
            }
        };
        self.cancelled.push((
            seq,
            Entry::new(op.key, Err(io::Error::from_raw_os_error(libc::ECANCELED))),
        ));
        self.shared.heard();
    }

    /// Tag the ops pushed from now on with `tag`, the tag of the task that
    /// pushes them.
    pub fn set_push_tag(&mut self, tag: u64) {
        self.push_tag = tag;
    }

    /// The tasks tagged `tag` were killed with their process: the blocking
    /// work of their cancelled ops, still waiting, is dropped without
    /// running, as the process's thread pool dies with it.
    pub fn forget_tagged(&mut self, tag: u64) {
        let mut ids: Vec<u64> = self
            .ops
            .iter()
            .filter(|(_, op)| op.tag == tag && op.cancelled.is_some())
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        for id in ids {
            let key = self.ops.get(&id).expect("op is pending").key.clone();
            self.cancel_with(key, false);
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
                tag: self.push_tag,
                cancelled: None,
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
        for (_, entry) in self.cancelled.drain(..) {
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

    /// Whether a [`poll`](Self::poll) now could do anything apart from
    /// polling the world: reap a closed placeholder, deliver a cancelled op's
    /// result, offer a fresh or woken op, hand out deferred blocking work, or
    /// take a wake from another thread. The world itself is the caller's to
    /// ask about.
    pub fn needs_poll(&self) -> bool {
        self.ctx.reap_due()
            || !self.cancelled.is_empty()
            || !self.fresh.is_empty()
            || !self.deferred.is_empty()
            || self.shared.notified.load(Ordering::Acquire)
            || !self.woken_is_empty()
    }

    fn woken_is_empty(&self) -> bool {
        !self.shared.has_woken.load(Ordering::Acquire)
            || self
                .shared
                .woken
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    /// Move the woken ids, if any, to the end of `ids`, in wake order.
    fn take_woken(&self, ids: &mut Vec<u64>) {
        if self.shared.has_woken.swap(false, Ordering::AcqRel) {
            ids.append(&mut self.shared.woken.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }

    /// Offer every fresh and woken op to the world once. Returns whether any
    /// op completed.
    fn run_round(&mut self) -> bool {
        let mut ids = std::mem::take(&mut self.round);
        ids.append(&mut self.fresh);
        self.take_woken(&mut ids);
        // Nothing to offer: an idle driver's round ends here.
        if ids.is_empty() {
            self.round = ids;
            return false;
        }
        self.seen.clear();
        let mut completed = false;
        for &id in &ids {
            if !self.seen.insert(id) {
                continue;
            }
            let Some(op) = self.ops.get(&id) else {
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

    /// Calls `hook` whenever this driver comes to need a poll from outside
    /// one of its own: its waker is woken, an op of it is woken, or an op is
    /// cancelled. Set once; returns whether this call set it.
    pub fn set_wake_hook(&self, hook: WakeHook) -> bool {
        self.shared.hook.0.set(hook).is_ok()
    }

    pub fn waker(&self) -> Waker {
        Waker::from(Arc::new(DriverWaker(self.shared.clone())))
    }

    pub fn set_defer_blocking(&mut self, defer: bool) {
        self.defer_blocking = defer;
    }

    pub fn take_blocking(&mut self) -> Option<BlockingJob> {
        let id = self.deferred.pop_front()?;
        let op = self.ops.get(&id).expect("a deferred op is pending");
        Some(BlockingJob {
            id,
            key: op.key.clone(),
        })
    }

    pub fn finish_blocking(&mut self, done: BlockingDone) {
        // Gone if the op was cancelled for good while its work ran. An op
        // cancelled with its work kept completes with `ECANCELED`: the result
        // is discarded, a panic too, as the thread pool does.
        if let Some(op) = self.ops.remove(&done.id) {
            let res = match op.cancelled {
                Some(_) => Err(io::Error::from_raw_os_error(libc::ECANCELED)),
                None => done.res,
            };
            Entry::new(op.key, res).notify();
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
        // may close its fds, which the world can see. The ops cancelled
        // already go after them, in the order of their cancels, as their
        // results waiting for the next poll do, without running blocking work
        // they kept; the world saw their cancels.
        let (mut live, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.ops)
            .into_iter()
            .partition(|(_, op)| op.cancelled.is_none());
        live.sort_unstable_by_key(|&(id, _)| id);
        for (id, op) in live {
            drop(op);
            self.ctx.world().cancel(OpId::new(id));
        }
        let mut cancelled: Vec<(u64, Option<Pending>, Option<Entry>)> = kept
            .into_iter()
            .map(|(_, op)| (op.cancelled.expect("kept"), Some(op), None))
            .chain(
                std::mem::take(&mut self.cancelled)
                    .into_iter()
                    .map(|(seq, entry)| (seq, None, Some(entry))),
            )
            .collect();
        cancelled.sort_unstable_by_key(|&(seq, ..)| seq);
        for (_, op, entry) in cancelled {
            drop(op);
            drop(entry);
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
/// read, not in the size of the buffers. A single data destination, the
/// common read, allocates nothing.
pub(crate) fn read_into<R>(
    data: &mut [&mut [MaybeUninit<u8>]],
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
    let (rest, tail) = scratch.split_at_mut(data_len);
    let control_scratch = &mut tail[..control_len];
    let mut one: [&mut [u8]; 1];
    let mut many: Vec<&mut [u8]>;
    let slices: &mut [&mut [u8]] = if data.len() == 1 {
        one = [rest];
        &mut one
    } else {
        many = Vec::with_capacity(data.len());
        let mut rest = rest;
        for d in data.iter() {
            let (head, next) = rest.split_at_mut(d.len());
            many.push(head);
            rest = next;
        }
        &mut many
    };
    let res = f(slices, control_scratch);
    if let Poll::Ready(Ok(r)) = &res {
        let (n, c) = filled(r);
        let mut left = n.min(data_len);
        for (dst, src) in data.iter_mut().zip(slices.iter_mut()) {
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
    read_into(&mut [dst], None, |b, _| f(&mut *b[0]), |n| (*n, 0)).map_ok(|n| n.min(cap))
}

/// [`read_into`] for a vectored buffer; the result is clamped to its
/// capacity.
pub(crate) fn read_bufs<T: IoVectoredBufMut + ?Sized>(
    buf: &mut T,
    f: impl FnOnce(&mut [&mut [u8]]) -> Poll<io::Result<usize>>,
) -> Poll<io::Result<usize>> {
    // `read_into` writes only initialized bytes into them.
    let mut dst: Vec<_> = buf.iter_uninit_slice().collect();
    let cap = dst.iter().map(|d| d.len()).sum::<usize>();
    read_into(&mut dst, None, |b, _| f(b), |n| (*n, 0)).map_ok(|n| n.min(cap))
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
