//! A release tarball without `runtime/` fetches the runtime its manifest
//! names on first use, verifies it, and refuses one that hashes wrong; and
//! the CUDA module likewise, by `pull-cuda` (an embed fetches it only where
//! there is an NVIDIA driver, which no test machine has).
//!
//! The shape of a tarball install is rebuilt in a temp dir: the real
//! `datalib-step` beside a `runtime.manifest`, no `runtime/`, a local
//! HTTP server standing in for the GitHub release, and a stand-in
//! runtime whose `node` is a shell script that echoes what it was asked
//! to run. `datalib-step pull-runtime` resolves the runtime through the
//! same path a sync takes, so what it reports is what a sync would run.

// The runtime manifest pins each asset by its sha256 (AGENTS.md §"Hashes").
#![allow(clippy::disallowed_types)]

use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use datalib_runtime::node_runtime::{
    AssetKind, Manifest, RuntimeAsset, LATCHKEY_ENTRY_REL, LATCHKEY_VERSION, MANIFEST_FILE,
};
use sha2::{Digest, Sha256};

/// Held while a binary is being copied and while one is being spawned,
/// never across both. The tests run on parallel threads, and a fork
/// inherits every open descriptor: a child forked by one test while
/// another is mid-`fs::copy` holds that copy's write descriptor until
/// it execs, and an exec of the copy in that window fails with ETXTBSY
/// on Linux. `Command::spawn` returns only once the child has exec'd,
/// so releasing the lock there leaves no descriptor at large.
///
/// This covers the spawns in this file. The other files of this test
/// binary spawn `datalib-step` too, on their own threads and without
/// this lock, so `spawn_once_free` covers what it cannot.
static COPY_OR_SPAWN: Mutex<()> = Mutex::new(());

fn copy_or_spawn() -> MutexGuard<'static, ()> {
    COPY_OR_SPAWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long a spawn waits for a copied binary to stop being busy. A
/// child some other test forked holds the copy's write descriptor only
/// from its fork to its exec, which is milliseconds; this is the
/// deadline for a machine too loaded to say so.
const BUSY_DEADLINE: Duration = Duration::from_secs(20);

/// Spawn `cmd`, waiting out ETXTBSY: the binary was just written, and a
/// child forked elsewhere in this process while it was being written
/// still holds it open for writing until that child execs.
fn spawn_once_free(cmd: &mut Command) -> Child {
    let deadline = Instant::now() + BUSY_DEADLINE;
    loop {
        match cmd.spawn() {
            Ok(child) => return child,
            Err(e) if e.kind() == ErrorKind::ExecutableFileBusy && Instant::now() < deadline => {
                std::thread::yield_now();
            }
            Err(e) => panic!("spawn {:?}: {e}", cmd.get_program()),
        }
    }
}

/// A tarball-shaped install: the binary copied (not linked — the
/// resolver canonicalises its own path before looking beside it) into
/// a directory of its own, plus whatever manifest the test writes.
struct Install {
    dir: PathBuf,
}

