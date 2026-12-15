//! System D-Bus connections for bridges that do not send or receive FDs.
use async_io::Async;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::Duration;
use zbus::address::transport::{Transport, UnixSocket};
use zbus::blocking::{connection::Builder, Connection};
use zbus::connection::socket::{ReadHalf, Socket, Split, WriteHalf};

// Aurora's Sailjail xdg-dbus-proxy does not accept a pipelined
// NEGOTIATE_UNIX_FD + BEGIN. Keep the filtered bus but omit FD negotiation.
#[derive(Debug)]
struct NoFdRead(<Async<UnixStream> as Socket>::ReadHalf);

#[async_trait::async_trait]
impl ReadHalf for NoFdRead {
    async fn recvmsg(&mut self, data: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
        self.0.recvmsg(data).await
    }
}

#[derive(Debug)]
struct NoFdWrite(<Async<UnixStream> as Socket>::WriteHalf);

#[async_trait::async_trait]
impl WriteHalf for NoFdWrite {
    async fn sendmsg(&mut self, data: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<usize> {
        if !fds.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "FDs not negotiated",
            ));
        }
        self.0.sendmsg(data, fds).await
    }

    async fn close(&mut self) -> io::Result<()> {
        self.0.close().await
    }
}

struct NoFdSocket(Async<UnixStream>);
impl Socket for NoFdSocket {
    type ReadHalf = NoFdRead;
    type WriteHalf = NoFdWrite;

    fn split(self) -> Split<Self::ReadHalf, Self::WriteHalf> {
        let (reader, writer) = self.0.split().take();
        Split::new(NoFdRead(reader), NoFdWrite(writer))
    }
}

pub(crate) fn connect_system_bus(timeout: Duration) -> zbus::Result<Connection> {
    connect(zbus::Address::system()?, timeout)
}

pub(crate) fn connect(address: zbus::Address, timeout: Duration) -> zbus::Result<Connection> {
    let Transport::Unix(unix) = address.transport() else {
        return Err(zbus::Error::Unsupported);
    };
    let UnixSocket::File(path) = unix.path() else {
        return Err(zbus::Error::Unsupported);
    };
    let stream = Async::new(UnixStream::connect(path).map_err(zbus::Error::from)?)
        .map_err(zbus::Error::from)?;
    Builder::socket(NoFdSocket(stream))
        .method_timeout(timeout)
        .build()
}
