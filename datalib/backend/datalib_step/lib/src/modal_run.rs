//! One run of the Modal driver (`modal.rs`), whatever it embeds: what the
//! step feeds goes to the driver's stdin cut into slices, and what comes
//! back goes to the step to keep, a batch at a time. The step decides what
//! is owed and how it is filed; this is the part `embed` and
//! `embed_images` share.

use std::future::Future;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::modal::{self, Driver, Reply, SignIn, Slicer, What};

/// Where a run that owes enough sends it (`What::param`), and how it gets
/// there.
pub(crate) struct Modal {
    pub(crate) threshold: u64,
    pub(crate) sign_in: Box<dyn FnOnce() -> SignIn + Send>,
    pub(crate) driver: Box<dyn FnOnce() -> Result<Driver> + Send>,
}

impl Modal {
    /// This process's sign-in and the driver in its runtime.
    pub(crate) fn for_this_process(what: What, threshold: u64) -> Modal {
        Modal {
            threshold,
            sign_in: Box::new(SignIn::of_this_process),
            driver: Box::new(move || Driver::from_runtime(what)),
        }
    }
}

/// What a run sends.
pub(crate) struct Job<'a> {
    pub(crate) what: What,
    pub(crate) group: &'a str,
    pub(crate) owed: usize,
    /// The work all of it is expected to take.
    pub(crate) expected: Duration,
    /// The key this build files the vectors under.
    pub(crate) model: String,
    pub(crate) on_modal: Modal,
    pub(crate) progress: &'a Progress,
    pub(crate) stop: &'a StopFlag,
}

/// The vector a Sandbox made of one thing it was sent.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Answer {
    pub(crate) hash: String,
    pub(crate) vector: Vec<f32>,
}

/// The driver's stdin: each line sent, and a line after each slice.
pub(crate) struct Feeder {
    stdin: tokio::process::ChildStdin,
    slicer: Slicer,
}

impl Feeder {
    /// Sends `line`, of a thing `bytes` long expected to take `work`.
    pub(crate) async fn send(&mut self, line: String, bytes: usize, work: Duration) -> Result<()> {
        if let Some(slice) = self.slicer.make_room(bytes) {
            self.write(modal::slice_end_line(&slice)).await?;
        }
        self.write(line).await?;
        match self.slicer.push(bytes, work) {
            Some(slice) => self.write(modal::slice_end_line(&slice)).await,
            None => Ok(()),
        }
    }

    async fn write(&mut self, line: String) -> Result<()> {
        self.stdin
            .write_all(line.as_bytes())
            .await
            .context("write to the Modal driver")
    }

    async fn finish(mut self) -> Result<()> {
        if let Some(slice) = self.slicer.finish() {
            self.write(modal::slice_end_line(&slice)).await?;
        }
        self.stdin.shutdown().await.ok();
        Ok(())
    }
}

/// What a run that ended well, or was stopped, did.
#[derive(Debug)]
pub(crate) struct Ran<T, K> {
    /// What the feed said, unless the run was stopped.
    pub(crate) fed: Option<T>,
    /// What the step said of each batch it kept.
    pub(crate) kept: Vec<K>,
    pub(crate) embedded: usize,
    pub(crate) truncated: usize,
    pub(crate) took: Duration,
}

/// What the driver said, besides what it brought back.
struct Said<K> {
    kept: Vec<K>,
    embedded: usize,
    truncated: usize,
    usage: modal::Usage,
    failed: usize,
    first_error: Option<String>,
    fatal: Option<Fatal>,
    /// Why an answer was refused: it came from another model than this
    /// build's. The first one ends the run.
    wrong_model: Option<String>,
}

struct Fatal {
    fatal: String,
    sign_in: bool,
    refused: bool,
}

