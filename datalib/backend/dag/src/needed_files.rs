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
                    echo prepare >> need/prepares.txt
                    [ ! -f need/refuse ] || {{ echo 'told to refuse' >&2; exit 1; }}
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

        fn lines(root: &Path, file: &str) -> usize {
            std::fs::read_to_string(root.join("need").join(file))
                .unwrap_or_default()
                .lines()
                .count()
        }

        fn runs(root: &Path) -> usize {
            lines(root, "log.txt")
        }

        fn prepares(root: &Path) -> usize {
            lines(root, "prepares.txt")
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

        /// The config file, as a loop already running reads it again.
        struct Config(std::sync::Mutex<Graph>);
        impl crate::supervisor::reload::GraphSource for Config {
            fn load(&self) -> anyhow::Result<Graph> {
                Ok(self.0.lock().unwrap().clone())
            }
        }

        /// A host's loop started on `graph`, whose config may then change.
        struct Loop {
            store: Store,
            config: Arc<Config>,
            stop: tokio::sync::watch::Sender<bool>,
            task: tokio::task::JoinHandle<anyhow::Result<()>>,
        }

        impl Loop {
            async fn start(root: &Path, graph: Graph, models: Models) -> Loop {
                let config = Arc::new(Config(std::sync::Mutex::new(graph.clone())));
                let (stop, rx) = tokio::sync::watch::channel(false);
                let runner = Runner::new(root)
                    .models(models)
                    .reload_from(config.clone())
                    .stop_on(rx);
                let root = root.to_path_buf();
                let store = Store::open(&root).await.unwrap();
                let task = tokio::spawn(async move {
                    let store = Store::open(&root).await?;
                    let ran = runner.run_forever(&graph, &store, &QuietHost).await;
                    store.close().await;
                    ran
                });
                Loop {
                    store,
                    config,
                    stop,
                    task,
                }
            }

            fn save_config(&self, steps: Vec<StepSpec>) {
                *self.config.0.lock().unwrap() = Graph::build(steps).unwrap();
            }

            /// `step`'s last invocation once a request for it has closed.
            async fn sync(&self, step: &str) -> LastInvocation {
                let id = self.store.open_request(&[step.into()], "ui").await.unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while self
                    .store
                    .request(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .closed
                    .is_none()
                {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for the request for {step} to close"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                let state = self.store.load_state().await.unwrap();
                state.steps[step].last_invocation.clone().unwrap()
            }

            async fn end(self) {
                self.stop.send(true).unwrap();
                self.task.await.unwrap().unwrap();
                self.store.close().await;
            }
        }

        /// A step with no `--prepare`, there so a loop has had something
        /// to run before the config changes.
        fn plain(id: &str) -> StepSpec {
            let script = format!(
                r#"mkdir -p {id}; echo '{{"event":"outcome","outputs":[{{"path":"{id}","version":"v1"}}]}}'"#
            );
            StepSpec::new(
                id,
                StepRun::Subprocess(datalib_step_graph::Command {
                    argv: vec!["/bin/sh".into(), "-c".into(), script],
                    env: BTreeMap::new(),
                    params: None,
                    network: datalib_config::Network::None,
                }),
            )
        }

        /// A fresh install on 2026-12-21: the starter config has no
        /// source, so each was added to a loop already going, no
        /// `--prepare` ran for its `embed`, and the model was never
        /// downloaded until the app was started again.
        #[tokio::test]
        async fn a_step_added_while_the_loop_runs_finds_the_file_it_names() {
            let root = tempfile::tempdir().unwrap();
            let models = tempfile::tempdir().unwrap();
            let (host, answered) = serve(Some(b"hello"));
            let graph = Graph::build(vec![plain("other/run")]).unwrap();
            let dir = Models {
                dir: Ok(models.path().to_path_buf()),
                huggingface: host,
            };
            let running = Loop::start(root.path(), graph, dir).await;
            assert_eq!(running.sync("other/run").await.status, "succeeded");

            running.save_config(vec![plain("other/run"), step(models.path(), COMMIT)]);
            for sync in 1..=2 {
                let last = running.sync("need/run").await;
                assert_eq!((last.status.as_str(), &last.error), ("succeeded", &None));
                assert_eq!(runs(root.path()), sync);
                assert_eq!(prepares(root.path()), 1, "asked once, before its first run");
                assert_eq!(answered.load(Ordering::SeqCst), 1, "downloaded once");
            }
            running.end().await;
        }

        /// An edit can change what a step reads, so it is asked again.
        #[tokio::test]
        async fn a_step_changed_while_the_loop_runs_finds_the_file_it_now_names() {
            let root = tempfile::tempdir().unwrap();
            let models = tempfile::tempdir().unwrap();
            let (host, answered) = serve(Some(b"hello"));
            let dir = Models {
                dir: Ok(models.path().to_path_buf()),
                huggingface: host,
            };
            let graph = Graph::build(vec![step(models.path(), COMMIT)]).unwrap();
            let running = Loop::start(root.path(), graph, dir).await;
            assert_eq!(running.sync("need/run").await.status, "succeeded");

            let another = "0123456789abcdef0123456789abcdef01234567";
            running.save_config(vec![step(models.path(), another)]);
            let last = running.sync("need/run").await;
            assert_eq!((last.status.as_str(), &last.error), ("succeeded", &None));
            assert_eq!(prepares(root.path()), 2, "once for each definition");
            assert_eq!(answered.load(Ordering::SeqCst), 2, "one file each");
            running.end().await;
        }

        /// A step whose `--prepare` failed has not said what it needs, so
        /// it does not run, its row says why, and the next sync asks again.
        #[tokio::test]
        async fn a_step_whose_prepare_fails_does_not_run_and_is_asked_again() {
            let root = tempfile::tempdir().unwrap();
            let models = tempfile::tempdir().unwrap();
            let (host, _) = serve(Some(b"hello"));
            let dir = Models {
                dir: Ok(models.path().to_path_buf()),
                huggingface: host,
            };
            std::fs::create_dir_all(root.path().join("need")).unwrap();
            std::fs::write(root.path().join("need/refuse"), "").unwrap();
            let graph = Graph::build(vec![step(models.path(), COMMIT)]).unwrap();
            let running = Loop::start(root.path(), graph, dir).await;
            let last = running.sync("need/run").await;
            assert_eq!(last.status, "failed");
            let error = last.error.unwrap();
            assert!(
                error.contains("--prepare") && error.contains("told to refuse"),
                "{error}"
            );
            assert_eq!(runs(root.path()), 0, "the run never started");

            std::fs::remove_file(root.path().join("need/refuse")).unwrap();
            let last = running.sync("need/run").await;
            assert_eq!((last.status.as_str(), &last.error), ("succeeded", &None));
            running.end().await;
        }
    }
}