impl Install {
    fn new(base: &Path) -> Self {
        let dir = base.join("datalib-0.0.0-test");
        fs::create_dir_all(&dir).unwrap();
        let src = PathBuf::from(std::env::var_os("DATALIB_STEP_BIN").expect("DATALIB_STEP_BIN"));
        let bin = dir.join("datalib-step");
        {
            let _copying = copy_or_spawn();
            fs::copy(&src, &bin).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { dir }
    }

    fn write_manifest(&self, manifest: &Manifest) {
        fs::write(self.dir.join(MANIFEST_FILE), manifest.render()).unwrap();
    }

    fn pull_cuda(&self, cache_home: &Path, no_fetch: bool) -> std::process::Output {
        let child = {
            let _spawning = copy_or_spawn();
            let mut cmd = Command::new(self.dir.join("datalib-step"));
            cmd.arg("pull-cuda")
                .env("XDG_CACHE_HOME", cache_home)
                .env_remove("DATALIB_NO_FETCH")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if no_fetch {
                cmd.env("DATALIB_NO_FETCH", "1");
            }
            spawn_once_free(&mut cmd)
        };
        child.wait_with_output().unwrap()
    }

    fn pull_runtime(&self, cache_home: &Path) -> std::process::Output {
        self.pull_runtime_with(cache_home, &[])
    }

    fn pull_runtime_with(
        &self,
        cache_home: &Path,
        args: &[&std::ffi::OsStr],
    ) -> std::process::Output {
        let child = {
            let _spawning = copy_or_spawn();
            spawn_once_free(
                Command::new(self.dir.join("datalib-step"))
                    .arg("pull-runtime")
                    .args(args)
                    .env("XDG_CACHE_HOME", cache_home)
                    .env_remove("DATALIB_RUNTIME_DIR")
                    .env_remove("DATALIB_ALLOW_NPX")
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )
        };
        child.wait_with_output().unwrap()
    }
}

/// A `.tar.gz` of a runtime whose `node` echoes its arguments and whose
/// latchkey entry exists, so `--version` through the resolver prints
/// what it ran. Its `node` refuses to run latchkey,
/// as latchkey does on a machine with no encryption key and no keychain:
/// `pull-runtime` must not need to.
fn fake_runtime_tarball(base: &Path) -> Vec<u8> {
    let src = base.join("runtime-src");
    let node = src.join("node/bin/node");
    fs::create_dir_all(node.parent().unwrap()).unwrap();
    fs::write(
        &node,
        "#!/bin/sh\ncase \"$*\" in *latchkey*) echo 'Error: no encryption key' >&2; exit 1;; esac\n\
         echo \"fake-node $*\"\n",
    )
    .unwrap();
    fs::set_permissions(&node, fs::Permissions::from_mode(0o755)).unwrap();
    let entry = src.join(format!("latchkey/{LATCHKEY_VERSION}/{LATCHKEY_ENTRY_REL}"));
    fs::create_dir_all(entry.parent().unwrap()).unwrap();
    fs::write(&entry, "// latchkey\n").unwrap();
    fs::write(
        src.join(format!(
            "latchkey/{LATCHKEY_VERSION}/node_modules/latchkey/package.json"
        )),
        format!("{{\"name\": \"latchkey\", \"version\": \"{LATCHKEY_VERSION}\"}}"),
    )
    .unwrap();

    let mut buf = Vec::new();
    {
        let gz = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        tar.append_dir_all(".", &src).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
    }
    buf
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Serves one body at every path, counting requests. Just enough HTTP
/// for reqwest: read the request head, answer with a length and close.
fn serve(body: Vec<u8>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while stream.read(&mut byte).map(|n| n == 1).unwrap_or(false) {
                head.push(byte[0]);
                if head.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    (format!("http://127.0.0.1:{port}"), hits)
}

fn manifest_for(url_base: &str, body_len: usize, sha256: &str) -> Manifest {
    Manifest::new(RuntimeAsset {
        kind: AssetKind::Cpu,
        name: "runtime-test.tar.gz".to_string(),
        sha256: sha256.to_string(),
        bytes: body_len as u64,
        url: format!("{url_base}/runtime-test.tar.gz"),
    })
}

fn runtime_dirs(cache_home: &Path) -> Vec<String> {
    let cache = cache_home.join("datalib").join("runtime");
    let Ok(entries) = fs::read_dir(&cache) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".lock" && n != "CACHEDIR.TAG")
        .collect();
    names.sort();
    names
}

/// The first use fetches, verifies and unpacks; the tools then resolve
/// out of the cache; the second use finds it there and fetches nothing.
#[test]
fn first_use_fetches_the_manifests_runtime_and_the_second_does_not() {
    let td = tempfile::tempdir().unwrap();
    let install = Install::new(td.path());
    let body = fake_runtime_tarball(td.path());
    let sha = sha256_hex(&body);
    let (url_base, hits) = serve(body.clone());
    install.write_manifest(&manifest_for(&url_base, body.len(), &sha));
    let cache_home = td.path().join("cache");

    let out = install.pull_runtime(&cache_home);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "pull-runtime failed:\n{stderr}");
    let expected_root = cache_home.join("datalib/runtime").join(&sha[..12]);
    assert!(
        expected_root.join("node/bin/node").is_file(),
        "no node under {}:\n{stderr}",
        expected_root.display()
    );
    assert!(
        stderr.contains(&format!("runtime: {}", expected_root.display())),
        "{stderr}"
    );
    // The fetched tree's node ran, as every tool there runs; latchkey
    // is read, never run.
    assert!(
        stderr.contains("node --version: fake-node --disable-sigusr1 --version"),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "latchkey: {LATCHKEY_VERSION} ({}/latchkey/{LATCHKEY_VERSION})",
            expected_root.display()
        )),
        "{stderr}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(runtime_dirs(&cache_home), vec![sha[..12].to_string()]);
    assert!(cache_home.join("datalib/runtime/CACHEDIR.TAG").is_file());

