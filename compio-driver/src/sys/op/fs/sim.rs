use std::task::ready;

use crate::{
    OpCode,
    sim::unsupported,
    sys::{
        driver::{SimCx, dir, handle},
        op::*,
        prelude::*,
    },
};

impl<S: AsFd> OpCode for Sync<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        ready!(cx.call(|w, c| w.sync(c, h, self.datasync)))?;
        Poll::Ready(Ok(0))
    }
}

impl<S: AsFd> OpCode for Unlink<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let d = dir(cx, &self.dirfd)?;
        ready!(cx.call(|w, c| w.unlink(c, d, &self.path, self.dir)))?;
        Poll::Ready(Ok(0))
    }
}

impl<S: AsFd> OpCode for CreateDir<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let d = dir(cx, &self.dirfd)?;
        ready!(cx.call(|w, c| w.mkdir(c, d, &self.path, self.mode)))?;
        Poll::Ready(Ok(0))
    }
}

impl<S1: AsFd, S2: AsFd> OpCode for Rename<S1, S2> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let old = dir(cx, &self.old_dirfd)?;
        let new = dir(cx, &self.new_dirfd)?;
        ready!(cx.call(|w, c| w.rename(c, old, &self.old_path, new, &self.new_path)))?;
        Poll::Ready(Ok(0))
    }
}

impl<S: AsFd> OpCode for Symlink<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let d = dir(cx, &self.dirfd)?;
        ready!(cx.call(|w, c| w.symlink(c, &self.source, d, &self.target)))?;
        Poll::Ready(Ok(0))
    }
}

impl<S1: AsFd, S2: AsFd> OpCode for HardLink<S1, S2> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let src = dir(cx, &self.source_dirfd)?;
        let dst = dir(cx, &self.target_dirfd)?;
        ready!(cx.call(|w, c| w.hard_link(c, src, &self.source, dst, &self.target)))?;
        Poll::Ready(Ok(0))
    }
}

impl<S: AsFd> OpCode for OpenFile<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let d = dir(cx, &self.dirfd)?;
        let h = ready!(cx.call(|w, c| w.open(c, d, &self.path, self.flags, self.mode)))?;
        let fd = cx.ctx.new_fd(h)?;
        let raw = fd.as_raw_fd();
        self.opened_fd = Some(fd);
        Poll::Ready(Ok(raw as _))
    }
}

impl OpCode for CloseFile {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        // SAFETY: the op runs once and the fd is not used afterwards.
        let fd = unsafe { ManuallyDrop::take(&mut self.fd) };
        cx.ctx.close_fd(fd);
        Poll::Ready(Ok(0))
    }
}

impl<T: IoBufMut> OpCode for GetXattr<T> {
    type Control = ();

    fn operate_sim(&mut self, _: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(unsupported()))
    }
}

impl<S: AsFd, T: IoBufMut> OpCode for FGetXattr<S, T> {
    type Control = ();

    fn operate_sim(&mut self, _: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(unsupported()))
    }
}

impl<S: AsFd> OpCode for TruncateFile<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        ready!(cx.call(|w, c| w.truncate(c, h, self.size)))?;
        Poll::Ready(Ok(0))
    }
}

impl<S1: AsFd, S2: AsFd> OpCode for Splice<S1, S2> {
    type Control = ();

    fn operate_sim(&mut self, _: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(unsupported()))
    }
}

/// Get metadata of an opened file.
pub struct FileStat<S> {
    pub(crate) fd: S,
    pub(crate) stat: Option<FileAttr>,
}

impl<S> FileStat<S> {
    /// Create [`FileStat`].
    pub fn new(fd: S) -> Self {
        Self { fd, stat: None }
    }
}

impl<S: AsFd> OpCode for FileStat<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        self.stat = Some(ready!(cx.call(|w, c| w.stat(c, h)))?);
        Poll::Ready(Ok(0))
    }
}

impl<S> IntoInner for FileStat<S> {
    type Inner = FileAttr;

    fn into_inner(self) -> Self::Inner {
        self.stat.expect("file not stat-ed")
    }
}

/// Get metadata from path.
pub struct PathStat<S: AsFd> {
    pub(crate) dirfd: S,
    pub(crate) path: CString,
    pub(crate) follow_symlink: bool,
    pub(crate) stat: Option<FileAttr>,
}

impl<S: AsFd> PathStat<S> {
    /// Create [`PathStat`].
    pub fn new(dirfd: S, path: CString, follow_symlink: bool) -> Self {
        Self {
            dirfd,
            path,
            follow_symlink,
            stat: None,
        }
    }
}

impl<S: AsFd> OpCode for PathStat<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let d = dir(cx, &self.dirfd)?;
        let follow = self.follow_symlink;
        self.stat = Some(ready!(
            cx.call(|w, c| w.path_stat(c, d, &self.path, follow))
        )?);
        Poll::Ready(Ok(0))
    }
}

impl<S: AsFd> IntoInner for PathStat<S> {
    type Inner = FileAttr;

    fn into_inner(self) -> Self::Inner {
        self.stat.expect("path not stat-ed")
    }
}
