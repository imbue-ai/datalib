//! What the gateway and an applet talk over: a unix socket, and on
//! Windows, where tokio has none, a named pipe. `docs/dev/applets.md` has
//! the protocol on it.

#[cfg_attr(unix, path = "unix.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod imp;

pub use imp::{connect, listen, listen_blocking, HangUp, Stream};

#[cfg(test)]
mod tests;
