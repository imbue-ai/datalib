//! What Datalib relies on the pinned latchkey for, checked against that
//! package: the scopes a sign-in asks for, where a request's credential
//! goes, and which service a request goes out under.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use datalib_runtime::latchkey_login::LOGIN_SCOPES;
use datalib_runtime::node_runtime::{latchkey_command, LATCHKEY_VERSION, RUNTIME_DIR_ENV};

const KEY: &str = "a2tra2tra2tra2tra2tra2tra2tra2tra2tra2tra2s=";

fn runfile(var: &str) -> PathBuf {
    let rel = std::env::var(var).unwrap_or_else(|_| panic!("{var} unset: is it on the test rule?"));
    runfiles::Runfiles::create()
        .expect("runfiles")
        .rlocation(&rel)
        .unwrap_or_else(|| panic!("{var}={rel} not in runfiles"))
}

/// The pinned latchkey, staged the way the runtime asset lays it out, run
/// with a store and key of `work`'s own. Every test sets the runtime
/// directory to the same staged tree.
fn latchkey(work: &Path) -> Command {
    static STAGED: OnceLock<PathBuf> = OnceLock::new();
    let tree = STAGED.get_or_init(|| {
        let tree = tempfile::tempdir().unwrap().keep();
        let node = tree.join("node/bin/node");
        std::fs::create_dir_all(node.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(runfile("NODE_RLOC"), &node).unwrap();
        // The package is a link inside the pnpm store, and it resolves its
        // dependencies from its siblings there, so the store is linked.
        let package = runfile("LATCHKEY_PACKAGE_RLOC");
        let staged = tree.join("latchkey").join(LATCHKEY_VERSION);
        std::fs::create_dir_all(&staged).unwrap();
        std::os::unix::fs::symlink(package.parent().unwrap(), staged.join("node_modules")).unwrap();
        std::env::set_var(RUNTIME_DIR_ENV, &tree);
        tree
    });
    assert_eq!(
        std::env::var_os(RUNTIME_DIR_ENV).as_deref(),
        Some(tree.as_os_str())
    );
    let mut cmd = latchkey_command().expect("staged tree");
    cmd.env("HOME", work)
        .env("LATCHKEY_DIRECTORY", work.join("latchkey"))
        .env("LATCHKEY_ENCRYPTION_KEY", KEY)
        .env("LATCHKEY_CURL", "/usr/bin/false");
    cmd
}

fn run(mut cmd: Command, what: &str) -> Vec<u8> {
    let out = cmd.output().expect("latchkey runs");
    assert!(
        out.status.success(),
        "{what}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// latchkey refuses a login whose `--scopes` names a scope it does not
/// offer the service, before a browser opens, so a bump that renamed or
/// dropped one would otherwise show up only as a failed sign-in.
#[test]
fn every_login_scope_is_one_the_pinned_latchkey_offers() {
    let work = tempfile::tempdir().unwrap();
    for (service, scopes) in LOGIN_SCOPES {
        let mut cmd = latchkey(work.path());
        cmd.args(["services", "info", service]);
        let info: serde_json::Value =
            serde_json::from_slice(&run(cmd, &format!("services info {service}"))).expect("JSON");
        let offered: Vec<&str> = info["capabilities"]["scopes"]
            .as_array()
            .unwrap_or_else(|| panic!("{service} offers no scopes: {info}"))
            .iter()
            .filter_map(|s| s.as_str())
            .collect();
        for scope in *scopes {
            assert!(
                offered.contains(scope),
                "latchkey {LATCHKEY_VERSION} does not offer {service} the scope {scope}; \
                 it offers {offered:?}"
            );
        }
    }
}

/// `docs/dev/latchkey.md` says a request's credential is not on curl's
/// command line, where any program on the machine can read it with `ps`.
/// A stand-in curl records the arguments it was started with and the
/// config file it inherited.
#[test]
fn a_requests_credential_is_not_on_curls_command_line() {
    let work = tempfile::tempdir().unwrap();
    let secret = "xoxp-a-secret-that-only-the-config-file-may-hold";
    let mut set = latchkey(work.path());
    set.args(["auth", "set", "slack", "-H"])
        .arg(format!("Authorization: Bearer {secret}"));
    run(set, "auth set slack");

    let (argv, config) = send(work.path(), "https://slack.com/api/auth.test");
    assert!(
        !argv.contains(secret),
        "the credential is on curl's command line: {argv}"
    );
    assert!(
        config.contains(secret),
        "the stand-in curl got neither the credential nor a config file holding it; argv: {argv}"
    );
}

/// The arguments a stand-in curl was started with for `url`, and the
/// config file it inherited.
fn send(work: &Path, url: &str) -> (String, String) {
    let argv = work.join("argv");
    let config = work.join("config");
    let curl = work.join("curl");
    std::fs::write(
        &curl,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nfor a in \"$@\"; do case \"$a\" in /dev/fd/*) cat \"$a\" > '{}';; esac; done\n",
            argv.display(),
            config.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&curl, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut request = latchkey(work);
    request
        .env("LATCHKEY_CURL", &curl)
        .args(["curl", "-sS", url]);
    run(request, &format!("latchkey curl {url}"));
    let argv = std::fs::read_to_string(&argv).expect("the stand-in curl ran");
    (argv, std::fs::read_to_string(&config).unwrap_or_default())
}

/// The Google Chat source learns who is signed in from Google's OpenID
/// userinfo (`google_chat::ingest::api::USERINFO`), sent with its
/// `google-chat` credential. A latchkey whose `google-chat` does not
/// claim that address refuses it as "No service matches URL", which ends
/// every Google Chat sync as a refused sign-in.
#[test]
fn google_chats_credential_goes_on_the_userinfo_request() {
    let work = tempfile::tempdir().unwrap();
    let token = "ya29.a-google-chat-token";
    let mut set = latchkey(work.path());
    set.args(["auth", "set", "google-chat", "-H"])
        .arg(format!("Authorization: Bearer {token}"));
    run(set, "auth set google-chat");
    let (argv, config) = send(
        work.path(),
        "https://openidconnect.googleapis.com/v1/userinfo",
    );
    assert!(
        config.contains(token),
        "the userinfo request went out without google-chat's credential; argv: {argv}"
    );
}
