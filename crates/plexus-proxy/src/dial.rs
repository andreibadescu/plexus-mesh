//! Opening upstream connections, optionally from a given source address, and
//! transparent listeners.

use std::net::{IpAddr, SocketAddr};

use socket2::{Domain, Protocol, SockRef, Socket, Type};
use tokio::net::{TcpListener, TcpSocket, TcpStream};

/// Where the connections a proxy state opens come from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Source {
    /// Bind to this address before connecting; `None` lets the kernel choose,
    /// as a sidecar does.
    pub ip: Option<IpAddr>,
    /// Bind with `IP_TRANSPARENT`, so that the address may belong to another
    /// host, such as a pod a node proxy acts for. Needs `CAP_NET_ADMIN`.
    pub transparent: bool,
}

impl Source {
    pub fn from_ip(ip: IpAddr) -> Self {
        Self {
            ip: Some(ip),
            transparent: false,
        }
    }

    /// `from_ip`, transparent when `transparent` is set.
    pub fn bound(ip: IpAddr, transparent: bool) -> Self {
        Self {
            ip: Some(ip),
            transparent,
        }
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
    if source.transparent {
        set_transparent(&SockRef::from(&socket), ip)?;
    }
    socket.bind(SocketAddr::new(ip, 0))?;
    socket.connect(dst).await
}

fn set_transparent(socket: &SockRef<'_>, ip: IpAddr) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        if ip.is_ipv4() {
            socket.set_ip_transparent_v4(true)
        } else {
            socket.set_ip_transparent_v6(true)
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (socket, ip);
        Err(std::io::Error::other("transparent sockets need Linux"))
    }
}

/// A listener on `addr`. A transparent one accepts connections for any
/// address that the node's rules deliver to it (TPROXY), and reports that
/// address as each connection's local address.
pub fn listen(addr: SocketAddr, transparent: bool) -> std::io::Result<TcpListener> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    socket.set_reuse_address(true)?;
    if transparent {
        set_transparent(&SockRef::from(&socket), addr.ip())?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    socket.listen(1024)?;
    TcpListener::from_std(socket.into())
}