    let out = install.pull_runtime(&cache_home);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "the second use must not fetch"
    );
}

/// Bytes that hash wrong are refused: the run fails, says so, and
/// leaves no runtime behind — not a tree, not a partial download.
#[test]
fn a_wrong_hash_is_refused_and_nothing_is_unpacked() {
    let td = tempfile::tempdir().unwrap();
    let install = Install::new(td.path());
    let body = fake_runtime_tarball(td.path());
    let (url_base, _hits) = serve(body.clone());
    let wrong = "0".repeat(64);
    install.write_manifest(&manifest_for(&url_base, body.len(), &wrong));
    let cache_home = td.path().join("cache");

    let out = install.pull_runtime(&cache_home);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "a wrong hash must fail:\n{stderr}");
    assert!(stderr.contains("sha256"), "{stderr}");
    assert!(stderr.contains("expected 0000"), "{stderr}");
    assert!(
        runtime_dirs(&cache_home).is_empty(),
        "cache holds {:?}",
        runtime_dirs(&cache_home)
    );
}

/// No manifest beside the binary means no fetch and a miss that says
/// so — a checkout build stays exactly as it was.
#[test]
fn no_manifest_means_no_fetch() {
    let td = tempfile::tempdir().unwrap();
    let install = Install::new(td.path());
    let cache_home = td.path().join("cache");
    let out = install.pull_runtime(&cache_home);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains(MANIFEST_FILE), "{stderr}");
    assert!(!cache_home.exists());
}

