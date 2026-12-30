//! Single entrypoint for spawning the `latchkey` CLI.
//!
//! The curl it points latchkey at — `latchkey-curl-router` in front of
//! `curl-impersonate` — and how that pair is pinned and bumped:
//! `docs/dev/curl_impersonate.md`.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::OnceLock;

const ROUTER_BIN: &str = if cfg!(windows) {
    "latchkey-curl-router.exe"
} else {
    "latchkey-curl-router"
};
/// Where we publish the resolved router curl for the `latchkey` CLI.
const CURL_ENV_VAR: &str = "LATCHKEY_CURL";
/// Set by latchkey's callers to route every request through a gateway.
const GATEWAY_ENV_VAR: &str = datalib_env::LATCHKEY_GATEWAY;
/// A developer's explicit override, consulted after `LATCHKEY_CURL`.
const ROUTER_ENV_VAR: &str = "DATALIB_CURL_ROUTER";
/// Where `//third-party/latchkey-curl-shims` puts the router under
/// `_main/` (bzlmod's main-repo canonical name).
const RUNFILES_PATH: &str = "_main/third-party/latchkey-curl-shims/latchkey-curl-router";

static RESOLVED: OnceLock<Option<PathBuf>> = OnceLock::new();

#[derive(Debug, thiserror::Error)]
#[error(
    "could not locate {ROUTER_BIN}; set ${ROUTER_ENV_VAR} or ${CURL_ENV_VAR}, \
     or fetch it (`bazel build //third-party/latchkey-curl-shims`)"
)]
pub struct CurlRouterNotFound;

/// The bundled router curl, resolved once per process.
pub fn curl_router() -> Result<PathBuf, CurlRouterNotFound> {
    RESOLVED
        .get_or_init(resolve)
        .clone()
        .ok_or(CurlRouterNotFound)
}

fn is_gateway_mode(gateway: Option<&OsStr>) -> bool {
    matches!(gateway, Some(value) if !value.is_empty())
}

/// Whether [`latchkey_command`] should point `LATCHKEY_CURL` at the
/// router curl. Two reasons not to:
fn should_export_curl_router(existing_curl: Option<&OsStr>, gateway: Option<&OsStr>) -> bool {
    existing_curl.is_none() && !is_gateway_mode(gateway)
}

fn resolve() -> Option<PathBuf> {
    if let Some(p) = env_path(CURL_ENV_VAR) {
        return Some(p);
    }
    if let Some(p) = env_path(ROUTER_ENV_VAR) {
        return Some(p);
    }
    if let Some(p) = from_runfiles() {
        return Some(p);
    }
    if let Some(p) = from_exe_dir() {
        return Some(p);
    }
    which_on_path(ROUTER_BIN)
}

/// Look for the router curl next to `current_exe()`. This is how an
/// installed release (e.g. `~/.local/bin/datalib-step`) finds its
/// bundled `latchkey-curl-router` sibling without needing `~/.local/bin`
/// on `PATH` or any env override. Follow the symlink that
/// scripts/install.sh resolved to so we look in the real install dir,
/// not a shim dir.
fn from_exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let candidate = exe.parent()?.join(ROUTER_BIN);
    candidate.is_file().then_some(candidate)
}

fn env_path(name: &str) -> Option<PathBuf> {
    let v = std::env::var_os(name)?;
    let p = PathBuf::from(v);
    p.exists().then_some(p)
}

fn from_runfiles() -> Option<PathBuf> {
    // The `runfiles` crate's `Runfiles::create` only succeeds when one of
    // RUNFILES_DIR / RUNFILES_MANIFEST_FILE is set, which Bazel does for
    // `bazel run` and `bazel test`. Outside Bazel it returns Err and we
    // fall through. We use the method form rather than the `rlocation!`
    // macro because the macro requires `REPOSITORY_NAME` to be set at
    // compile time (which only happens when this crate is built by
    // rules_rust under Bazel — cargo builds it without that env var).
    let rf = runfiles::Runfiles::create().ok()?;
    let p = rf.rlocation(RUNFILES_PATH)?;
    p.exists().then_some(p)
}

