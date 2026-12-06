//! Best-effort datagram delivery to the Depfloy queue manager.
//!
//! One unbound, non-blocking `SOCK_DGRAM` socket per process, created on first use. Every event is
//! sent with `send_to(path)`, never `connect()`, so a manager restart that replaces the socket file
//! is picked up by the next event. A missing socket, a refused send, a full receive buffer or any
//! other error drops the event silently: the job must never wait for, fail on, or log about this.
//!
//! Unix sockets exist only on Unix; elsewhere (a Windows development machine) sending is a no-op so
//! the app still compiles.

use std::path::Path;

#[cfg(unix)]
mod unix {
    use std::os::unix::net::UnixDatagram;
    use std::path::Path;
    use std::sync::OnceLock;

    static SOCKET: OnceLock<Option<UnixDatagram>> = OnceLock::new();

    fn socket() -> Option<&'static UnixDatagram> {
        SOCKET
            .get_or_init(|| {
                let socket = UnixDatagram::unbound().ok()?;
                socket.set_nonblocking(true).ok()?;
                Some(socket)
            })
            .as_ref()
    }

    pub fn send(path: &Path, datagram: &[u8]) {
        if let Some(socket) = socket() {
            let _ = socket.send_to(datagram, path);
        }
    }
}

/// Sends one datagram to `path`. Never blocks, never fails, never panics.
pub fn send(path: &Path, datagram: &[u8]) {
    #[cfg(unix)]
    unix::send(path, datagram);
    #[cfg(not(unix))]
    let _ = (path, datagram);
}
