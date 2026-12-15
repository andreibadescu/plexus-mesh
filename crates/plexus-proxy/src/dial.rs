//! Opening upstream connections, optionally from a given source address.

use std::net::{IpAddr, SocketAddr};

use tokio::net::{TcpSocket, TcpStream};

/// Where the connections a proxy state opens come from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Source {
    /// Bind to this address before connecting; `None` lets the kernel choose,
    /// as a sidecar does.
    pub ip: Option<IpAddr>,
}

impl Source {
    pub fn from_ip(ip: IpAddr) -> Self {
        Self { ip: Some(ip) }
    }
}

/// Connect to `dst` from `source`.
pub async fn connect(source: Source, dst: SocketAddr) -> std::io::Result<TcpStream> {
    let Some(ip) = source.ip else {
        return TcpStream::connect(dst).await;
    };
    let socket = if dst.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket.bind(SocketAddr::new(ip, 0))?;
    socket.connect(dst).await
}
