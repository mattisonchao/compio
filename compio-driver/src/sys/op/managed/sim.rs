use super::fallback::*;
use crate::{
    OpCode,
    sys::{driver::SimCx, prelude::*},
};

impl<S: AsFd> OpCode for ReadManagedAt<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        self.op.operate_sim(cx)
    }
}

impl<S: AsFd> OpCode for ReadManaged<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        self.op.operate_sim(cx)
    }
}

impl<S: AsFd> OpCode for RecvManaged<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        self.op.operate_sim(cx)
    }
}

impl<S: AsFd> OpCode for RecvFromManaged<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        self.op.operate_sim(cx)
    }
}

impl<C: IoBufMut, S: AsFd> OpCode for RecvMsgManaged<C, S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        self.op.operate_sim(cx)
    }
}

impl<S: AsFd> OpCode for RecvFromMulti<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let res = self.op.operate_sim(cx);
        if let Poll::Ready(Ok(n)) = &res {
            self.len = *n;
        }
        res
    }
}

impl<S: AsFd> OpCode for RecvMsgMulti<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        let res = self.op.operate_sim(cx);
        if let Poll::Ready(Ok(n)) = &res {
            self.len = *n;
        }
        res
    }
}
