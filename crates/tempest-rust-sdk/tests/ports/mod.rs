//! Ports of tests that nobody else can be given.
//!
//! A port bound on `0`, read and released goes back to the system, which
//! hands it to the next process that asks: the server of another test then
//! answers where a refused connection was expected.
#![allow(dead_code)]

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::LazyLock;

use tokio::net::TcpSocket;

/// Bound for as long as the process runs, and never listening.
static HELD: LazyLock<TcpSocket> = LazyLock::new(|| {
    let socket: TcpSocket = TcpSocket::new_v4().expect("a socket");
    socket
        .bind((Ipv4Addr::LOCALHOST, 0).into())
        .expect("a free port");
    socket
});

/// A loopback port that refuses every connection while the tests run.
///
/// A fixed one such as `1` is not refused everywhere: WSL with mirrored
/// networking sends it to Windows, where the connection times out.
pub fn closed_port() -> u16 {
    HELD.local_addr().expect("an address").port()
}

/// Where [`reserve`] looks: below the range the system hands out.
const RESERVABLE: std::ops::Range<u16> = 20_000..30_000;

/// A port of `host` for a server that has to bind it by number.
///
/// The socket holds the port without listening. It is taken alone, so two
/// callers never hold the same one, and only then does it allow a server
/// that sets `SO_REUSEADDR` to listen on it. Keep it until the server is up.
pub fn reserve(host: Ipv4Addr) -> (TcpSocket, SocketAddr) {
    let span: u32 = u32::from(RESERVABLE.end - RESERVABLE.start);
    let first: u32 = std::process::id() % span;
    for step in 0..span {
        let offset: u16 = u16::try_from((first + step) % span).expect("in the range");
        let address: SocketAddr = (host, RESERVABLE.start + offset).into();
        let socket: TcpSocket = TcpSocket::new_v4().expect("a socket");
        if socket.bind(address).is_ok() {
            socket.set_reuseaddr(true).expect("the option is set");
            return (socket, address);
        }
    }
    panic!("every port of {RESERVABLE:?} is taken");
}
