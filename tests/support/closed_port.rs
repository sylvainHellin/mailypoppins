//! A localhost port nothing listens on, held for as long as a test needs it
//! (PERSO-342).
//!
//! The guard is a socket bound to a free port, without `SO_REUSEADDR`, and
//! connected out to a throwaway listener of its own. Being bound, it is never
//! handed to another bind of port 0, in this process or another, for as long
//! as it lives. Being connected, it has a peer, so a connect from anyone else
//! finds no socket waiting on the port and the kernel answers the SYN with a
//! reset: refused at once.
//!
//! The connection is what makes the refusal immediate on macOS. A socket
//! bound and left unconnected, the guard's first form, is refused at once on
//! Linux, but macOS matches the SYN to it and drops it, so the connect waited
//! out the client's own timeout ("did not answer in time") instead of being
//! refused. Connecting the socket to itself, the obvious way to give it a
//! peer, is `EINVAL` on macOS.
//!
//! The pattern it replaces, a listener bound, its port read and the listener
//! dropped, frees the port for the next bind of port 0: a fake server of a
//! test running beside it, which then answered the connect the test expected
//! refused and took its message.
//!
//! A test that needs a port free for a later bind is a different pattern and
//! does not use this guard. The library's unit tests include this file by
//! path, and test the guard there once rather than in every suite that
//! declares `mod support;`.

#![allow(dead_code)]

use std::net::{SocketAddr, TcpListener, TcpStream};

use socket2::{Domain, Protocol, Socket, Type};

/// A bound socket on `127.0.0.1`, connected to a peer of its own: its port
/// refuses every other connect until the guard is dropped.
pub struct ClosedPort {
    /// Held only to keep the port bound and connected: the guard and the end
    /// its listener accepted.
    _link: (TcpStream, TcpStream),
    addr: SocketAddr,
}

impl ClosedPort {
    /// Bind a free localhost port and connect it to a throwaway listener.
    /// Blocking, and needs no runtime: the kernel completes a loopback
    /// handshake before `connect` returns, so the accept that follows does
    /// not wait.
    pub fn bind() -> ClosedPort {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a localhost listener");
        let socket =
            Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).expect("a TCP socket");
        socket
            .bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())
            .expect("a localhost port");
        let addr = socket
            .local_addr()
            .expect("its address")
            .as_socket()
            .expect("an IPv4 address");
        socket
            .connect(
                &listener
                    .local_addr()
                    .expect("the listener's address")
                    .into(),
            )
            .expect("connect to the listener");
        let (peer, _) = listener.accept().expect("the listener accepts");
        ClosedPort {
            _link: (socket.into(), peer),
            addr,
        }
    }

    /// The port, which refuses every connect while the guard lives.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// `127.0.0.1` and [`ClosedPort::port`].
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}
