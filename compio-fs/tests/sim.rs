//! compio-fs calls that bypass the driver go to the simulation world under
//! `--cfg compio_sim`.
#![cfg(all(compio_sim, target_os = "linux"))]

use std::{
    cell::RefCell,
    ffi::{CStr, CString},
    io,
    os::unix::fs::PermissionsExt,
    rc::Rc,
    task::Poll,
    time::Duration,
};

use compio_driver::{
    op::{FileAttr, Mode, OFlags},
    sim::{self, OpCx, SimHandle, SimWorld},
};
use compio_fs::{File, Permissions};
use compio_runtime::Runtime;

#[derive(Default)]
struct World {
    modes: RefCell<Vec<(Option<u64>, CString, u32)>>,
}

impl SimWorld for World {
    fn poll(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn open(
        &self,
        _: &mut OpCx<'_>,
        _: Option<SimHandle>,
        path: &CStr,
        _: OFlags,
        mode: Mode,
    ) -> Poll<io::Result<SimHandle>> {
        self.modes
            .borrow_mut()
            .push((None, path.to_owned(), mode.as_raw_mode()));
        Poll::Ready(Ok(SimHandle::new(7)))
    }

    fn stat(&self, _: &mut OpCx<'_>, _: SimHandle) -> Poll<io::Result<FileAttr>> {
        // SAFETY: `stat` is plain data; all zeroes is a valid value.
        let mut stat: compio_driver::op::Stat = unsafe { std::mem::zeroed() };
        stat.st_mode = libc::S_IFREG | 0o640;
        stat.st_size = 3;
        Poll::Ready(Ok(FileAttr::from_stat(stat)))
    }

    fn set_permissions(&self, dir: Option<SimHandle>, path: &CStr, mode: u32) -> io::Result<()> {
        self.modes
            .borrow_mut()
            .push((dir.map(SimHandle::get), path.to_owned(), mode));
        Ok(())
    }

    fn set_file_permissions(&self, h: SimHandle, mode: u32) -> io::Result<()> {
        self.modes
            .borrow_mut()
            .push((Some(h.get()), CString::default(), mode));
        Ok(())
    }
}

#[test]
fn permissions_and_metadata() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    Runtime::new().unwrap().block_on(async {
        compio_fs::set_permissions("/data/a", Permissions::from_mode(0o600))
            .await
            .unwrap();
        let file = File::create("/data/b").await.unwrap();
        file.set_permissions(Permissions::from_mode(0o644))
            .await
            .unwrap();
        let meta = file.metadata().await.unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.len(), 3);
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
    });
    assert_eq!(
        *world.modes.borrow(),
        vec![
            (None, c"/data/a".to_owned(), 0o600),
            (None, c"/data/b".to_owned(), 0o666),
            (Some(7), CString::default(), 0o644),
        ]
    );
}
