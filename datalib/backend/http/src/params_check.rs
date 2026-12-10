//! What each step whose program takes `--check` says of a config's params
//! before the app saves the config. The server runs `datalib-pipeline
//! check <root> --stdin --json` on the text, as the loop would run each
//! step's `--check`, and reads the `params` list it prints.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use datalib_config::{Diagnostic, Severity};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;

/// Longer than the runner gives one step's `--check` (30 s), since it
/// runs several at once and takes its own time to start.
const LIMIT: Duration = Duration::from_secs(90);

/// What `check --json` prints; its `config` list is what
/// `datalib_step_graph::config_check::check_text` says here too.
#[derive(Deserialize)]
struct Printed {
    params: Vec<Diagnostic>,
}

/// What the steps of `text`, the config of the library at `root`, say of
/// their params: a refusal drops its step, a warning does not. When the
/// check itself could not run, one warning that says so.
pub async fn params_check(root: &Path, text: &str) -> Vec<Diagnostic> {
    match run(root, text).await {
        Ok(found) => found,
        Err(e) => vec![Diagnostic::new(
            Severity::Warning,
            format!("no step's params were checked: {e:#}"),
        )],
    }
}

async fn run(root: &Path, text: &str) -> Result<Vec<Diagnostic>> {
    let bin = crate::binaries::resolve_pipeline_bin().context(
        "no datalib-pipeline was found next to datalib-http (or at $DATALIB_PIPELINE_BIN, \
         in $DATALIB_BINARY_DIR or on PATH)",
    )?;
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("check").arg(root).arg("--stdin").arg("--json");
    if let Some(dir) = crate::binaries::resolve_binary_dir() {
        cmd.arg("--binary-dir").arg(dir);
    }
    datalib_env::inherit_for_runner(cmd.as_std_mut());
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("start {}", bin.display()))?;
    let mut stdin = child.stdin.take().context("the check's stdin")?;
    stdin
        .write_all(text.as_bytes())
        .await
        .context("hand the config to the check")?;
    drop(stdin);
    let out = tokio::time::timeout(LIMIT, child.wait_with_output())
        .await
        .with_context(|| format!("the check did not finish within {LIMIT:?}"))??;
    // 0: nothing dropped; 2: something was, which `params` and the
    // server's own check of the text say. Anything else is the check
    // failing, not an answer.
    if !matches!(out.status.code(), Some(0 | 2)) {
        bail!(
            "datalib-pipeline check exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let printed: Printed =
        serde_json::from_slice(&out.stdout).context("read what datalib-pipeline check printed")?;
    Ok(printed.params)
}
