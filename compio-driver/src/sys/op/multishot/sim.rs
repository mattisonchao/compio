use crate::{
    OpCode,
    sys::{driver::SimCx, op::*},
};

/// Accept multiple connections.
///
/// The simulation driver accepts one connection per submission.
pub struct AcceptMulti<S> {
    pub(crate) op: Accept<S>,
}

impl<S> AcceptMulti<S> {
    /// Create [`AcceptMulti`].
    pub fn new(fd: S) -> Self {
        Self {
            op: Accept::new(fd),
        }
    }
}

impl<S> IntoInner for AcceptMulti<S> {
    type Inner = Socket2;

    fn into_inner(self) -> Self::Inner {
        self.op.into_inner().0
    }
}

impl<S: AsFd> OpCode for AcceptMulti<S> {
    type Control = ();

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        self.op.operate_sim(cx)
    }
}
