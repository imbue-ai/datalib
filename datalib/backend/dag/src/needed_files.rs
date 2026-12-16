//! The files a step's `--prepare` names with `needs_file` lines, which the
//! runner puts in the models folder before each of the step's runs, so a
//! step held to no network finds them there (`step_protocol.md`
//! §"Files your runs read").

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use datalib_embedding_models::{Fetch, Outcome, NO_FETCH_ENV};
use datalib_runtime::models::PinnedModel;
use datalib_step_protocol::{FailureKind, FileSource, NeededFile};

use crate::events::StepProgress;
use crate::step::StepError;

/// Where the runner keeps the files a step names, and where it downloads
/// them from.
#[derive(Debug, Clone)]
pub struct Models {
    /// The models folder (`datalib_runtime::models::models_dir`), or why
    /// there is none.
    pub dir: Result<PathBuf, String>,
    /// [`datalib_runtime::models::HUGGINGFACE`]; a test's own server.
    pub huggingface: String,
}

impl Models {
    pub fn from_env() -> Self {
        Models {
            dir: datalib_embedding_models::models_dir().map_err(|e| format!("{e:#}")),
            huggingface: datalib_runtime::models::HUGGINGFACE.to_string(),
        }
    }
}

/// What one step's `--prepare` named: the files, or why the runner will
/// not download them, which then fails each of the step's runs.
#[derive(Debug, Clone)]
pub(crate) struct Needs(Result<Arc<[NeededFile]>, Arc<str>>);

impl Needs {
    /// `None` when `--prepare` named nothing.
    pub(crate) fn of(files: &[NeededFile]) -> Option<Needs> {
        if files.is_empty() {
            return None;
        }
        let refused = files.iter().find_map(|file| pin_of(file).check().err());
        Some(Needs(match refused {
            Some(why) => {
                Err(format!("--prepare named a file the runner does not download: {why}").into())
            }
            None => Ok(files.into()),
        }))
    }

    pub(crate) fn refusal(&self) -> Option<&str> {
        self.0.as_ref().err().map(|why| &**why)
    }
}

fn pin_of(file: &NeededFile) -> PinnedModel<'_> {
    PinnedModel {
        repo: &file.repo,
        revision: &file.revision,
        file: &file.file,
        sha256: &file.sha256,
    }
}

/// Every file `needs` names is in `models.dir` with its sha256 when this
/// returns `Ok`: a file that is missing or hashes wrong is downloaded, and
/// the step's progress line says so while it is. A refused `needs`, or a
/// download that fails, is the run's failure.
pub(crate) async fn put_in_place(
    step: &str,
    models: &Models,
    needs: &Needs,
    progress: &StepProgress,
) -> Result<(), StepError> {
    let fail = |why: anyhow::Error| {
        StepError::new(FailureKind::Data, anyhow::anyhow!("step {step}: {why:#}"))
    };
    let files = needs
        .0
        .clone()
        .map_err(|why| fail(anyhow::anyhow!("{why}")))?;
    let dir = models.dir.clone().map_err(|why| {
        fail(anyhow::anyhow!(
            "nowhere to put the files its --prepare named: {why}"
        ))
    })?;
    let (models, progress) = (models.clone(), progress.clone());
    tokio::task::spawn_blocking(move || place(&models, &dir, &files, &progress))
        .await
        .context("put the files its --prepare named in place")
        .and_then(|placed| placed)
        .map_err(fail)
}

