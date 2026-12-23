use crate::{
    OpCode,
    sys::{driver::SimCx, op::*},
};

// Blocking work runs on the simulation thread. By default it runs inline, when
// the driver reaches the op in its ready queue. A driver that defers blocking
// work hands it out instead, to run once the driver is no longer borrowed (see
// `Proactor::take_blocking`).

impl<D, F> OpCode for Asyncify<F, D>
where
    D: std::marker::Send + 'static,
    F: (FnOnce() -> BufResult<usize, D>) + std::marker::Send + 'static,
{
    type Control = ();

    fn is_blocking_sim(&self) -> bool {
        true
    }

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        if cx.defer_blocking() {
            return Poll::Pending;
        }
        Poll::Ready(self.run_blocking_sim())
    }

    fn run_blocking_sim(&mut self) -> io::Result<usize> {
        let f = self
            .f
            .take()
            .expect("the operate method could only be called once");
        let BufResult(res, data) = f();
        self.data = Some(data);
        res
    }
}

impl<S, D, F> OpCode for AsyncifyFd<S, F, D>
where
    S: std::marker::Sync,
    D: std::marker::Send + 'static,
    F: (FnOnce(&S) -> BufResult<usize, D>) + std::marker::Send + 'static,
{
    type Control = ();

    fn is_blocking_sim(&self) -> bool {
        true
    }

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        if cx.defer_blocking() {
            return Poll::Pending;
        }
        Poll::Ready(self.run_blocking_sim())
    }

    fn run_blocking_sim(&mut self) -> io::Result<usize> {
        let f = self
            .f
            .take()
            .expect("the operate method could only be called once");
        let BufResult(res, data) = f(&self.fd);
        self.data = Some(data);
        res
    }
}

impl<S1, S2, D, F> OpCode for AsyncifyFd2<S1, S2, F, D>
where
    S1: std::marker::Sync,
    S2: std::marker::Sync,
    D: std::marker::Send + 'static,
    F: (FnOnce(&S1, &S2) -> BufResult<usize, D>) + std::marker::Send + 'static,
{
    type Control = ();

    fn is_blocking_sim(&self) -> bool {
        true
    }

    fn operate_sim(&mut self, cx: &SimCx<'_, '_>) -> Poll<io::Result<usize>> {
        if cx.defer_blocking() {
            return Poll::Pending;
        }
        Poll::Ready(self.run_blocking_sim())
    }

    fn run_blocking_sim(&mut self) -> io::Result<usize> {
        let f = self
            .f
            .take()
            .expect("the operate method could only be called once");
        let BufResult(res, data) = f(&self.fd1, &self.fd2);
        self.data = Some(data);
        res
    }
}