/// Runs `job` on Modal: `feed` sends what is owed, `keep` files each batch
/// of answers. A stop interrupts the driver, which ends its Sandboxes;
/// what was kept stays, and the next run owes the rest. Of the remote
/// work, only its counts are stored.
pub(crate) async fn run<T, K, Fed, Kept>(
    job: Job<'_>,
    feed: impl FnOnce(Feeder) -> Fed,
    mut keep: impl FnMut(Vec<Answer>) -> Kept,
) -> Result<Ran<T, K>>
where
    Fed: Future<Output = Result<(Feeder, T)>>,
    Kept: Future<Output = Result<K>>,
{
    let Job {
        what,
        group,
        owed,
        expected,
        model,
        on_modal,
        progress,
        stop,
    } = job;
    let threshold = on_modal.threshold;
    if !(on_modal.sign_in)().signed_in() {
        bail!(modal::not_signed_in(
            what,
            group,
            owed,
            threshold,
            "this machine is not signed in to Modal"
        ));
    }
    let driver = (on_modal.driver)()?;
    let options = driver.options.clone();
    let slicer = Slicer::new(expected, options.sandboxes, options.slicing);
    tracing::info!(
        owed,
        threshold,
        image = %options.image,
        gpu = %options.gpu,
        sandboxes = options.sandboxes,
        expected_secs = expected.as_secs(),
        slice_secs = slicer.budget.as_secs(),
        "embedding on Modal: {owed} {} owed, at least `{}` of {threshold}",
        what.noun(),
        what.param()
    );
    // The step's own, so it goes however the driver ends.
    let spool = tempfile::tempdir().context("make a folder for what Modal sends back")?;
    let mut child = driver
        .command(spool.path())?
        .spawn()
        .with_context(|| format!("start the Modal driver with {}", driver.node.display()))?;
    let stdin = child.stdin.take().context("the driver's stdin")?;
    let stdout = child.stdout.take().context("the driver's stdout")?;
    let stderr = child.stderr.take().context("the driver's stderr")?;
    let started = Instant::now();

    let feed = feed(Feeder { stdin, slicer });
    let feed = async move {
        let (feeder, fed) = feed.await?;
        feeder.finish().await?;
        anyhow::Ok(fed)
    };
    let collect = async {
        let mut said = Said {
            kept: Vec::new(),
            embedded: 0,
            truncated: 0,
            usage: modal::Usage::default(),
            failed: 0,
            first_error: None,
            fatal: None,
            wrong_model: None,
        };
        let mut lines = BufReader::new(stdout).lines();
        let mut batch: Vec<Answer> = Vec::new();
        loop {
            let line = lines.next_line().await.context("read the Modal driver")?;
            let ended = line.is_none();
            if let Some(line) = line {
                let reply = serde_json::from_str::<Reply>(&line)
                    .with_context(|| format!("the Modal driver said {line:.200}"))?;
                let (hash, vector, made_by) = match reply {
                    Reply::Vector {
                        hash,
                        vector,
                        cut,
                        model,
                    } => {
                        said.truncated += usize::from(cut);
                        (hash, vector, model)
                    }
                    Reply::Failed { failed, error } => {
                        said.failed += failed.len();
                        said.first_error.get_or_insert(error);
                        continue;
                    }
                    Reply::Fatal {
                        fatal,
                        sign_in,
                        refused,
                    } => {
                        said.fatal.get_or_insert(Fatal {
                            fatal,
                            sign_in,
                            refused,
                        });
                        continue;
                    }
                    Reply::Sandbox { sandbox_ms, ok } => {
                        said.usage.add(sandbox_ms, ok);
                        modal::report(progress, &said.usage, &options);
                        continue;
                    }
                };
                if let Err(why) =
                    modal::check_model(what, made_by.as_deref(), &model, &options.image)
                {
                    said.wrong_model = Some(why);
                    modal::interrupt(&child);
                    break;
                }
                batch.push(Answer { hash, vector });
            }
            if batch.len() >= what.kept_together() || (ended && !batch.is_empty()) {
                said.embedded += batch.len();
                said.kept.push(keep(std::mem::take(&mut batch)).await?);
                progress.metric(what.metric(), &[], said.embedded as i64);
            }
            if ended {
                break;
            }
        }
        anyhow::Ok(said)
    };
    let logged = async {
        let mut last = Vec::new();
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::info!(group, "{line}");
            last.push(line);
            if last.len() > 5 {
                last.remove(0);
            }
        }
        last
    };
    let watch = async {
        while !stop.requested() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        modal::interrupt(&child);
        std::future::pending::<()>().await
    };
    let (fed, said, last) = tokio::select! {
        out = async { tokio::join!(feed, collect, logged) } => out,
        () = watch => unreachable!("the watch never ends"),
    };
    let status = child.wait().await.context("wait for the Modal driver")?;
    let said = said?;
    if let Some(Fatal {
        fatal,
        sign_in,
        refused,
    }) = said.fatal
    {
        if sign_in {
            bail!(modal::not_signed_in(
                what,
                group,
                owed,
                threshold,
                &format!("Modal refused the sign-in ({fatal})")
            ));
        }
        if refused {
            bail!(modal::command_refused(what, &options.image, &fatal));
        }
        bail!("the Modal driver could not start: {fatal}");
    }
    if let Some(why) = said.wrong_model {
        bail!(why);
    }
    // The row's closing words on a run that ended well or was stopped. A
    // failed run says the same in its error, which the row shows instead.
    let spent = modal::summary(what, said.embedded, &said.usage, &options);
    tracing::info!(group, "{spent}");
    let stopped = stop.requested();
    let fed = if stopped { None } else { Some(fed?) };
    if !stopped && !status.success() {
        bail!(
            "the Modal driver exited {status}: {}. So far it {spent}",
            last.join(" | ")
        );
    }
    if !stopped && said.failed > 0 {
        bail!(
            "{} of {owed} {} could not be embedded on Modal ({}); the {} that were are \
             cached, and the next run sends the rest again. This run {spent}",
            said.failed,
            what.noun(),
            said.first_error.unwrap_or_default(),
            said.embedded
        );
    }
    progress.set_message(&spent);
    Ok(Ran {
        fed,
        kept: said.kept,
        embedded: said.embedded,
        truncated: said.truncated,
        took: started.elapsed(),
    })
}
