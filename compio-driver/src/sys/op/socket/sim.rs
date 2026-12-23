use std::task::ready;

use crate::{
    OpCode,
    sys::{
        driver::{
            SimCx, handle, io_slices, read_buf, read_bufs, read_into, store_addr, uninit_of,
            uninit_of_vec,
        },
        op::*,
    },
};

impl OpCode for CreateSocket {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let (domain, ty) = (self.domain.as_raw() as i32, self.socket_type.as_raw() as i32);
        let protocol = self.protocol.map_or(0, |p| p.as_raw().get() as i32);
        let h = ready!(cx.call(|w, c| w.socket(c, domain, ty, protocol)))?;
        let fd = cx.ctx.new_fd(h)?;
        let raw = fd.as_raw_fd();
        self.opened_fd = Some(fd.into());
        Poll::Ready(Ok(raw as _))
    }
}

impl<S: AsFd> OpCode for Bind<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        ready!(cx.call(|w, c| w.bind(c, h, &self.addr)))?;
        Poll::Ready(Ok(0))
    }
}

impl<S: AsFd> OpCode for Listen<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        ready!(cx.call(|w, c| w.listen(c, h, self.backlog)))?;
        Poll::Ready(Ok(0))
    }
}

impl<S: AsFd> OpCode for ShutdownSocket<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        ready!(cx.call(|w, c| w.shutdown(c, h, self.how)))?;
        Poll::Ready(Ok(0))
    }
}

impl OpCode for CloseSocket {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        // SAFETY: the op runs once and the fd is not used afterwards.
        let fd = unsafe { ManuallyDrop::take(&mut self.fd) };
        cx.ctx.close_fd(fd);
        Poll::Ready(Ok(0))
    }
}

impl<S: AsFd> OpCode for Accept<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        let (accepted, addr) = ready!(cx.call(|w, c| w.accept(c, h)))?;
        let fd = cx.ctx.new_fd(accepted)?;
        let raw = fd.as_raw_fd();
        store_addr(&mut self.buffer, &mut self.addr_len, Some(addr));
        self.accepted_fd = Some(fd.into());
        Poll::Ready(Ok(raw as _))
    }
}

impl<S: AsFd> OpCode for Connect<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        ready!(cx.call(|w, c| w.connect(c, h, &self.addr)))?;
        Poll::Ready(Ok(0))
    }
}

impl<T: IoBufMut, S: AsFd> OpCode for Recv<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        let flags = self.flags;
        read_buf(&mut self.buffer, |buf| cx.call(|w, c| w.recv(c, h, buf, flags)))
    }
}

impl<T: IoVectoredBufMut, S: AsFd> OpCode for RecvVectored<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        let flags = self.flags;
        read_bufs(&mut self.buffer, |bufs| {
            cx.call(|w, c| w.recv_vectored(c, h, bufs, flags))
        })
    }
}

impl<T: IoBuf, S: AsFd> OpCode for Send<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        cx.call(|w, c| w.send(c, h, self.buffer.as_init(), self.flags))
    }
}

impl<T: IoVectoredBuf, S: AsFd> OpCode for SendVectored<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        let bufs = io_slices(&self.buffer);
        cx.call(|w, c| w.send_vectored(c, h, &bufs, self.flags))
    }
}

impl<T: IoBufMut, S: AsFd> OpCode for RecvFrom<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.header.fd)?;
        let dst = uninit_of(&mut self.buffer);
        let cap = dst.len();
        let flags = self.header.flags;
        let (n, addr) = ready!(read_into(
            &mut [dst],
            None,
            |b, _| cx.call(|w, c| w.recv_from(c, h, &mut *b[0], flags)),
            |(n, _)| (*n, 0),
        ))?;
        store_addr(&mut self.header.addr, &mut self.header.addr_len, addr);
        Poll::Ready(Ok(n.min(cap)))
    }
}

impl<T: IoVectoredBufMut, S: AsFd> OpCode for RecvFromVectored<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.header.fd)?;
        let mut dst = uninit_of_vec(&mut self.buffer);
        let cap = dst.iter().map(|d| d.len()).sum::<usize>();
        let flags = self.header.flags;
        let (n, addr) = ready!(read_into(
            &mut dst,
            None,
            |b, _| cx.call(|w, c| w.recv_from_vectored(c, h, b, flags)),
            |(n, _)| (*n, 0),
        ))?;
        store_addr(&mut self.header.addr, &mut self.header.addr_len, addr);
        Poll::Ready(Ok(n.min(cap)))
    }
}

impl<T: IoBuf, S: AsFd> OpCode for SendTo<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.header.fd)?;
        let header = &self.header;
        cx.call(|w, c| w.send_to(c, h, self.buffer.as_init(), &header.addr, header.flags))
    }
}

impl<T: IoVectoredBuf, S: AsFd> OpCode for SendToVectored<T, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.header.fd)?;
        let bufs = io_slices(&self.buffer);
        let header = &self.header;
        cx.call(|w, c| w.send_to_vectored(c, h, &bufs, &header.addr, header.flags))
    }
}

impl<T: IoVectoredBufMut, C: IoBufMut, S: AsFd> OpCode for RecvMsg<T, C, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.header.fd)?;
        let mut dst = uninit_of_vec(&mut self.buffer);
        let cap = dst.iter().map(|d| d.len()).sum::<usize>();
        let control = uninit_of(&mut self.control);
        let control_cap = control.len();
        let flags = self.header.flags;
        let meta = ready!(read_into(
            &mut dst,
            Some(control),
            |b, ctl| cx.call(|w, c| w.recv_msg(c, h, b, ctl, flags)),
            |m| (m.len, m.control_len),
        ))?;
        store_addr(&mut self.header.addr, &mut self.header.addr_len, meta.addr);
        self.control_len = meta.control_len.min(control_cap);
        self.return_flags = meta.flags;
        Poll::Ready(Ok(meta.len.min(cap)))
    }
}

impl<T: IoVectoredBuf, C: IoBuf, S: AsFd> OpCode for SendMsg<T, C, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let h = handle(cx, &self.fd)?;
        let bufs = io_slices(&self.buffer);
        let control = self.control.as_init();
        let addr = self.addr.as_ref();
        cx.call(|w, c| w.send_msg(c, h, &bufs, control, addr, self.flags))
    }
}
