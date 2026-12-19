#![cfg(all(unix, not(compio_sim)))]

use std::collections::BTreeMap;

#[compio_macros::test]
async fn lists_entries_with_types() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), b"x").unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::os::unix::fs::symlink("a", dir.path().join("link")).unwrap();

    let entries: BTreeMap<_, _> = compio_fs::read_dir(dir.path())
        .await
        .unwrap()
        .map(|e| {
            assert_eq!(e.path(), dir.path().join(e.file_name()));
            (e.file_name().into_string().unwrap(), e.file_type())
        })
        .collect();
    assert_eq!(entries.keys().collect::<Vec<_>>(), ["a", "link", "sub"]);
    assert!(entries["a"].is_file());
    assert!(entries["sub"].is_dir());
    assert!(entries["link"].is_symlink());
}

#[compio_macros::test]
async fn missing_dir_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let err = compio_fs::read_dir(dir.path().join("nope"))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}
