//! `sim::new_socket` without an installed world fails and opens no fd. It is
//! the only test in this binary, so no other test opens fds meanwhile.
#![cfg(all(compio_sim, target_os = "linux"))]

use compio_driver::sim;

fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

#[test]
fn new_socket_without_world() {
    assert!(sim::world().is_none());
    let before = open_fds();
    let err = sim::new_socket(libc::AF_INET, libc::SOCK_STREAM, 0).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
    assert_eq!(open_fds(), before);

    let err = sim::bind_now(
        0,
        &"127.0.0.1:1"
            .parse::<std::net::SocketAddr>()
            .unwrap()
            .into(),
    )
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
    assert!(sim::listen_now(0, 1).is_err());
}
