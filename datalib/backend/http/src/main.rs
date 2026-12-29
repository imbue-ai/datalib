//! `datalib-http` — single-binary search backend.

use clap::Parser;
use datalib_cli_help::Example;
use datalib_http::{router, AllowedHosts, ApiToken, FrameAncestors, ReadOnly};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

const DEFAULT_BIND: &str = "127.0.0.1:8731";

const LONG_ABOUT: &str = "\
Serve the Datalib app for one data root: the web UI, its API, and the \
sync loop, which runs the root's config.toml the way datalib-pipeline does.

It listens on 127.0.0.1:8731, or DATALIB_BIND (127.0.0.1:0 lets the OS \
pick a port). Every route needs the API token it writes to \
<data_root>/system/api-token on each start, sent as \
`Authorization: Bearer <token>`; DATALIB_TOKEN pins it instead. The \
guides <origin>/agent/config.md and <origin>/agent/cards.md need no token. \
A request that carries the token is answered whatever name it was sent to; \
one that does not only when sent to localhost, a name under .localhost, \
127.0.0.1, [::1] or a name DATALIB_ALLOWED_HOSTS lists \
(`datalib.lan *.proxy.example`, no port); sent anywhere else, it gets a 421. \
With --read-only it answers only the routes that read, and starts \
only the applets that say they answer only reads, so a visitor holding \
the token still cannot change the library or run a program.";

const EXAMPLES: &[Example] = &[
    Example {
        what: "serve the app for a data root, opening a browser at a terminal",
        command: "datalib-http ~/datalib",
    },
    Example {
        what: "serve a new root, writing its starter config first (`datalib-pipeline init` writes it without a server)",
        command: "datalib-http ~/datalib --init",
    },
    Example {
        what: "serve it to a script: any free port, no browser, and the URL (token included) in a file",
        command: "DATALIB_BIND=127.0.0.1:0 datalib-http ~/datalib --no-open --url-file ~/datalib-url",
    },
];

#[derive(Debug, Parser)]
#[command(
    name = "datalib-http",
    bin_name = "datalib-http",
    version = datalib_runtime::build_id::DATALIB_VERSION,
    about = "Serve the Datalib app (web UI, API and sync loop) for one data root.",
    long_about = LONG_ABOUT,
    after_help = datalib_cli_help::render(EXAMPLES),
)]
struct Args {
    /// Data root directory written by the pipeline. Created if
    /// absent; an empty root produces an empty search index.
    data_root: PathBuf,

    /// Skip opening the default browser at the listening URL. It opens
    /// only when stdout is a terminal, so an agent's or a script's run
    /// never steals the focus; pass this to skip it at a terminal too.
    #[arg(long)]
    no_open: bool,

    /// After binding, write the launch URL, token included, to this file.
    /// With `DATALIB_BIND=127.0.0.1:0` this is the race-free way for a
    /// script to learn the ephemeral port: poll for the file instead of
    /// parsing log output or pre-allocating a port. Any process of the same
    /// user can read the file while it exists, whatever its mode.
    #[arg(long)]
    url_file: Option<PathBuf>,

    /// After binding, write the launch URL, token included, as the first
    /// line of stdout, for a parent holding the other end of a pipe (the
    /// desktop app). Nothing lands on disk, so no other process can read it.
    #[arg(long)]
    url_stdout: bool,

    /// Run every sync as if it were this instant (RFC 3339, with an
    /// offset) rather than the clock's, as `datalib-pipeline --now` does for
    /// one run: for building fixtures, never for a person's root.
    #[arg(long, value_parser = rfc3339)]
    now: Option<String>,

    /// Write the starter `config.toml` first, when the root has none, so
    /// the app opens on the Dashboard rather than the first-run screen.
    /// The desktop app passes it for a library it has just created.
    /// From a script, `datalib-pipeline init <data_root>` writes the same config
    /// without starting a server.
    #[arg(long)]
    init: bool,

