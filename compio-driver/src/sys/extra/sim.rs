/// Extra data for an operation on the simulation driver.
#[derive(Debug)]
pub(in crate::sys) struct Extra {
    op_id: u64,
}

pub(in crate::sys) use Extra as SimExtra;

impl Extra {
    pub fn new() -> Self {
        Self { op_id: 0 }
    }

    pub fn op_id(&self) -> u64 {
        self.op_id
    }

    pub fn set_op_id(&mut self, id: u64) {
        self.op_id = id;
    }
}
