//! Locate the Node runtime and the npm package tree `latchkey` runs
//! from, so it needs no Node/npm on the host. Three places, in
//! order: `$DATALIB_RUNTIME_DIR`; `runtime/` beside the binaries (the
//! docker image, and the .app one level up); and the runtime a release
//! tarball names in a manifest beside its binaries, which is fetched
//! into the user's cache on first use — see `docs/dev/runtime_fetch.md`.
//! The fetch itself lives in `datalib_fetch` (this crate has no
//! dependencies, on purpose); a binary that wants it installs a
//! [`RuntimeFetcher`] through [`enable_fetch`].
//!
//! There is no other way to run a tool: no `npx` and no `latchkey` on the
//! host's `PATH`, whose packages would be unpinned.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub use crate::runtime_manifest::{AssetKind, Manifest, RuntimeAsset, MANIFEST_FILE};

/// Relative path of the Node executable inside `runtime/`.
#[cfg(not(windows))]
pub const NODE_REL: &str = "node/bin/node";
#[cfg(windows)]
pub const NODE_REL: &str = "node/bin/node.exe";

/// Every bundled tool starts with this. Without it, any program running
/// as the same user can send Node `SIGUSR1`, which opens its debugger on
/// localhost, and read a running latchkey's decrypted sign-ins out of
/// its memory (#1515). `scripts/latchkey-wrapper.sh` passes it too.
const DISABLE_DEBUG_SIGNAL: &str = "--disable-sigusr1";

/// Points at a staged `runtime/` tree, overriding the sibling lookup: for
/// a checkout build, which has no runtime beside it, and for a test that
/// stages one of its own. No install sets it, so a child is handed it only
/// where `DATALIB_CHILD_ENV` names it.
pub const RUNTIME_DIR_ENV: &str = "DATALIB_RUNTIME_DIR";

/// Entry script of the `latchkey` npm package inside a staged tree (its
/// package.json `bin` target): what the `latchkey` command runs.
pub const LATCHKEY_ENTRY_REL: &str = "node_modules/latchkey/dist/src/cli.js";

/// The ONE canonical latchkey version pin: the key into the staged
/// `runtime/latchkey/<version>/` tree, re-exported by
/// `datalib_etl_web::latchkey`.
/// `scripts/stage_runtime.sh` greps this constant to decide
/// what to stage — keep the `LATCHKEY_VERSION` name and string-literal
/// shape.
pub const LATCHKEY_VERSION: &str = "3.34.0";

/// The Modal SDK pin: the staged `runtime/modal/<version>/` tree the
/// `embed` step's Modal driver imports. `scripts/stage_runtime.sh` greps
/// this constant, and `//tools:version_pins_test` holds it equal to
/// `third-party/modal/runtime/package.json`.
pub const MODAL_SDK_VERSION: &str = "0.12.0";

/// The image builder version the Modal driver asks for, one the pinned SDK
/// supports. Left to the workspace's default, an older workspace's 2023.12
/// is refused by SDK 0.12.0 before any Sandbox starts. Raise it with the SDK.
pub const MODAL_IMAGE_BUILDER_VERSION: &str = "2025.06";

/// The SDK's ES module entry inside `runtime/modal/<version>/`.
pub const MODAL_SDK_ENTRY_REL: &str = "node_modules/modal/dist/index.js";

/// Left unset, latchkey pings its own usage counter once a day from any run.
/// `scripts/latchkey-wrapper.sh` sets it too, for a `latchkey` run by hand.
pub const LATCHKEY_DISABLE_COUNTING: &str = "LATCHKEY_DISABLE_COUNTING";

/// The latchkey invocation to show in user-facing instructions and
/// error messages: the app-bundled launcher when present (the
/// `latchkey` wrapper staged next to our binaries — see
/// `scripts/latchkey-wrapper.sh`), else the `npx` form.
/// Returns a shell-ready command prefix, quoted if the path needs it,
/// so callers can render e.g. `{hint} auth set slack …` and the user
/// can paste it verbatim.
pub fn latchkey_cli_hint() -> String {
    if let Ok(exe) = std::env::current_exe() {
        let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
        if let Some(dir) = exe.parent() {
            let wrapper = dir.join("latchkey");
            if wrapper.is_file() {
                return shell_quote(&wrapper.to_string_lossy());
            }
        }
    }
    format!("{LATCHKEY_DISABLE_COUNTING}=1 npx -y latchkey@{LATCHKEY_VERSION}")
}

/// Single-quote `s` for POSIX shells unless it's plainly safe. Good
/// enough for rendering paths inside copy-pasteable instructions.
pub fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._+-@%".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Resolve the runtime root, or `None` when there is none to run from.
pub fn runtime_root() -> Option<PathBuf> {
    resolve_root(&RuntimeEnv::current()).ok()
}

