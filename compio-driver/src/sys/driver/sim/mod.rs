use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    Callback, Dispatchable, Entry, Oneshot, SpawnHandle,
    panic::catch_unwind_io,
    sim::{Context, OpCx, OpId, current_or_err},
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
}

/// What an [`OpCode`] needs to reach the world.
#[doc(hidden)]
pub struct SimCx<'a, 'b> {
    pub(crate) ctx: &'a Context,
    pub(crate) cx: RefCell<OpCx<'b>>,
}

impl<'b> SimCx<'_, 'b> {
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

    unsafe fn set_result(&mut self, _: &io::Result<usize>, _: &crate::Extra);
}

impl<T: OpCode> Carry for Carrier<T> {
    fn operate(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        self.as_sim().operate_sim(cx)
    }

    unsafe fn set_result(&mut self, _: &io::Result<usize>, _: &crate::Extra) {}
}

type Job = Box<dyn FnOnce()>;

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
}

/// The simulation driver: forwards every operation to the thread's
/// [`SimWorld`](crate::sim::SimWorld).
pub(crate) struct Driver {
    ctx: Rc<Context>,
    shared: Arc<Shared>,
    ops: BTreeMap<u64, Pending>,
    // Ops pushed and not offered to the world yet, in push order.
    fresh: Vec<u64>,
    // Results of cancelled ops, delivered in the next poll.
    cancelled: Vec<Entry>,
    blocking: RefCell<Vec<Job>>,
}

impl Driver {
    pub fn new(_: &ProactorBuilder) -> io::Result<Self> {
        Ok(Self {
            ctx: current_or_err()?,
            shared: Arc::default(),
            ops: BTreeMap::new(),
            fresh: Vec::new(),
            cancelled: Vec::new(),
            blocking: RefCell::new(Vec::new()),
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
        let id = key.borrow().extra().0.op_id();
        if let Some(op) = self.ops.remove(&id) {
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
        self.ops.insert(id, Pending { key, waker });
        self.fresh.push(id);
        Poll::Pending
    }

    pub fn flush(&mut self) -> bool {
        self.shared.notified.load(Ordering::Acquire)
    }

    pub fn poll(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        instrument!(compio_log::Level::TRACE, "poll", ?timeout);
        self.ctx.reap()?;
        let mut busy = self.run_blocking();
        for entry in self.cancelled.drain(..) {
            entry.notify();
            busy = true;
        }
        busy |= self.run_round();
        busy |= !self.fresh.is_empty()
            || self.shared.notified.swap(false, Ordering::AcqRel)
            || !self.woken_is_empty()
            || !self.blocking.borrow().is_empty();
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

    /// Run the closures given to `dispatch_blocking` so far, in order.
    fn run_blocking(&self) -> bool {
        let jobs = std::mem::take(&mut *self.blocking.borrow_mut());
        let ran = !jobs.is_empty();
        for job in jobs {
            job();
        }
        ran
    }

    /// Offer every fresh and woken op to the world once. Returns whether any
    /// op completed.
    fn run_round(&mut self) -> bool {
        let mut ids = std::mem::take(&mut self.fresh);
        ids.append(&mut self.shared.woken.lock().unwrap_or_else(|e| e.into_inner()));
        let mut seen = HashSet::with_capacity(ids.len());
        let mut completed = false;
        for id in ids {
            if !seen.insert(id) {
                continue;
            }
            let Some(op) = self.ops.get(&id) else {
                continue;
            };
            let cx = SimCx {
                ctx: &self.ctx,
                cx: RefCell::new(OpCx::new(OpId::new(id), &op.waker)),
            };
            let res = {
                let mut raw = op.key.borrow();
                catch_unwind_io(AssertUnwindSafe(|| match raw.carrier.operate(&cx) {
                    Poll::Ready(res) => res.map(Some),
                    Poll::Pending => Ok(None),
                }))
            };
            let res = match res {
                Ok(None) => continue,
                Ok(Some(n)) => Ok(n),
                Err(e) => Err(e),
            };
            let op = self.ops.remove(&id).expect("op is pending");
            Entry::new(op.key, res).notify();
            completed = true;
        }
        completed
    }

    pub fn waker(&self) -> Waker {
        Waker::from(Arc::new(DriverWaker(self.shared.clone())))
    }

    pub fn dispatch_blocking<D: Dispatchable>(&self, task: D) -> SpawnHandle<D::Output> {
        let (handle, callback) = Oneshot.prepare::<D::Output>();
        self.blocking.borrow_mut().push(Box::new(move || {
            let result = catch_unwind(AssertUnwindSafe(|| task.run()));
            callback(result);
        }));
        handle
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
        for id in std::mem::take(&mut self.ops).into_keys() {
            self.ctx.world().cancel(OpId::new(id));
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

/// The whole capacity of a vectored buffer, zero-filled.
pub(crate) fn uninit_slices<T: IoVectoredBufMut + ?Sized>(buf: &mut T) -> Vec<&mut [u8]> {
    // SAFETY: only initialized bytes are written: `init_buf` fills every byte.
    unsafe { buf.iter_uninit_slice() }
        .map(crate::sim::init_buf)
        .collect()
}

/// The whole capacity of a buffer, zero-filled.
pub(crate) fn uninit_slice<T: IoBufMut + ?Sized>(buf: &mut T) -> &mut [u8] {
    // SAFETY: only initialized bytes are written: `init_buf` fills every byte.
    crate::sim::init_buf(unsafe { buf.as_uninit() })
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
