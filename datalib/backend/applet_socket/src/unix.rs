use std::io::{Read, Result, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

/// Listens at `socket`, inside a tokio runtime.
pub fn listen(socket: &Path) -> Result<tokio::net::UnixListener> {
    tokio::net::UnixListener::bind(socket)
}

/// [`listen`], for an applet with no runtime.
pub fn listen_blocking(socket: &Path) -> Result<UnixListener> {
    UnixListener::bind(socket)
}

pub fn connect(socket: &Path) -> Result<Stream> {
    UnixStream::connect(socket).map(Stream)
}

/// The caller's end of one connection.
pub struct Stream(UnixStream);

impl Stream {
    /// How long a read or a write waits before it fails.
    pub fn set_timeout(&mut self, timeout: Duration) -> Result<()> {
        self.0.set_read_timeout(Some(timeout))
    }

    pub fn hang_up(&self) -> Result<HangUp> {
        self.0.try_clone().map(HangUp)
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> Result<()> {
        self.0.flush()
    }
}

/// Ends a [`Stream`] from another thread, whatever it is waiting for.
pub struct HangUp(UnixStream);

impl HangUp {
    pub fn now(self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}