/// What the resolver reads from the environment, read once per lookup: a
/// test builds one rather than setting the variables on its process.
#[derive(Debug, Clone, Default)]
struct RuntimeEnv {
    /// [`RUNTIME_DIR_ENV`].
    runtime_dir: Option<PathBuf>,
}

impl RuntimeEnv {
    fn current() -> Self {
        RuntimeEnv {
            runtime_dir: std::env::var_os(RUNTIME_DIR_ENV).map(PathBuf::from),
        }
    }
}

/// Where the lookup went and why it missed, for the error message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Miss {
    pub looked_in: Vec<PathBuf>,
    pub fetch: FetchOutcome,
}

/// What the manifest-driven fetch had to say when the staged candidates
/// missed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
    /// `$DATALIB_RUNTIME_DIR` was set and is not a directory: the
    /// override is the whole answer.
    Overridden,
    /// A runtime was found, and it holds no `<kind>/<version>` tree
    /// with the entry script — a stale stage, or a pin that moved.
    NotInTree,
    /// No manifest beside the binary — a checkout build, or an
    /// installation that lost the file.
    NoManifest,
    /// The manifest could not be parsed.
    BadManifest(String),
    /// A manifest names a runtime, but this process installed no
    /// [`RuntimeFetcher`], so it was only looked for in the cache.
    NotEnabled { asset: String, cache: PathBuf },
    /// The fetcher ran and could not deliver.
    Failed { asset: String, reason: String },
}

fn resolve_root(env: &RuntimeEnv) -> Result<PathBuf, Miss> {
    if let Some(dir) = env.runtime_dir.clone() {
        // An explicitly-set override that doesn't exist is a
        // misconfiguration; still just miss (the caller reports where it
        // looked) but keep the check so we never return a dangling root.
        return if dir.is_dir() {
            Ok(dir)
        } else {
            Err(Miss {
                looked_in: vec![dir],
                fetch: FetchOutcome::Overridden,
            })
        };
    }
    let looked_in = runtime_root_candidates();
    if let Some(root) = looked_in.iter().find(|root| root.join(NODE_REL).is_file()) {
        return Ok(root.clone());
    }
    let mut looked_in = looked_in;
    match fetched_root() {
        Ok(root) => Ok(root.clone()),
        Err(outcome) => {
            if let FetchOutcome::NotEnabled { cache, .. } = &outcome {
                looked_in.push(cache.clone());
            }
            Err(Miss {
                looked_in,
                fetch: outcome.clone(),
            })
        }
    }
}

/// Where a staged tree is looked for when `$DATALIB_RUNTIME_DIR` is
/// unset: `runtime/` beside the running binary (the tarball layout), or
/// one level up (the .app's `Resources/{binaries,runtime}`).
fn runtime_root_candidates() -> Vec<PathBuf> {
    let Some(exe_dir) = exe_dir() else {
        return Vec::new();
    };
    let mut out = vec![exe_dir.join("runtime")];
    if let Some(up) = exe_dir.parent() {
        out.push(up.join("runtime"));
    }
    out
}

fn exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    exe.parent().map(Path::to_path_buf)
}

