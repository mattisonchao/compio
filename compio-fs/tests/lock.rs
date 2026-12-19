#![cfg(all(unix, not(compio_sim)))]

use std::time::Duration;

use compio_fs::{File, OpenOptions};

async fn open(path: &std::path::Path) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(path)
        .await
        .unwrap()
}

#[compio_macros::test]
async fn two_opens_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let a = open(&path).await;
    let b = open(&path).await;

    assert!(a.try_lock().await.unwrap());
    assert!(!b.try_lock().await.unwrap());
    assert!(!b.try_lock_shared().await.unwrap());
    a.unlock().await.unwrap();
    assert!(b.try_lock_shared().await.unwrap());
    assert!(a.try_lock_shared().await.unwrap());
    assert!(!open(&path).await.try_lock().await.unwrap());
}

#[compio_macros::test]
async fn closing_releases() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let a = open(&path).await;
    a.lock().await.unwrap();
    let b = open(&path).await;
    assert!(!b.try_lock().await.unwrap());
    a.close().await.unwrap();
    assert!(b.try_lock().await.unwrap());
}

#[compio_macros::test]
async fn blocking_lock_waits_for_unlock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let a = open(&path).await;
    a.lock().await.unwrap();
    let b = open(&path).await;
    let waiter = compio_runtime::spawn(async move {
        b.lock().await.unwrap();
        b
    });
    compio_runtime::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiter.is_finished());
    a.unlock().await.unwrap();
    let b = waiter.await.unwrap();
    assert!(!a.try_lock().await.unwrap());
    drop(b);
}