/// `--into` puts the runtime where the binaries look first, whatever
/// `HOME` is: an install made by root for another user found none (the
/// eval pilot's workspaces). A second run replaces the tree whole.
#[test]
fn into_puts_the_runtime_beside_the_binaries() {
    let td = tempfile::tempdir().unwrap();
    let install = Install::new(td.path());
    let body = fake_runtime_tarball(td.path());
    let sha = sha256_hex(&body);
    let (url_base, hits) = serve(body.clone());
    install.write_manifest(&manifest_for(&url_base, body.len(), &sha));
    let cache_home = td.path().join("cache");
    let into = install.dir.join("runtime");
    fs::create_dir_all(&into).unwrap();
    fs::write(into.join("stale"), "").unwrap();

    let out = install.pull_runtime_with(&cache_home, &[OsStr::new("--into"), into.as_os_str()]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "pull-runtime --into failed:\n{stderr}"
    );
    assert!(into.join("node/bin/node").is_file(), "{stderr}");
    assert!(
        !into.join("stale").exists(),
        "the old tree is replaced whole"
    );
    assert!(
        stderr.contains(&format!("runtime: {}", into.display())),
        "{stderr}"
    );
    assert!(!cache_home.exists(), "the cache is not touched");
    let mut beside: Vec<String> = fs::read_dir(&install.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    beside.sort();
    assert_eq!(
        beside,
        ["datalib-step", "runtime", MANIFEST_FILE],
        "nothing left beside it"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // The plain form now finds it there, as a sync would, and fetches nothing.
    let out = install.pull_runtime(&cache_home);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "runtime: {}",
            fs::canonicalize(&into).unwrap().display()
        )),
        "{stderr}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// A `.tar.gz` laid out as the CUDA asset is: the module under `lib/`.
fn fake_cuda_tarball(base: &Path) -> Vec<u8> {
    let src = base.join("cuda-src");
    fs::create_dir_all(src.join("lib")).unwrap();
    fs::write(src.join("lib/libggml-cuda.so"), b"not really a module\n").unwrap();
    let mut buf = Vec::new();
    {
        let gz = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        tar.append_dir_all(".", &src).unwrap();
        tar.into_inner().unwrap().finish().unwrap();
    }
    buf
}

/// The cpu line names an asset nothing serves: `pull-cuda` must not need it.
fn manifest_with_cuda(url_base: &str, body_len: usize, sha256: &str) -> Manifest {
    let cpu = "c".repeat(64);
    manifest_for("https://example.invalid", 1, &cpu).with_cuda(RuntimeAsset {
        kind: AssetKind::Cuda,
        name: "ggml-cuda-test.tar.gz".to_string(),
        sha256: sha256.to_string(),
        bytes: body_len as u64,
        url: format!("{url_base}/ggml-cuda-test.tar.gz"),
    })
}

fn stdout_and_stderr(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The first `pull-cuda` fetches the module the manifest names into the
/// cache and says where; the second finds it there and fetches nothing.
#[test]
fn pull_cuda_fetches_the_manifests_module_once() {
    let base = tempfile::tempdir().unwrap();
    let body = fake_cuda_tarball(base.path());
    let sha = sha256_hex(&body);
    let (url, hits) = serve(body.clone());
    let install = Install::new(base.path());
    install.write_manifest(&manifest_with_cuda(&url, body.len(), &sha));
    let cache_home = base.path().join("cache");

    let out = install.pull_cuda(&cache_home, false);
    let said = stdout_and_stderr(&out);
    assert!(out.status.success(), "{said}");
    let module = cache_home
        .join("datalib/cuda")
        .join(&sha[..12])
        .join("lib/libggml-cuda.so");
    assert!(
        said.contains(&format!("cuda module: {}", module.display())),
        "{said}"
    );
    assert_eq!(fs::read(&module).unwrap(), b"not really a module\n");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let again = install.pull_cuda(&cache_home, false);
    assert!(again.status.success(), "{}", stdout_and_stderr(&again));
    assert_eq!(hits.load(Ordering::SeqCst), 1, "fetched a second time");
}

#[test]
fn pull_cuda_refuses_a_module_that_hashes_wrong() {
    let base = tempfile::tempdir().unwrap();
    let body = fake_cuda_tarball(base.path());
    let (url, _hits) = serve(body.clone());
    let install = Install::new(base.path());
    install.write_manifest(&manifest_with_cuda(&url, body.len(), &"0".repeat(64)));
    let cache_home = base.path().join("cache");

    let out = install.pull_cuda(&cache_home, false);
    let said = stdout_and_stderr(&out);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("ggml-cuda-test.tar.gz"), "{said}");
    let cache = cache_home.join("datalib/cuda");
    let kept: Vec<_> = fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".lock" && n != "CACHEDIR.TAG")
        .collect();
    assert!(kept.is_empty(), "left behind: {kept:?}");
}

/// An install that ships what it runs fetches nothing, the CUDA module
/// included, and says which URL it would have wanted.
#[test]
fn no_fetch_refuses_the_cuda_module() {
    let base = tempfile::tempdir().unwrap();
    let body = fake_cuda_tarball(base.path());
    let sha = sha256_hex(&body);
    let (url, hits) = serve(body.clone());
    let install = Install::new(base.path());
    install.write_manifest(&manifest_with_cuda(&url, body.len(), &sha));

    let out = install.pull_cuda(&base.path().join("cache"), true);
    let said = stdout_and_stderr(&out);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("DATALIB_NO_FETCH"), "{said}");
    assert!(
        said.contains(&format!("{url}/ggml-cuda-test.tar.gz")),
        "{said}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

/// Every tarball but x86_64 gnu has a manifest without a `cuda` line.
#[test]
fn pull_cuda_says_when_the_release_names_no_module() {
    let base = tempfile::tempdir().unwrap();
    let install = Install::new(base.path());
    install.write_manifest(&manifest_for("https://example.invalid", 1, &"c".repeat(64)));
    let out = install.pull_cuda(&base.path().join("cache"), false);
    let said = stdout_and_stderr(&out);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("names none for this build"), "{said}");
}