    /// Answer only the routes that read, and start only the applets that
    /// say they answer only reads: for a library served to visitors who
    /// hold the token, such as a demo on the web. Each applet is started
    /// with `--read-only` too.
    #[arg(long)]
    read_only: bool,
}

fn rfc3339(s: &str) -> Result<String, String> {
    datalib_time::parse_strict(s)
        .map(|_| s.to_string())
        .map_err(|e| format!("not RFC 3339 with an offset: {e}"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    datalib_sql_work::install();
    // Absolute before anything uses it: a step and an applet run with the
    // root as their working directory, and would resolve a relative one a
    // second time.
    let root = std::path::absolute(&args.data_root)
        .map_err(|e| anyhow::anyhow!("data root {}: {e}", args.data_root.display()))?;
    // The connect flow runs `latchkey`; from a release tarball that
    // ships no `runtime/`, the first one fetches the manifest's.
    datalib_fetch::enable_runtime_fetch();

    // First, so a spawner that asked for the watch and forgot the pipe is
    // refused before anything under the root is touched.
    let (parent_gone_tx, parent_gone) = tokio::sync::oneshot::channel();
    datalib_parent_watch::exit_with_parent(move || {
        let _ = parent_gone_tx.send(());
        // Graceful shutdown waits for in-flight requests. One that never
        // ends must not become the very leak this watch exists to stop.
        std::thread::sleep(PARENT_GONE_DEADLINE);
        datalib_parent_watch::report(&format!(
            "datalib-http: parent gone and shutdown still running after {}s, exiting",
            PARENT_GONE_DEADLINE.as_secs()
        ));
        std::process::exit(0);
    })
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    // Before the url file: a spawner may signal the moment it sees it,
    // and a SIGINT that lands before its handler kills the process.
    let signals = ShutdownSignals::register()?;
    let bind = std::env::var("DATALIB_BIND").unwrap_or_else(|_| DEFAULT_BIND.into());
    let created = !root.exists();

    // Claim the root before anything under `system/` is written —
    // including the token below, which a refused server would
    // otherwise clobber on its way out, and the run store the log
    // goes to. Held for the life of the process; the kernel releases
    // it if we die. A refusal is the one message that reaches only
    // stderr, through the error this returns.
    let mut root_lock =
        datalib_http::lock::DataRootLock::acquire(&root).map_err(|e| anyhow::anyhow!("{e}"))?;

    // Dropped at the very end of `main`: that drop is the final flush.
    let _log = datalib_http::logging::init(&root);
    datalib_http::boot::clear_protected_temp(&root);

    if args.init && datalib_http::starter::write_starter_config(&root)? {
        tracing::info!("wrote the starter config");
    }

    // `build_state` creates the root when absent; the log line here just
    // makes the first-run case visible.
    if created {
        tracing::info!("data root: {} (created)", root.display());
    } else {
        tracing::info!("data root: {}", root.display());
    }
    datalib_http::connect::log_latchkey_setup();

    // Minted before the URL is written out below, because the URL
    // carries it: the browser (and the Tauri webview) authenticate by
    // loading `<url>?token=…` once, then ride the session cookie.
    let api_token = ApiToken::mint(&root)?;
    datalib_http::auth::refuse_retired_env()?;
    let frame_ancestors = FrameAncestors::from_env()?;
    if frame_ancestors != FrameAncestors::default() {
        tracing::info!(
            "the app page may be framed by {}",
            frame_ancestors.sources()
        );
    }

    let allowed_hosts = AllowedHosts::from_env()?;
    if !allowed_hosts.names().is_empty() {
        tracing::info!(
            "answers to {} without a token, besides the loopback names",
            allowed_hosts.names().join(" ")
        );
    }
    let read_only = if args.read_only {
        ReadOnly::On
    } else {
        ReadOnly::Off
    };
    if read_only.is_on() {
        tracing::info!("serving the library read-only: every route but its reads is refused");
    }

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    // The app opens on the Dashboard (`/`, `dashboardView()`): what
    // needs the person, their library and their sources. A root with no
    // config gets the first-run screen there instead.
    let url = format!("{base_url}/?token={}", api_token.value());
    // Record where we ended up, so a later would-be owner's refusal can
    // point at this server instead of just saying "taken".
    root_lock.write_url(&base_url);
    tracing::info!("datalib-http listening on {base_url}");
    tracing::info!("api token: {}", api_token.token_file().display());
    // Only to a terminal, for a person to click. Stderr anywhere else may be
    // kept (a supervisor's log, a file), and what keeps it is readable by
    // any process of this user, however tight its mode: that is a way to
    // the library that a protected folder does not guard. There are no bars
    // in this process for it to collide with.
    if std::io::stderr().is_terminal() {
        #[allow(clippy::disallowed_macros)]
        {
            eprintln!("open: {url}");
        }
    }

    // Write the bound URL to `--url-file` or stdout, for a waiting parent
    // process, as soon as it is known — before the (potentially slow) backend assembly below,
    // so the parent can point a webview/browser at it and let requests
    // queue in the listen backlog until `axum::serve` starts.
    if let Some(url_file) = &args.url_file {
        write_url_file(url_file, &url)?;
    }
    if args.url_stdout {
        writeln!(std::io::stdout(), "{url}")
            .map_err(|e| anyhow::anyhow!("write the url to stdout: {e}"))?;
    }

    if !args.no_open && std::io::stdout().is_terminal() {
        // Best-effort browser open. We don't propagate the error
        // because most users will already have the tab from a prior
        // run (and `webbrowser::open` returns Ok in that case anyway).
        if let Err(e) = webbrowser::open(&url) {
            tracing::warn!("could not open browser at {base_url}: {e} (pass --no-open to silence)");
        }
    }

    // Everything root-derived (the app stores, the config
    // path, the supervisor loop) is assembled by the bootstrap shared with
    // the Tauri shell — see `datalib_http::boot`.
    let state = datalib_http::build_state(
        root,
        datalib_http::binaries::resolve_binary_dir(),
        args.now.clone(),
        api_token,
        frame_ancestors,
        allowed_hosts,
        read_only,
    )
    .await?;

    tracing::info!("config: {}", state.config_path().display());

    // Serve until a signal, then stop the applets and the loop's steps
    // on the way out.
    let applets = state.applets.clone();
    let sync = state.sync.clone();
    let app = state.app.clone();
    let shutting_down = state.shutting_down.clone();
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async move {
            terminated(signals, parent_gone).await;
            shutting_down.fire();
        })
        .await?;
    tracing::info!("datalib-http: shutting down, stopping applets and syncs");
    applets.shutdown();
    let steps_stopped = sync.shutdown(SYNC_STOP_WAIT).await;
    app.close().await;
    if !steps_stopped {
        // A step still checkpointing on its SIGINT would be SIGKILLed by
        // the runtime's teardown, which drops its handle. Exiting instead
        // leaves it to finish stopping, and the next boot closes the run.
        tracing::info!("datalib-http: steps still stopping; exiting without waiting for them");
        drop(_log);
        std::process::exit(0);
    }
    Ok(())
}

/// Graceful shutdown waits for every open connection to end. The
/// `/api/sync/stream` tail an open tab holds ends on `ShuttingDown`, so
/// one still open this long after the cause is something else stuck — a
/// request that never finished arriving, a hung proxied call — and the
/// process exits instead. Exiting here skips stopping the applets and
/// the loop's steps; they notice their parent pipe close.
const SHUTDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);
/// How much of [`SHUTDOWN_DEADLINE`] the loop gets to see its steps go.
const SYNC_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// Longer for a dead parent: nobody is watching, and the desktop shell's
/// own kill is the fallback there.
const PARENT_GONE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The signals that end the server, registered when this is built rather
/// than when the shutdown future is first polled (axum spawns it, so that
/// is some time after serving starts). One interrupt stream serves both
/// Ctrl-Cs, so a second one is seen however soon it follows the first.
struct ShutdownSignals {
    interrupt: Interrupt,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
type Interrupt = tokio::signal::unix::Signal;
#[cfg(windows)]
type Interrupt = tokio::signal::windows::CtrlC;

impl ShutdownSignals {
    fn register() -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            Ok(Self {
                interrupt: signal(SignalKind::interrupt())?,
                terminate: signal(SignalKind::terminate())?,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                interrupt: tokio::signal::windows::ctrl_c()?,
            })
        }
    }
}

