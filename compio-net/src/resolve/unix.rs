use std::{io, net::SocketAddr};

#[cfg(not(compio_sim))]
pub async fn resolve_sock_addrs(
    host: &str,
    port: u16,
) -> io::Result<std::vec::IntoIter<SocketAddr>> {
    use std::net::ToSocketAddrs;

    use compio_runtime::{ResumeUnwind, SpawnMeta};

    let host = host.to_string();
    // Name the task: its location points here rather than into the code that
    // asked for the address, since this is an `async fn`.
    let meta = SpawnMeta::capture().named("resolve");
    compio_runtime::spawn_blocking_at(move || (host, port).to_socket_addrs(), meta)
        .await
        .resume_unwind()
        .expect("shouldn't be cancelled")
}

/// The simulation world keeps its own name registry.
#[cfg(compio_sim)]
pub async fn resolve_sock_addrs(
    host: &str,
    port: u16,
) -> io::Result<std::vec::IntoIter<SocketAddr>> {
    compio_driver::sim::with_world(|w| w.resolve(host, port)).map(Vec::into_iter)
}
