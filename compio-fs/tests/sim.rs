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
    locks: RefCell<Vec<String>>,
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

    fn read_dir(
        &self,
        _: &mut OpCx<'_>,
        dir: Option<SimHandle>,
        path: &CStr,
    ) -> Poll<io::Result<Vec<sim::SimDirEntry>>> {
        assert_eq!((dir, path), (None, c"/data"));
        Poll::Ready(Ok(vec![
            sim::SimDirEntry {
                name: "a".into(),
                file_type: libc::S_IFREG,
                ino: 3,
            },
            sim::SimDirEntry {
                name: "sub".into(),
                file_type: libc::S_IFDIR,
                ino: 4,
            },
        ]))
    }

    fn lock(
        &self,
        _: &mut OpCx<'_>,
        h: SimHandle,
        kind: sim::LockKind,
        wait: bool,
    ) -> Poll<io::Result<()>> {
        self.locks
            .borrow_mut()
            .push(format!("{} {kind:?} {wait}", h.get()));
        if self.locks.borrow().len() > 1 && !wait {
            return Poll::Ready(Err(io::ErrorKind::WouldBlock.into()));
        }
        Poll::Ready(Ok(()))
    }

    fn unlock(&self, _: &mut OpCx<'_>, h: SimHandle) -> Poll<io::Result<()>> {
        self.locks.borrow_mut().push(format!("{} unlock", h.get()));
        Poll::Ready(Ok(()))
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

#[test]
fn read_dir_and_locks() {
    let world = Rc::new(World::default());
    let _guard = sim::install(world.clone()).unwrap();
    Runtime::new().unwrap().block_on(async {
        let entries: Vec<_> = compio_fs::read_dir("/data")
            .await
            .unwrap()
            .map(|e| (e.path(), e.file_type().is_dir()))
            .collect();
        assert_eq!(
            entries,
            vec![("/data/a".into(), false), ("/data/sub".into(), true)]
        );

        let file = File::create("/data/a").await.unwrap();
        file.lock().await.unwrap();
        assert!(!file.try_lock_shared().await.unwrap());
        file.unlock().await.unwrap();
    });
    assert_eq!(
        *world.locks.borrow(),
        vec!["7 Exclusive true", "7 Shared false", "7 unlock"]
    );
}
