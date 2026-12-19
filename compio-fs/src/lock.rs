//! Advisory file locks.

use std::io;

use crate::File;

/// Advisory locks, as `flock(2)`: a lock belongs to the open file, so two
/// opens of one path conflict even in the same process, and closing the
/// [`File`] releases it. A file holds at most one lock; taking another kind
/// converts it.
impl File {
    /// Takes an exclusive lock, waiting until no other open file holds a lock
    /// on the same file.
    pub async fn lock(&self) -> io::Result<()> {
        self.lock_impl(false, true).await.map(|_| ())
    }

    /// Takes a shared lock, waiting until no other open file holds an
    /// exclusive lock on the same file.
    pub async fn lock_shared(&self) -> io::Result<()> {
        self.lock_impl(true, true).await.map(|_| ())
    }

    /// Tries to take an exclusive lock without waiting. Returns `false` when
    /// another open file holds a lock on the same file.
    pub async fn try_lock(&self) -> io::Result<bool> {
        self.lock_impl(false, false).await
    }

    /// Tries to take a shared lock without waiting. Returns `false` when
    /// another open file holds an exclusive lock on the same file.
    pub async fn try_lock_shared(&self) -> io::Result<bool> {
        self.lock_impl(true, false).await
    }

    /// Releases the lock held through this file, if any.
    pub async fn unlock(&self) -> io::Result<()> {
        #[cfg(not(sim))]
        {
            self.inner.unlock()
        }
        #[cfg(sim)]
        {
            self.sim_call(|w, cx, h| w.unlock(cx, h)).await
        }
    }

    #[cfg(not(sim))]
    async fn lock_impl(&self, shared: bool, wait: bool) -> io::Result<bool> {
        use std::fs::TryLockError;

        if wait {
            let f = if shared {
                std::fs::File::lock_shared
            } else {
                std::fs::File::lock
            };
            crate::spawn_blocking_with(compio_driver::ToSharedFd::to_shared_fd(self), f).await?;
            return Ok(true);
        }
        let res = if shared {
            self.inner.try_lock_shared()
        } else {
            self.inner.try_lock()
        };
        match res {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    #[cfg(sim)]
    async fn lock_impl(&self, shared: bool, wait: bool) -> io::Result<bool> {
        use compio_driver::sim::LockKind;

        let kind = if shared {
            LockKind::Shared
        } else {
            LockKind::Exclusive
        };
        match self
            .sim_call(move |w, cx, h| w.lock(cx, h, kind, wait))
            .await
        {
            Ok(()) => Ok(true),
            Err(e) if !wait && e.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Call the simulation world with this file's handle, as an op.
    #[cfg(sim)]
    async fn sim_call(
        &self,
        mut f: impl FnMut(
            &dyn compio_driver::sim::SimWorld,
            &mut compio_driver::sim::OpCx<'_>,
            compio_driver::sim::SimHandle,
        ) -> std::task::Poll<io::Result<()>>
        + 'static,
    ) -> io::Result<()> {
        use std::os::fd::AsRawFd;

        use compio_driver::{
            ToSharedFd,
            sim::{self, WorldCall},
        };

        let h = sim::handle_of(self.as_raw_fd())?;
        // Keep the file open while the op is pending.
        let fd = self.to_shared_fd();
        let op = WorldCall::new(move |w: &dyn sim::SimWorld, cx: &mut sim::OpCx<'_>| {
            let _ = &fd;
            f(w, cx, h)
        });
        compio_runtime::submit(op).await.0.map(|_| ())
    }
}
