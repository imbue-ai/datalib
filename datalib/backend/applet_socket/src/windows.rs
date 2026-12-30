use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use tokio::runtime::Runtime;
use tokio::sync::Notify;

/// `ERROR_PIPE_BUSY`: every instance has a caller, and the applet is about
/// to make another.
const PIPE_BUSY: i32 = 231;

/// How long a caller waits for an applet to make another instance.
const BUSY_FOR: Duration = Duration::from_secs(5);

/// Listens on the pipe `socket` names, inside a tokio runtime.
pub fn listen(socket: &Path) -> Result<Listener> {
    let name = socket.as_os_str().to_owned();
    let next = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&name)?;
    Ok(Listener { name, next })
}

/// A pipe takes one caller per instance, so there is always one more than
/// there are callers.
pub struct Listener {
    name: OsString,
    next: NamedPipeServer,
}

impl Listener {
    async fn accept_one(&mut self) -> Result<NamedPipeServer> {
        // An instance whose caller came and went before this fails here,
        // and is replaced all the same.
        let connected = self.next.connect().await;
        let another = ServerOptions::new().create(&self.name)?;
        let taken = std::mem::replace(&mut self.next, another);
        connected.map(|()| taken)
    }
}

impl axum::serve::Listener for Listener {
    type Io = NamedPipeServer;
    type Addr = OsString;

    async fn accept(&mut self) -> (NamedPipeServer, OsString) {
        loop {
            match self.accept_one().await {
                Ok(pipe) => return (pipe, self.name.clone()),
                Err(e) => {
                    tracing::warn!("a caller of {} was lost: {e}", self.name.display());
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> Result<OsString> {
        Ok(self.name.clone())
    }
}

/// Blocking calls wait on this: a pipe that can time out is an overlapped
/// one, which tokio drives.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("applet-pipes")
        .enable_all()
        .build()
        .expect("start the thread that waits on pipes")
});

/// [`listen`], for an applet with no runtime.
pub fn listen_blocking(socket: &Path) -> Result<BlockingListener> {
    let _in = RUNTIME.enter();
    listen(socket).map(BlockingListener)
}

pub struct BlockingListener(Listener);

impl BlockingListener {
    pub fn incoming(mut self) -> impl Iterator<Item = Result<Accepted>> {
        std::iter::repeat_with(move || RUNTIME.block_on(self.0.accept_one()).map(Accepted))
    }
}

pub struct Accepted(NamedPipeServer);

impl Read for Accepted {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        RUNTIME.block_on(self.0.read(buf))
    }
}

impl Write for Accepted {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        RUNTIME.block_on(self.0.write(buf))
    }

    fn flush(&mut self) -> Result<()> {
        RUNTIME.block_on(self.0.flush())
    }
}

/// Not from an async context: it blocks.
pub fn connect(socket: &Path) -> Result<Stream> {
    let _in = RUNTIME.enter();
    let until = Instant::now() + BUSY_FOR;
    let pipe = loop {
        match open(socket.as_os_str()) {
            Err(e) if e.raw_os_error() == Some(PIPE_BUSY) && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(5));
            }
            opened => break opened?,
        }
    };
    Ok(Stream {
        pipe,
        timeout: None,
        hung_up: Arc::default(),
    })
}

fn open(name: &OsStr) -> Result<NamedPipeClient> {
    ClientOptions::new().open(name)
}

/// The caller's end of one connection.
pub struct Stream {
    pipe: NamedPipeClient,
    timeout: Option<Duration>,
    hung_up: Arc<Notify>,
}

impl Stream {
    /// How long a read or a write waits before it fails.
    pub fn set_timeout(&mut self, timeout: Duration) -> Result<()> {
        self.timeout = Some(timeout);
        Ok(())
    }

    pub fn hang_up(&self) -> Result<HangUp> {
        Ok(HangUp(self.hung_up.clone()))
    }
}

fn wait<T>(
    io: impl Future<Output = Result<T>>,
    timeout: Option<Duration>,
    hung_up: &Notify,
) -> Result<T> {
    RUNTIME.block_on(async {
        let late = async {
            match timeout {
                Some(timeout) => tokio::time::sleep(timeout).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = hung_up.notified() => Err(ErrorKind::ConnectionAborted.into()),
            done = io => done,
            () = late => Err(Error::from(ErrorKind::TimedOut)),
        }
    })
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        match wait(self.pipe.read(buf), self.timeout, &self.hung_up) {
            // What a closed socket reads as.
            Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(0),
            read => read,
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        wait(self.pipe.write(buf), self.timeout, &self.hung_up)
    }

    fn flush(&mut self) -> Result<()> {
        wait(self.pipe.flush(), self.timeout, &self.hung_up)
    }
}

/// Ends a [`Stream`] from another thread, whatever it is waiting for.
pub struct HangUp(Arc<Notify>);

impl HangUp {
    pub fn now(self) {
        self.0.notify_one();
    }
}
