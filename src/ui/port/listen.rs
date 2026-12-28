//! Opening the UI's port, so that the link `torii ui` prints leads to torii.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::TcpListener;

/// As many as the standard library lets wait to be accepted on most systems.
const BACKLOG: i32 = 128;

/// Listens on `address`. The link names 127.0.0.1 when that is every address,
/// so torii must be the one that is reached there: it refuses a port another
/// program is already reached on there, which some systems let both have, and
/// `[::]` always takes IPv4 too, whatever the system's default is.
pub(super) async fn on(address: SocketAddr) -> io::Result<TcpListener> {
    if !address.ip().is_unspecified() {
        return TcpListener::bind(address).await;
    }
    // Closed again at once: these only find out whether the port is free there.
    // Port 0 is one that nothing has, picked by the system.
    if address.port() != 0 {
        for ip in [Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED] {
            drop(TcpListener::bind((ip, address.port())).await?);
        }
    }
    if address.is_ipv4() {
        return TcpListener::bind(address).await;
    }
    let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_only_v6(false)?;
    // As the standard library does, so that a port just closed can be opened.
    socket.set_reuse_address(true)?;
    socket.bind(&address.into())?;
    socket.listen(BACKLOG)?;
    socket.set_nonblocking(true)?;
    TcpListener::from_std(socket.into())
}
