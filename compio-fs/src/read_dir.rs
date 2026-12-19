//! Listing a directory.

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use crate::FileType;

/// An entry of a directory, returned by [`read_dir`].
#[derive(Debug, Clone)]
pub struct DirEntry {
    path: PathBuf,
    file_name: OsString,
    file_type: FileType,
}

impl DirEntry {
    /// The full path of the entry: the listed directory joined with
    /// [`file_name`](Self::file_name).
    pub fn path(&self) -> PathBuf {
        self.path.clone()
    }

    /// The file name of the entry, without the directory.
    pub fn file_name(&self) -> OsString {
        self.file_name.clone()
    }

    /// The type of the entry. Symlinks are not followed.
    pub fn file_type(&self) -> FileType {
        self.file_type
    }
}

/// The entries of a directory, returned by [`read_dir`].
///
/// The directory is read in full when [`read_dir`] completes. The order of
/// the entries is unspecified, and `.` and `..` are not included.
#[derive(Debug)]
pub struct ReadDir {
    entries: std::vec::IntoIter<DirEntry>,
}

impl Iterator for ReadDir {
    type Item = DirEntry;

    fn next(&mut self) -> Option<DirEntry> {
        self.entries.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }
}

impl ExactSizeIterator for ReadDir {}

/// Returns the entries of the directory at `path`.
///
/// The listing runs on the blocking pool, as [`std::fs::read_dir`].
#[cfg(not(sim))]
pub async fn read_dir(path: impl AsRef<Path>) -> io::Result<ReadDir> {
    let dir = path.as_ref().to_path_buf();
    let entries = crate::spawn_blocking_named("fs::read_dir", move || {
        std::fs::read_dir(&dir)?
            .map(|entry| {
                let entry = entry?;
                Ok(DirEntry {
                    path: entry.path(),
                    file_name: entry.file_name(),
                    file_type: FileType::from_std(entry.file_type()?),
                })
            })
            .collect::<io::Result<Vec<_>>>()
    })
    .await?;
    Ok(ReadDir {
        entries: entries.into_iter(),
    })
}

/// Returns the entries of the directory at `path`.
///
/// The simulation world lists its own file system.
#[cfg(sim)]
pub async fn read_dir(path: impl AsRef<Path>) -> io::Result<ReadDir> {
    use compio_buf::{BufResult, IntoInner};
    use compio_driver::sim::{OpCx, SimWorld, WorldCall};

    let dir = path.as_ref().to_path_buf();
    let cpath = crate::path_string(&dir)?;
    let op =
        WorldCall::new(move |w: &dyn SimWorld, cx: &mut OpCx<'_>| w.read_dir(cx, None, &cpath));
    let BufResult(res, op) = compio_runtime::submit(op).await;
    res?;
    let entries = op
        .into_inner()
        .unwrap_or_default()
        .into_iter()
        .map(|e| DirEntry {
            path: dir.join(&e.name),
            file_name: e.name,
            file_type: FileType::from_mode(e.file_type),
        })
        .collect::<Vec<_>>();
    Ok(ReadDir {
        entries: entries.into_iter(),
    })
}
