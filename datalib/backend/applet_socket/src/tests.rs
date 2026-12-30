use std::io::{ErrorKind, Read as _, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use super::*;

/// A name nothing else listens at, and what keeps it.
#[cfg(unix)]
fn place() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = dir.path().join("s");
    (dir, socket)
}

#[cfg(windows)]
fn place() -> ((), PathBuf) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!(r"\\.\pipe\LOCAL\datalib-test-{}-{n}", std::process::id());
    ((), name.into())
}

const REQUEST: &[u8] = b"GET /big HTTP/1.1\r\nHost: applet\r\nConnection: close\r\n\r\n";

/// An axum server at `socket`, as every applet but one runs. `/big`
/// answers more than a pipe or a socket buffers.
fn serve(socket: PathBuf) -> tokio::runtime::Runtime {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let listener = {
        let _in = runtime.enter();
        listen(&socket).unwrap()
    };
    let big = axum::routing::get(|| async { "x".repeat(3_000_000) });
    let app = axum::Router::new().route("/big", big);
    runtime.spawn(async move { axum::serve(listener, app).await.unwrap() });
    runtime
}

/// Many callers at once each get the whole of a large answer, then the end.
#[test]
fn every_caller_at_once_gets_its_whole_answer() {
    let (_dir, socket) = place();
    let _server = serve(socket.clone());
    std::thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| {
                let mut stream = connect(&socket).unwrap();
                stream.set_timeout(Duration::from_secs(60)).unwrap();
                stream.write_all(REQUEST).unwrap();
                let mut answer = Vec::new();
                stream.read_to_end(&mut answer).unwrap();
                assert!(answer.len() > 3_000_000, "{} bytes", answer.len());
            });
        }
    });
}

/// The same from the listener that has no runtime, one caller after
/// another, each closed as soon as it is written.
#[test]
fn a_blocking_listener_answers_one_caller_after_another() {
    let (_dir, socket) = place();
    let listener = listen_blocking(&socket).unwrap();
    let server = std::thread::spawn(move || {
        for stream in listener.incoming().take(3) {
            let mut stream = stream.unwrap();
            let mut asked = [0; REQUEST.len()];
            stream.read_exact(&mut asked).unwrap();
            assert_eq!(asked, REQUEST);
            stream.write_all(&vec![b'x'; 3_000_000]).unwrap();
            stream.flush().unwrap();
        }
    });
    for _ in 0..3 {
        let mut stream = connect(&socket).unwrap();
        stream.set_timeout(Duration::from_secs(60)).unwrap();
        stream.write_all(REQUEST).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        assert_eq!(answer.len(), 3_000_000);
    }
    server.join().unwrap();
}

/// A listener that takes a caller and says nothing until it is gone.
fn silent(socket: &std::path::Path) -> std::thread::JoinHandle<()> {
    let listener = listen_blocking(socket).unwrap();
    std::thread::spawn(move || {
        let mut stream = listener.incoming().next().unwrap().unwrap();
        let mut rest = Vec::new();
        let _ = stream.read_to_end(&mut rest);
    })
}

#[test]
fn a_read_nothing_answers_times_out() {
    let (_dir, socket) = place();
    let server = silent(&socket);
    let mut stream = connect(&socket).unwrap();
    stream.set_timeout(Duration::from_millis(100)).unwrap();
    let e = stream.read(&mut [0; 1]).unwrap_err();
    assert!(
        matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock),
        "{e:?}"
    );
    drop(stream);
    server.join().unwrap();
}

/// Hanging up ends a read that is waiting, and the listener sees the
/// connection close.
#[test]
fn hanging_up_ends_a_read_and_the_connection() {
    let (_dir, socket) = place();
    let server = silent(&socket);
    let mut stream = connect(&socket).unwrap();
    let hang_up = stream.hang_up().unwrap();
    let reading = std::thread::spawn(move || {
        let _ = stream.read(&mut [0; 1]);
    });
    hang_up.now();
    reading.join().unwrap();
    server.join().unwrap();
}