/// Resolves on the first Ctrl-C, SIGTERM or the parent pipe closing —
/// and from then on arms the two ways out of a shutdown that will not
/// finish: a second Ctrl-C ends the process at once, and
/// [`SHUTDOWN_DEADLINE`] ends it regardless. Without those, the first
/// Ctrl-C closes the listener and nothing more, and tokio's installed
/// handler swallows every Ctrl-C after it.
async fn terminated(mut signals: ShutdownSignals, parent_gone: tokio::sync::oneshot::Receiver<()>) {
    #[cfg(unix)]
    let terminate = signals.terminate.recv();
    #[cfg(not(unix))]
    let terminate = std::future::pending::<Option<()>>();
    // `Err` is the sender dropped without firing: the watch was never
    // armed (no `DATALIB_PARENT_PIPE`), so there is no parent to outlive.
    let parent_gone = async {
        if parent_gone.await.is_err() {
            std::future::pending::<()>().await;
        }
    };

    tokio::select! {
        _ = signals.interrupt.recv() => {
            tracing::info!("datalib-http: interrupted, shutting down (Ctrl-C again to exit now)");
        }
        _ = terminate => {
            tracing::info!("datalib-http: terminated, shutting down");
        }
        _ = parent_gone => {
            tracing::info!("datalib-http: parent process gone, shutting down");
        }
    }

    let mut interrupt = signals.interrupt;
    tokio::spawn(async move {
        interrupt.recv().await;
        datalib_parent_watch::report("datalib-http: interrupted again, exiting now");
        std::process::exit(130);
    });
    // A plain thread, so it fires even if the runtime is what is stuck.
    // The applets outlive nothing: their stdin pipe closes with us.
    std::thread::spawn(|| {
        std::thread::sleep(SHUTDOWN_DEADLINE);
        datalib_parent_watch::report(&format!(
            "datalib-http: shutdown still running after {}s (an open connection never ended), exiting",
            SHUTDOWN_DEADLINE.as_secs()
        ));
        std::process::exit(0);
    });
}