fn which_on_path(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Re-exports of the ONE canonical latchkey pin and the user-facing
/// invocation hint (`datalib_runtime::node_runtime`) — re-exports
/// rather than literals so this crate and the provider crates cannot
/// drift from the hint text / staged tree (same discipline as the model
/// pins).
pub use datalib_runtime::node_runtime::{latchkey_cli_hint, LATCHKEY_VERSION};

/// `std::process::Command` for `latchkey` from the staged runtime tree
/// (`datalib_runtime::node_runtime::latchkey_command` decides; the
/// error says where it looked), with `LATCHKEY_CURL` set on it to the
/// router. Set on the command, never on this process: `set_var` is not
/// safe while other threads read the environment. If the router can't be
/// found, logs a warning and returns the `Command` anyway — callers may
/// still succeed against non-CF endpoints.
pub fn latchkey_command() -> anyhow::Result<std::process::Command> {
    let mut cmd = datalib_runtime::node_runtime::latchkey_command()?;
    point_at_curl_router(&mut cmd);
    Ok(cmd)
}

pub fn latchkey_tokio_command() -> anyhow::Result<tokio::process::Command> {
    Ok(tokio::process::Command::from(latchkey_command()?))
}

pub fn latchkey_curl_command(
    settings: &datalib_source_common::LatchkeySettings,
) -> anyhow::Result<tokio::process::Command> {
    Ok(curl_subcommand(latchkey_tokio_command()?, settings))
}

fn curl_subcommand(
    mut cmd: tokio::process::Command,
    settings: &datalib_source_common::LatchkeySettings,
) -> tokio::process::Command {
    if let Some(account) = settings.account() {
        cmd.arg("--account").arg(account);
    }
    cmd.arg("curl");
    cmd
}

const GATEWAY_SIGN_IN: &str = "Sign in again where the latchkey gateway that holds the \
                               credential is managed";

/// What an error should tell a person to do about a refused credential:
/// `local`, the commands for a latchkey on this machine, unless a gateway
/// holds the credentials. It ends without a full stop, for the caller's own.
pub fn sign_in_advice(local: &str) -> String {
    advice_for(
        is_gateway_mode(std::env::var_os(GATEWAY_ENV_VAR).as_deref()),
        local,
    )
    .to_string()
}

fn advice_for(gateway: bool, local: &str) -> &str {
    if gateway {
        GATEWAY_SIGN_IN
    } else {
        local
    }
}

/// Runs `latchkey auth browser <service>` for a service whose credential
/// a browser login mints from the session latchkey keeps
/// (`docs/dev/latchkey.md` §"Signing in again without a person"). While
/// that session lasts the login finishes in seconds with nobody at the
/// keyboard. Once it has gone the browser sits on the sign-in page, so
/// `limit` bounds the wait, and dropping the child closes the browser
/// with it.
pub async fn renew_by_browser_login(
    service: &str,
    settings: &datalib_source_common::LatchkeySettings,
    limit: std::time::Duration,
) -> anyhow::Result<()> {
    if crate::playback::current().is_some() {
        anyhow::bail!("a replayed download does not sign in");
    }
    if is_gateway_mode(std::env::var_os(GATEWAY_ENV_VAR).as_deref()) {
        anyhow::bail!("credentials are held by a latchkey gateway; sign in where it is managed");
    }
    let mut cmd = latchkey_tokio_command()?;
    if let Some(account) = settings.account() {
        cmd.arg("--account").arg(account);
    }
    cmd.args(datalib_runtime::latchkey_login::browser_login_args(service))
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(limit, cmd.output()).await {
        Ok(output) => output?,
        Err(_) => anyhow::bail!(
            "the browser did not sign in to {service} by itself within {}s; \
             its session has expired too, so sign in again",
            limit.as_secs()
        ),
    };
    if !output.status.success() {
        anyhow::bail!(
            "latchkey auth browser {service} exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// How long `latchkey services info` may take; it reads only the store.
const SERVICES_INFO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The name of the latchkey account `settings` sends `service`'s requests
/// as: the one it names, else the one credential latchkey holds for the
/// service, as `latchkey services info <service> --offline` lists them. A
/// service whose browser sign-in names its accounts names them by the
/// address that signed in. `None` when latchkey holds none or several
/// (every request is then refused), and in a replayed download, which
/// runs no latchkey.
pub async fn account_in_use(
    service: &str,
    settings: &datalib_source_common::LatchkeySettings,
) -> anyhow::Result<Option<String>> {
    if let Some(account) = settings.account() {
        return Ok(Some(account.to_string()));
    }
    if crate::playback::current().is_some() {
        return Ok(None);
    }
    let mut cmd = latchkey_tokio_command()?;
    cmd.args(["services", "info", service, "--offline"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(SERVICES_INFO_TIMEOUT, cmd.output()).await {
        Ok(output) => output?,
        Err(_) => anyhow::bail!(
            "latchkey services info {service} did not answer within {}s",
            SERVICES_INFO_TIMEOUT.as_secs()
        ),
    };
    if !output.status.success() {
        anyhow::bail!(
            "latchkey services info {service} exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let info: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| anyhow::anyhow!("latchkey services info {service}: not JSON: {e}"))?;
    Ok(only_account(&info))
}

/// The one account `services info` lists credentials for, if it lists
/// exactly one with a name.
fn only_account(info: &serde_json::Value) -> Option<String> {
    let accounts = info.get("credentials")?.as_object()?;
    let mut names = accounts.keys();
    match (names.next(), names.next()) {
        (Some(one), None) if !one.trim().is_empty() => Some(one.clone()),
        _ => None,
    }
}

fn point_at_curl_router(cmd: &mut std::process::Command) {
    let gateway = std::env::var_os(GATEWAY_ENV_VAR);
    // In gateway mode the gateway supplies its own router curl, so a
    // missing local one costs nothing and the warning would be misleading.
    if is_gateway_mode(gateway.as_deref()) {
        return;
    }
    match curl_router() {
        Ok(path) => {
            if should_export_curl_router(
                std::env::var_os(CURL_ENV_VAR).as_deref(),
                gateway.as_deref(),
            ) {
                cmd.env(CURL_ENV_VAR, path);
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "running latchkey without the bundled curl router; Cloudflare-protected endpoints will likely 403");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `services info`'s `credentials`, as latchkey 3.33.0 writes them:
    /// keyed by the account's name, the default account's being empty.
    #[test]
    fn the_account_in_use_is_the_one_credential_listed() {
        let info = |accounts: &[&str]| {
            let credentials: serde_json::Map<String, serde_json::Value> = accounts
                .iter()
                .map(|a| {
                    (
                        a.to_string(),
                        serde_json::json!({"credentialType": "oauth"}),
                    )
                })
                .collect();
            serde_json::json!({"type": "built-in", "credentials": credentials})
        };
        let picard = "picard@enterprise.starfleet";
        assert_eq!(only_account(&info(&[picard])).as_deref(), Some(picard));
        assert_eq!(
            only_account(&info(&[picard, "riker@enterprise.starfleet"])),
            None
        );
        assert_eq!(only_account(&info(&[])), None);
        assert_eq!(
            only_account(&info(&[""])),
            None,
            "the default account has no name"
        );
        assert_eq!(only_account(&serde_json::json!({"type": "built-in"})), None);
    }

    fn os(value: &str) -> &OsStr {
        OsStr::new(value)
    }

    /// With no gateway and nothing preset, we publish our router curl --
    /// the standalone app's configuration, where `latchkey curl` makes the
    /// request to the third party itself.
    #[test]
    fn exports_router_curl_when_latchkey_talks_to_the_third_party() {
        assert!(should_export_curl_router(None, None));
        assert!(should_export_curl_router(None, Some(os(""))));
    }

    /// `--account` is a latchkey **global** option: placed after the
    /// subcommand it is rejected outright. Nothing else in the tree
    /// asserts the order, and getting it wrong fails only at runtime
    /// against a real multi-account store -- which is exactly the setup
    /// nobody has while developing.
    #[test]
    fn account_selector_precedes_the_curl_subcommand() {
        let settings = datalib_source_common::LatchkeySettings {
            account: Some("thad@imbue.com".to_string()),
        };
        let cmd = curl_subcommand(tokio::process::Command::new("latchkey"), &settings);
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let account_at = args.iter().position(|a| a == "--account");
        let curl_at = args.iter().position(|a| a == "curl");
        let (Some(account_at), Some(curl_at)) = (account_at, curl_at) else {
            panic!("expected both `--account` and `curl` in {args:?}");
        };
        assert!(
            account_at < curl_at,
            "`--account` must precede the subcommand, got {args:?}",
        );
        assert_eq!(args[account_at + 1], "thad@imbue.com", "{args:?}");
    }

    /// The common case: no account configured means no selector at all,
    /// so latchkey resolves the single stored credential itself.
    #[test]
    fn no_account_configured_passes_no_selector() {
        let cmd = curl_subcommand(
            tokio::process::Command::new("latchkey"),
            &datalib_source_common::LatchkeySettings::default(),
        );
        let args: Vec<String> = cmd
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!args.iter().any(|a| a == "--account"), "{args:?}");
        assert!(args.iter().any(|a| a == "curl"), "{args:?}");
    }

    /// The router reached latchkey through `set_var` on this process,
    /// which races every thread reading the environment.
    #[test]
    fn the_router_is_set_on_the_command_not_on_this_process() {
        assert!(
            std::env::var_os(CURL_ENV_VAR).is_none()
                && !is_gateway_mode(std::env::var_os(GATEWAY_ENV_VAR).as_deref()),
            "the test's environment names a curl or a gateway already"
        );
        let router = curl_router().expect("the router is in this test's runfiles");
        let mut cmd = std::process::Command::new("latchkey");
        point_at_curl_router(&mut cmd);
        let set = cmd
            .get_envs()
            .find(|(name, _)| *name == CURL_ENV_VAR)
            .and_then(|(_, value)| value);
        assert_eq!(set, Some(router.as_os_str()));
        assert_eq!(std::env::var_os(CURL_ENV_VAR), None);
    }

    /// A caller's explicit `LATCHKEY_CURL` always wins.
    #[test]
    fn never_overrides_an_explicit_setting() {
        assert!(!should_export_curl_router(Some(os("/usr/bin/curl")), None));
        assert!(!should_export_curl_router(
            Some(os("/usr/bin/curl")),
            Some(os("http://127.0.0.1:9"))
        ));
    }

    /// In gateway mode the gateway's own router curl makes the request
    /// that reaches the third party. Putting one on the client hop instead
    /// would consume the marker header there and impersonate the hop to the
    /// gateway, leaving the one that matters unimpersonated.
    #[test]
    fn leaves_latchkey_curl_alone_in_gateway_mode() {
        assert!(!should_export_curl_router(
            None,
            Some(os("http://127.0.0.1:9"))
        ));
    }

    /// An error named `latchkey auth browser` behind a gateway too, where
    /// the credentials are not this machine's to change.
    #[test]
    fn the_sign_in_advice_follows_where_the_credential_lives() {
        let local = "Sign in with `latchkey auth browser slack`";
        assert_eq!(advice_for(false, local), local);
        let behind = advice_for(true, local);
        assert!(behind.contains("gateway"), "{behind}");
        assert!(!behind.contains("latchkey auth"), "{behind}");
    }

    /// A replayed download must never open a real browser: a test that
    /// replays a 401 would otherwise put a sign-in window on the screen
    /// of whoever runs it.
    #[tokio::test]
    async fn a_replayed_download_never_signs_in() {
        let tape = tempfile::tempdir().unwrap();
        let err = crate::playback::scope(
            tape.path(),
            renew_by_browser_login(
                "chatgpt",
                &datalib_source_common::LatchkeySettings::default(),
                std::time::Duration::from_secs(1),
            ),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("replayed"), "{err:#}");
    }

    #[test]
    fn treats_an_empty_gateway_setting_as_no_gateway() {
        assert!(!is_gateway_mode(None));
        assert!(!is_gateway_mode(Some(os(""))));
        assert!(is_gateway_mode(Some(os("http://127.0.0.1:9"))));
    }
}
