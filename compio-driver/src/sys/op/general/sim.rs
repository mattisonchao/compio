use crate::{
    OpCode,
    sim::{first, first_mut, unsupported},
    sys::{
        driver::{SimCx, handle, io_slices, read_buf, read_bufs},
        op::*,
    },
};

impl<T: IoBufMut, S: AsFd> OpCode for ReadAt<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        let offset = self.offset;
        read_buf(&mut self.buffer, |buf| cx.call(|w, c| w.read_at(c, h, offset, buf)))
    }
}

impl<T: IoVectoredBufMut, S: AsFd> OpCode for ReadVectoredAt<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        let offset = self.offset;
        read_bufs(&mut self.buffer, |bufs| {
            cx.call(|w, c| w.read_vectored_at(c, h, offset, bufs))
        })
    }
}

impl<T: IoBuf, S: AsFd> OpCode for WriteAt<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        cx.call(|w, c| w.write_at(c, h, self.offset, self.buffer.as_init()))
    }
}

impl<T: IoVectoredBuf, S: AsFd> OpCode for WriteVectoredAt<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        let bufs = io_slices(&self.buffer);
        cx.call(|w, c| w.write_vectored_at(c, h, self.offset, &bufs))
    }
}

impl<T: IoBufMut, S: AsFd> OpCode for Read<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        read_buf(&mut self.buffer, |buf| cx.call(|w, c| w.read(c, h, buf)))
    }
}

impl<T: IoVectoredBufMut, S: AsFd> OpCode for ReadVectored<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        read_bufs(&mut self.buffer, |bufs| {
            cx.call(|w, c| w.read(c, h, first_mut(bufs)))
        })
    }
}

impl<T: IoBuf, S: AsFd> OpCode for Write<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        cx.call(|w, c| w.write(c, h, self.buffer.as_init()))
    }
}

impl<T: IoVectoredBuf, S: AsFd> OpCode for WriteVectored<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        let bufs = io_slices(&self.buffer);
        cx.call(|w, c| w.write(c, h, first(&bufs)))
    }
}

impl<S: AsFd> OpCode for PollOnce<S> {
    type Control = ();

    fn operate_sim(&mut self, _: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(unsupported()))
    }
}

impl OpCode for Pipe {
    type Control = ();

    fn operate_sim(&mut self, _: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(unsupported()))
    }
}

impl<F, T> OpCode for crate::sim::WorldCall<F, T>
where
    F: FnMut(&dyn crate::sim::SimWorld, &mut crate::sim::OpCx<'_>) -> Poll<io::Result<T>>,
{
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        cx.call(|w, c| self.call(w, c))
    }
}