/// The URL carries the API token, and this file usually lands in a
/// shared /tmp, where someone else may have left a link at its path.
fn write_url_file(path: &Path, url: &str) -> anyhow::Result<()> {
    datalib_runtime::atomic::write_owner_only(path, url.as_bytes())
        .map_err(|e| anyhow::anyhow!("write --url-file {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    /// The URL went through a link left at the path, into whatever file
    /// it named, and was readable by others until a chmod after it.
    #[cfg(unix)]
    #[test]
    fn the_url_file_is_owner_only_and_never_written_through_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::write(&elsewhere, "untouched").unwrap();
        let path = dir.path().join("url");
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();

        super::write_url_file(&path, "http://127.0.0.1:1/?token=t").unwrap();

        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "untouched");
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert!(meta.file_type().is_file(), "{meta:?}");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "http://127.0.0.1:1/?token=t"
        );
    }

    #[test]
    fn the_help_examples_parse() {
        super::Args::command().debug_assert();
        datalib_cli_help::assert_examples_parse(super::Args::command(), super::EXAMPLES);
    }

    #[test]
    fn the_commands_the_docs_show_parse() {
        let commands = datalib_agent_docs::commands_running("datalib-http");
        assert!(!commands.is_empty(), "no doc runs datalib-http");
        datalib_cli_help::assert_argvs_parse(super::Args::command(), &commands);
    }

    #[test]
    fn version_flag_prints_the_workspace_version() {
        datalib_cli_help::assert_version_flag_prints(
            super::Args::command(),
            datalib_runtime::build_id::DATALIB_VERSION,
        );
    }
}