/// The manifest beside the running binary, read once per process. A
/// release tarball carries one; a checkout build and the .app do not.
pub fn manifest() -> Result<&'static Manifest, FetchOutcome> {
    static MANIFEST: OnceLock<Result<Manifest, FetchOutcome>> = OnceLock::new();
    MANIFEST
        .get_or_init(|| {
            let path = exe_dir()
                .map(|d| d.join(MANIFEST_FILE))
                .ok_or(FetchOutcome::NoManifest)?;
            let text = std::fs::read_to_string(&path).map_err(|_| FetchOutcome::NoManifest)?;
            Manifest::parse(&text)
                .map_err(|e| FetchOutcome::BadManifest(format!("{}: {e}", path.display())))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Where fetched runtimes live: `runtime/` in the machine cache
/// ([`crate::cache`]). A cache directory rather
/// than the data root so two roots on one machine share one copy and the
/// `latchkey` launcher can find it with no data root in hand.
pub fn runtime_cache_dir() -> Option<PathBuf> {
    Some(crate::cache::cache_dir()?.join("runtime"))
}

/// The tree a manifest's CPU runtime unpacks into: named by the asset's
/// sha256, so a directory that exists is one that was fetched, verified
/// and unpacked whole (the fetcher renames it into place last), and a
/// new release lands beside the old one rather than over it.
pub fn fetched_runtime_dir(cache_dir: &Path, asset: &RuntimeAsset) -> PathBuf {
    cache_dir.join(asset.dir_name())
}

/// Puts the runtime a manifest names in place and returns its root.
/// Implemented by `datalib_fetch`; this crate only knows the shape.
pub trait RuntimeFetcher: Send + Sync {
    fn fetch(&self, manifest: &Manifest, cache_dir: &Path) -> Result<PathBuf, String>;
}

static FETCHER: OnceLock<Box<dyn RuntimeFetcher>> = OnceLock::new();

/// Let a miss fetch. Called once, early, by the binaries that run
/// `latchkey` from a release tarball; a second call is
/// ignored. Must precede the first resolution: the result is cached.
pub fn enable_fetch(fetcher: Box<dyn RuntimeFetcher>) {
    let _ = FETCHER.set(fetcher);
}

/// The manifest's runtime, resolved at most once per process: a present
/// tree costs a stat, a missing one costs the fetch, and a fetch that
/// failed is not retried by the next `latchkey curl` in the same run.
fn fetched_root() -> Result<&'static PathBuf, FetchOutcome> {
    static FETCHED: OnceLock<Result<PathBuf, FetchOutcome>> = OnceLock::new();
    FETCHED
        .get_or_init(|| {
            let manifest = manifest()?;
            let cache = runtime_cache_dir().ok_or_else(|| FetchOutcome::Failed {
                asset: manifest.cpu().name.clone(),
                reason: "neither $XDG_CACHE_HOME nor $HOME is set, so there is no cache \
                         directory to fetch into"
                    .to_string(),
            })?;
            match FETCHER.get() {
                Some(fetcher) => {
                    fetcher
                        .fetch(manifest, &cache)
                        .map_err(|reason| FetchOutcome::Failed {
                            asset: manifest.cpu().name.clone(),
                            reason,
                        })
                }
                None => {
                    let dir = fetched_runtime_dir(&cache, manifest.cpu());
                    if dir.join(NODE_REL).is_file() {
                        Ok(dir)
                    } else {
                        Err(FetchOutcome::NotEnabled {
                            asset: manifest.cpu().name.clone(),
                            cache,
                        })
                    }
                }
            }
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// No staged tree holds `<kind>@<version>`. The message says where the lookup went and how to fix it,
/// because it is the first thing a tarball user sees when the runtime
/// could not be fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingRuntime {
    pub kind: &'static str,
    pub version: String,
    pub looked_in: Vec<PathBuf>,
    pub fetch: FetchOutcome,
}

impl fmt::Display for MissingRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "no bundled runtime for {}@{} — looked for `{}` under",
            self.kind, self.version, NODE_REL
        )?;
        if self.looked_in.is_empty() {
            write!(f, " (nowhere: the running binary's path is unknown)")?;
        }
        for dir in &self.looked_in {
            write!(f, " {}", dir.display())?;
        }
        match &self.fetch {
            FetchOutcome::Overridden => {
                write!(f, " ({RUNTIME_DIR_ENV} is set and is not a directory)")?
            }
            FetchOutcome::NotInTree => write!(
                f,
                " (a runtime is there, but holds no {}/{} tree with its entry script)",
                self.kind, self.version
            )?,
            FetchOutcome::NoManifest => write!(
                f,
                ". No `{MANIFEST_FILE}` beside the binary, so nothing says which runtime to fetch"
            )?,
            FetchOutcome::BadManifest(e) => write!(f, ". The runtime manifest is unreadable: {e}")?,
            FetchOutcome::NotEnabled { asset, .. } => write!(
                f,
                ". The manifest names {asset}, but this program does not fetch; \
                 `datalib-step pull-runtime` does"
            )?,
            FetchOutcome::Failed { asset, reason } => {
                write!(f, ". Fetching {asset} failed: {reason}")?
            }
        }
        write!(
            f,
            ". The .app and the docker image carry a `runtime/` tree beside \
             the binaries, and a release tarball fetches the one its manifest \
             names; in a checkout, `scripts/stage_runtime.sh` builds one and \
             {RUNTIME_DIR_ENV} names it."
        )
    }
}

impl std::error::Error for MissingRuntime {}

/// The one resolution every Node-based tool goes through: `entry_rel` of
/// the staged `<kind>/<version>` tree, run with the tree's Node.
pub fn tool_command(
    kind: &'static str,
    version: &str,
    entry_rel: &str,
) -> Result<Command, MissingRuntime> {
    tool_command_in(&RuntimeEnv::current(), kind, version, entry_rel)
}

fn tool_command_in(
    env: &RuntimeEnv,
    kind: &'static str,
    version: &str,
    entry_rel: &str,
) -> Result<Command, MissingRuntime> {
    let miss = match resolve_root(env) {
        Ok(root) => match command_in(&root, kind, version, entry_rel) {
            Some(cmd) => return Ok(cmd),
            None => Miss {
                looked_in: vec![root],
                fetch: FetchOutcome::NotInTree,
            },
        },
        Err(miss) => miss,
    };
    Err(MissingRuntime {
        kind,
        version: version.to_string(),
        looked_in: miss.looked_in,
        fetch: miss.fetch,
    })
}