fn place(
    models: &Models,
    dir: &Path,
    files: &[NeededFile],
    progress: &StepProgress,
) -> anyhow::Result<()> {
    for file in files {
        let pin = pin_of(file);
        let named = format!("{} from {} at {}", file.file, file.repo, file.revision);
        if datalib_embedding_models::in_place(dir, &pin)
            .with_context(|| format!("check {named}"))?
        {
            continue;
        }
        let host = match file.from {
            FileSource::Huggingface => models.huggingface.as_str(),
        };
        progress.message(format!("downloading {named}"));
        let outcome = datalib_embedding_models::ensure_models(host, dir, &[pin], Fetch::from_env())
            .with_context(|| format!("download {named}"))?;
        if outcome == [Outcome::Missing] {
            anyhow::bail!(
                "{named} is not in {} and downloading is off ({NO_FETCH_ENV} is set)",
                dir.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(revision: &str, file: &str) -> NeededFile {
        NeededFile {
            from: FileSource::Huggingface,
            repo: "ggml-org/embeddinggemma-2-GGUF".into(),
            revision: revision.into(),
            file: file.into(),
            sha256: "2188ac1deca4b77dffefd603c2776a9d76d9d74ec01841392982ebb840b09135".into(),
        }
    }

    const COMMIT: &str = "6ea3e3a309d12a4779cfda98b8c19800d2d5da71";

    /// One pin the runner will not download refuses the step's whole
    /// list, naming the field; a list of good pins is kept as it came.
    #[test]
    fn one_refused_pin_refuses_the_list() {
        assert!(Needs::of(&[]).is_none(), "named nothing");
        let good = [file(COMMIT, "a.gguf"), file(COMMIT, "b.gguf")];
        let needs = Needs::of(&good).unwrap();
        assert_eq!(needs.refusal(), None);
        assert_eq!(&*needs.0.unwrap(), &good);

        let needs = Needs::of(&[file(COMMIT, "a.gguf"), file("main", "b.gguf")]).unwrap();
        let why = needs.refusal().unwrap();
        assert!(why.contains("revision \"main\" is not a commit"), "{why}");
        let needs = Needs::of(&[file(COMMIT, "../../x")]).unwrap();
        assert!(needs.refusal().unwrap().contains("file \"../../x\""));
    }

    /// A runner whose `--prepare` pass and one request run `step`, which
    /// is held to no network, with the files it names put in `models`,
    /// downloaded from `host`; the step's last invocation, once the loop
    /// is idle.
    mod through_the_loop {
        use std::collections::BTreeMap;
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};

        use datalib_step_protocol::Verb;
        use datalib_supervisor_store::record::LastInvocation;
        use datalib_supervisor_store::store::Store;

        use super::*;
        use crate::scheduler::Runner;
        use crate::step::{StepRun, StepSpec};
        use crate::Graph;

        const HELLO_SHA: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

        struct QuietHost;
        impl crate::supervisor::loop_host::LoopHost for QuietHost {
            fn step_env(&self) -> std::result::Result<BTreeMap<String, String>, String> {
                Ok(BTreeMap::new())
            }
            fn busy(&self, _busy: bool) {}
        }

        /// Answers every request with `body`, or 404 when `None`, on a
        /// port of its own: its address, and how many requests it has
        /// answered.
        fn serve(body: Option<&'static [u8]>) -> (String, Arc<AtomicUsize>) {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let host = format!("http://{}", listener.local_addr().unwrap());
            let answered = Arc::new(AtomicUsize::new(0));
            let count = answered.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut request = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    let (status, body) = match body {
                        Some(body) => ("200 OK", body),
                        None => ("404 Not Found", &b""[..]),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(body);
                    count.fetch_add(1, Ordering::SeqCst);
                }
            });
            (host, answered)
        }

        /// `need/run`, held to no network: its `--prepare` names `o/m`'s
        /// `m.bin` at `revision`, and its run appends `run` to `log.txt`
        /// and fails unless the file is at its place in `models` holding
        /// `hello`.
        fn step(models: &Path, revision: &str) -> StepSpec {
            let path = models.join("o/m").join(revision).join("m.bin");
            let script = format!(
                r#"
                mkdir -p need/run
                if [ "$0" = --prepare ]; then
                    echo '{{"event":"needs_file","step":"x","from":"huggingface","repo":"o/m","revision":"{revision}","file":"m.bin","sha256":"{HELLO_SHA}"}}'
                    echo '{{"event":"outcome","outputs":[]}}'
                else
                    echo run >> need/log.txt
                    [ "$(cat '{}')" = hello ] || exit 1
                    echo '{{"event":"outcome","outputs":[{{"path":"need/run","version":"v1"}}]}}'
                fi
            "#,
                path.display()
            );
            let mut spec = StepSpec::new(
                "need/run",
                StepRun::Subprocess(datalib_step_graph::Command {
                    argv: vec!["/bin/sh".into(), "-c".into(), script],
                    env: BTreeMap::new(),
                    params: None,
                    network: datalib_config::Network::None,
                }),
            );
            spec.verbs.insert(Verb::Prepare);
            spec
        }

        async fn sync(root: &Path, g: &Graph, models: Models) -> LastInvocation {
            let store = Store::open(root).await.unwrap();
            store
                .open_request(&["need/run".into()], "cli")
                .await
                .unwrap();
            Runner::new(root)
                .models(models)
                .run_until_idle(g, &store, &QuietHost)
                .await
                .unwrap();
            store.close().await;
            let state = crate::supervisor::recorded::saved_state(root).await;
            state.steps["need/run"].last_invocation.clone().unwrap()
        }

        fn runs(root: &Path) -> usize {
            std::fs::read_to_string(root.join("need/log.txt"))
                .unwrap_or_default()
                .lines()
                .count()
        }

        /// The file a step held to no network names from `--prepare` is
        /// downloaded into the models folder before its run, which finds
        /// it there; the next run finds it in place and downloads nothing.
        #[tokio::test]
        async fn a_held_step_finds_the_file_its_prepare_named() {
            let root = tempfile::tempdir().unwrap();
            let models = tempfile::tempdir().unwrap();
            let (host, answered) = serve(Some(b"hello"));
            let g = Graph::build(vec![step(models.path(), COMMIT)]).unwrap();
            let models = || Models {
                dir: Ok(models.path().to_path_buf()),
                huggingface: host.clone(),
            };

            let last = sync(root.path(), &g, models()).await;
            assert_eq!((last.status.as_str(), &last.error), ("succeeded", &None));
            assert_eq!(answered.load(Ordering::SeqCst), 1, "downloaded once");

            let last = sync(root.path(), &g, models()).await;
            assert_eq!((last.status.as_str(), &last.error), ("succeeded", &None));
            assert_eq!(runs(root.path()), 2, "ran each time");
            assert_eq!(answered.load(Ordering::SeqCst), 1, "not downloaded again");
        }

        /// A `revision` that is not a commit is refused: nothing is
        /// downloaded, and the run fails without starting, saying why.
        #[tokio::test]
        async fn a_pin_that_is_not_a_commit_fails_the_run() {
            let root = tempfile::tempdir().unwrap();
            let models = tempfile::tempdir().unwrap();
            let (host, answered) = serve(Some(b"hello"));
            let g = Graph::build(vec![step(models.path(), "main")]).unwrap();
            let last = sync(
                root.path(),
                &g,
                Models {
                    dir: Ok(models.path().to_path_buf()),
                    huggingface: host,
                },
            )
            .await;
            assert_eq!(last.status, "failed");
            let error = last.error.unwrap();
            assert!(
                error.contains("need/run") && error.contains("revision \"main\" is not a commit"),
                "{error}"
            );
            assert_eq!(answered.load(Ordering::SeqCst), 0, "nothing downloaded");
            assert_eq!(runs(root.path()), 0, "the run never started");
        }

        /// A download that fails fails the run without starting it, and
        /// the error names the file and the step.
        #[tokio::test]
        async fn a_failed_download_fails_the_run_naming_the_file() {
            let root = tempfile::tempdir().unwrap();
            let models = tempfile::tempdir().unwrap();
            let (host, answered) = serve(None);
            let g = Graph::build(vec![step(models.path(), COMMIT)]).unwrap();
            let last = sync(
                root.path(),
                &g,
                Models {
                    dir: Ok(models.path().to_path_buf()),
                    huggingface: host,
                },
            )
            .await;
            assert_eq!(last.status, "failed");
            let error = last.error.unwrap();
            assert!(
                error.contains("need/run")
                    && error.contains(&format!("m.bin from o/m at {COMMIT}")),
                "{error}"
            );
            assert!(error.contains("404"), "{error}");
            assert_eq!(answered.load(Ordering::SeqCst), 1);
            assert_eq!(runs(root.path()), 0, "the run never started");
        }
    }
}