/// `latchkey` at the ONE pin, through [`tool_command`], with its usage
/// count off.
pub fn latchkey_command() -> Result<Command, MissingRuntime> {
    let mut cmd = tool_command("latchkey", LATCHKEY_VERSION, LATCHKEY_ENTRY_REL)?;
    cmd.env(LATCHKEY_DISABLE_COUNTING, "1");
    Ok(cmd)
}

/// `Command` running `entry_rel` (a path under the staged tree, e.g.
/// `node_modules/latchkey/dist/src/cli.js`) of the bundled
/// `<kind>/<version>` package with the bundled Node. `None` unless both
/// the Node binary and the entry file are staged.
pub fn bundled_command(kind: &str, version: &str, entry_rel: &str) -> Option<Command> {
    bundled_command_in(&RuntimeEnv::current(), kind, version, entry_rel)
}

fn bundled_command_in(
    env: &RuntimeEnv,
    kind: &str,
    version: &str,
    entry_rel: &str,
) -> Option<Command> {
    command_in(&resolve_root(env).ok()?, kind, version, entry_rel)
}

/// The Node of the tree at `root`, as every tool there is run with.
/// `None` when the tree has none.
pub fn node_in(root: &Path) -> Option<Command> {
    let node = root.join(NODE_REL);
    if !node.is_file() {
        return None;
    }
    let mut cmd = Command::new(node);
    cmd.arg(DISABLE_DEBUG_SIGNAL);
    Some(cmd)
}

/// [`bundled_command`] against a tree the caller names rather than the
/// one the resolver would find.
pub fn command_in(root: &Path, kind: &str, version: &str, entry_rel: &str) -> Option<Command> {
    let entry = root.join(kind).join(version).join(entry_rel);
    if !entry.is_file() {
        return None;
    }
    let mut cmd = node_in(root)?;
    cmd.arg(entry);
    Some(cmd)
}

pub fn display_command(cmd: &Command) -> String {
    let mut s = cmd.get_program().to_string_lossy().into_owned();
    for a in cmd.get_args() {
        s.push(' ');
        s.push_str(&a.to_string_lossy());
    }
    s
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    /// End-to-end resolution against a synthetic staged tree, named as
    /// `$DATALIB_RUNTIME_DIR` would name it.
    #[test]
    fn bundled_command_resolves_staged_tree() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let node = base.join(NODE_REL);
        std::fs::create_dir_all(node.parent().unwrap()).unwrap();
        std::fs::write(&node, b"#!/bin/sh\n").unwrap();
        let entry = base.join("latchkey/1.2.3/node_modules/latchkey/dist/src/cli.js");
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::write(&entry, b"// cli\n").unwrap();

        let env = RuntimeEnv {
            runtime_dir: Some(base.clone()),
        };

        let cmd = bundled_command_in(
            &env,
            "latchkey",
            "1.2.3",
            "node_modules/latchkey/dist/src/cli.js",
        )
        .expect("staged tree should resolve");
        assert_eq!(cmd.get_program(), node.as_os_str());
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(
            args,
            vec![OsStr::new("--disable-sigusr1"), entry.as_os_str()]
        );
        assert_eq!(
            display_command(&cmd),
            format!("{} --disable-sigusr1 {}", node.display(), entry.display())
        );

        // Version not staged → miss.
        assert!(bundled_command_in(
            &env,
            "latchkey",
            "9.9.9",
            "node_modules/latchkey/dist/src/cli.js"
        )
        .is_none());
        // Entry file absent → miss.
        assert!(
            bundled_command_in(&env, "latchkey", "1.2.3", "node_modules/latchkey/nope.js")
                .is_none()
        );

        // A miss is an error that names the directory it looked in.
        let err = tool_command_in(&env, "latchkey", "9.9.9", "node_modules/latchkey/nope.js")
            .expect_err("a tool not in the tree does not run");
        assert_eq!(err.looked_in, vec![base.clone()]);
        assert_eq!(err.fetch, FetchOutcome::NotInTree);
        let text = err.to_string();
        assert!(text.contains("latchkey@9.9.9"), "{text}");
    }

    #[test]
    fn shell_quote_paths() {
        assert_eq!(
            shell_quote("/Applications/F.app/binaries/latchkey"),
            "/Applications/F.app/binaries/latchkey"
        );
        assert_eq!(
            shell_quote("/Users/a b/Datalib.app/latchkey"),
            "'/Users/a b/Datalib.app/latchkey'"
        );
        assert_eq!(shell_quote("a'b"), r"'a'\''b'");
    }
}
