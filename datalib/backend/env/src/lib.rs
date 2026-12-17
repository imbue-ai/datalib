//! The environment variables Datalib's processes hand each other: the
//! gateway to an applet, anything to latchkey. The ones the runner sets
//! for a step are the step protocol's, in `datalib_step_protocol::env`. One
//! spelling per name, so the side that sets a variable and the side that
//! reads it cannot drift apart silently; and the short list of what a
//! child is handed of its parent's own environment ([`inherit_only`]).
//! No dependencies, so every binary can link it. What each variable
//! carries is in `docs/dev/step_protocol.md` and `docs/dev/applets.md`.

pub mod secret_file;

macro_rules! names {
    ($list:ident: $($name:ident),* $(,)?) => {
        $(pub const $name: &str = stringify!($name);)*
        pub const $list: &[&str] = &[$($name),*];
    };
}

// The knobs `datalib-step` reads, which a config sets in its `[env]`
// table. The runner hands them on like any other variable there.
names! { DATALIB_STEP_KNOBS:
    DATALIB_STEP_CHECKPOINT_CADENCE,
    DATALIB_STEP_RENDER_PAGES,
    DATALIB_STEP_MODAL_MAX_SANDBOXES,
}

// `DATALIB_READ_ONLY` is also the server's own switch: set to `1`, it
// answers only reads, and hands the same to each applet it starts.
names! { APPLET_PROTOCOL:
    DATALIB_APPLET_ID,
    DATALIB_APPLET_BASE,
    DATALIB_APPLET_SECRET_FILE,
    DATALIB_READ_ONLY,
}

/// Whether [`DATALIB_READ_ONLY`] asks for a read-only library: `1` does,
/// unset or empty does not, and anything else is refused, so a typo does
/// not leave a library open to writes.
pub fn read_only() -> Result<bool, String> {
    match std::env::var(DATALIB_READ_ONLY) {
        Err(std::env::VarError::NotPresent) => Ok(false),
        Err(e) => Err(format!("{DATALIB_READ_ONLY}: {e}")),
        Ok(v) => read_only_from(&v),
    }
}

fn read_only_from(value: &str) -> Result<bool, String> {
    match value {
        "" => Ok(false),
        "1" => Ok(true),
        other => Err(format!(
            "{DATALIB_READ_ONLY} is {other:?}: set it to 1 to serve the library \
             read-only, or leave it unset"
        )),
    }
}

/// What an applet started with [`DATALIB_READ_ONLY`] adds to its ready
/// line, after a space, to say it refuses every route but its reads.
pub const APPLET_READY_READ_ONLY: &str = "read_only";

/// The header the gateway sends an applet's secret in, the value of the
/// file [`DATALIB_APPLET_SECRET_FILE`] names. Lower-case, as axum and the
/// applets' hand-rolled parser present header names.
pub const APPLET_SECRET_HEADER: &str = "x-datalib-applet-secret";

names! { LATCHKEY:
    LATCHKEY_GATEWAY,
    LATCHKEY_ENCRYPTION_KEY,
    LATCHKEY_KEYRING_SERVICE_NAME,
}

/// macOS's allocator setting the runner turns to `0` for every step:
/// otherwise it keeps freed large blocks for reuse, and a step that churns
/// big buffers holds gigabytes it no longer uses.
pub const MALLOC_LARGE_CACHE: &str = "MallocLargeCache";

/// The variables WhatsApp's and Signal's ingests read their backup secret
/// from, and Beeper's its API token, when their params name none. A step
/// is handed them only when its params name them, as the wizard writes.
pub const WHATSAPP_BACKUP_DECRYPTION_KEY: &str = "WHATSAPP_BACKUP_DECRYPTION_KEY";
pub const SIGNAL_BACKUP_PASSPHRASE: &str = "SIGNAL_BACKUP_PASSPHRASE";
pub const BEEPER_API_TOKEN: &str = "BEEPER_API_TOKEN";

/// Set by the desktop app on the server of a library in the protected
/// folder, whose latchkey store a person's terminal cannot reach. Children
/// are not handed it.
pub const DATALIB_PROTECTED_LIBRARY: &str = "DATALIB_PROTECTED_LIBRARY";

/// Set, to `1`, where the runner and everything it starts already run
/// inside a macOS sandbox that refuses the network: Bazel's, in a test.
/// macOS cannot put a sandbox inside another, so the runner then starts a
/// step with no network as it is (`datalib_step_sandbox`). Read on a mac
/// only, and only by the runner.
pub const DATALIB_OUTER_SANDBOX: &str = "DATALIB_OUTER_SANDBOX";

/// Set to `off` to start every step and applet as it is, whatever its
/// `network`: nothing is held and no refused attempt is reported
/// (`datalib_step_sandbox::Holds`). For a kernel that refuses the hold,
/// such as gVisor, where a step with no network cannot otherwise start.
/// Unset or `on` holds; any other value is refused. Read by the runner
/// and by the server's applet gateway, each of which logs a warning once
/// when it is `off`.
pub const DATALIB_STEP_SANDBOX: &str = "DATALIB_STEP_SANDBOX";

/// Names of more variables every child is handed, comma-separated: for a
/// custom step or applet that reads one of its own, a switch a person
/// debugging sets, a checkout's launcher, or a test harness.
pub const DATALIB_CHILD_ENV: &str = "DATALIB_CHILD_ENV";

/// Set to anything but empty to log a heavy statement with its parameters'
/// values in place (`datalib_sql_work`), for debugging one's own library.
/// It reaches a step or an applet only where [`DATALIB_CHILD_ENV`] names it.
pub const DATALIB_SQL_VALUES: &str = "DATALIB_SQL_VALUES";

/// A folder `datalib_sql_work` records every statement a process runs in,
/// with the file it ran on, for the fixture sync's scan check. No child
/// is handed it by default: the fixture sync names it in
/// [`DATALIB_CHILD_ENV`], as every test names its own switches.
pub const DATALIB_SQL_CENSUS: &str = "DATALIB_SQL_CENSUS";

/// How many threads the embedder computes on where its caller leaves that
/// to llama.cpp, which otherwise takes four on any machine. Tests set it
/// (`.bazelrc`), since several of them share CI's cores, and name it in
/// [`DATALIB_CHILD_ENV`] for it to reach a step or an applet.
pub const DATALIB_EMBED_THREADS: &str = "DATALIB_EMBED_THREADS";

/// A child process, for what of this process's environment it is handed
/// ([`hands_down`]). Nothing else is: the server's API token, a latchkey
/// key meant for latchkey, a key one source reads, a variable a person
/// exported for something else entirely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Child {
    /// A step: the built-in step program, a package's or a custom one.
    /// Any of them may run `latchkey curl`.
    Step,
    /// An applet the gateway serves, a package's included.
    Applet,
    /// latchkey itself, run by the server's sign-in wizard.
    Latchkey,
    /// The `embed` step's driver of Modal's SDK, run on the bundled Node
    /// (`datalib_step::modal`).
    Modal,
}

/// What every child needs to run at all: where programs, home and
/// scratch space are, the locale and zone, the proxy and certificates a
/// network may require, and how this build logs. No variable of Datalib's
/// own is here: a launcher, a test or a person debugging names the ones
/// it sets in [`DATALIB_CHILD_ENV`], and what a step or an applet must be
/// told, such as the models folder, its parent sets on it.
const EVERY_CHILD: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "USERNAME",
    "USERPROFILE",
    "SystemRoot",
    "TMPDIR",
    "TMP",
    "TEMP",
    "TZ",
    "LANG",
    "LANGUAGE",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "RUST_LOG",
    "RUST_BACKTRACE",
    "RUST_LIB_BACKTRACE",
    // Bazel's, so a child of a test finds its runfiles and keeps out of
    // the host's caches.
    "RUNFILES_DIR",
    "RUNFILES_MANIFEST_FILE",
    "TEST_SRCDIR",
    "TEST_TMPDIR",
];

/// What latchkey reads beyond its own `LATCHKEY_*`: the session bus its
/// keyring is reached on, the display a browser login opens on, the
/// browsers Playwright has installed, and the router curl we hand it.
const LATCHKEY_ALSO: &[&str] = &[
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "PLAYWRIGHT_BROWSERS_PATH",
    "DATALIB_CURL_ROUTER",
];

/// What Modal's SDK signs in with and is pointed by, beyond every child's.
/// A step is not handed these: a sync's runner passes them on only when
/// [`DATALIB_CHILD_ENV`] names them.
const MODAL_ALSO: &[&str] = &[
    "MODAL_TOKEN_ID",
    "MODAL_TOKEN_SECRET",
    "MODAL_PROFILE",
    "MODAL_CONFIG_PATH",
    "MODAL_ENVIRONMENT",
    "MODAL_SERVER_URL",
];

/// Whether `child` is handed the variable `name` from this process's
/// environment. `also` names more, from wherever the caller learned of
/// them (a step's params, [`DATALIB_CHILD_ENV`]).
pub fn hands_down(name: &str, child: Child, also: &[String]) -> bool {
    let latchkey = |name: &str| name.starts_with("LATCHKEY_") || LATCHKEY_ALSO.contains(&name);
    EVERY_CHILD.contains(&name)
        || name.starts_with("LC_")
        || also.iter().any(|a| a == name)
        || match child {
            Child::Step => latchkey(name),
            Child::Latchkey => latchkey(name),
            Child::Applet => false,
            Child::Modal => MODAL_ALSO.contains(&name),
        }
}

/// The names [`DATALIB_CHILD_ENV`] lists.
pub fn child_env_names(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect()
}

/// What the server keeps from the runner it starts, `datalib-pipeline
/// serve`: its own API token and address, and the protected-library flag
/// no child is handed. The runner gets the rest of the server's
/// environment, the one a person's terminal would give it, because it is
/// the runner that hands each step only what [`hands_down`] allows and
/// the variables the step's params name, and a source added later may
/// name any variable.
const KEPT_FROM_THE_RUNNER: &[&str] = &["DATALIB_TOKEN", "DATALIB_BIND", DATALIB_PROTECTED_LIBRARY];

/// Starts `cmd`, the server's runner, from this process's environment
/// less [`KEPT_FROM_THE_RUNNER`].
pub fn inherit_for_runner(cmd: &mut std::process::Command) {
    for name in KEPT_FROM_THE_RUNNER {
        cmd.env_remove(name);
    }
}

/// Starts `cmd` from nothing but what [`hands_down`] lets `child` have
/// of this process's environment, plus `also`. What the caller set on
/// `cmd` itself is kept, and wins.
pub fn inherit_only(cmd: &mut std::process::Command, child: Child, also: &[String]) {
    let set: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned())))
        .collect();
    let mut also = also.to_vec();
    also.extend(child_env_names(
        std::env::var(DATALIB_CHILD_ENV).ok().as_deref(),
    ));
    cmd.env_clear();
    for (name, value) in std::env::vars_os() {
        if name
            .to_str()
            .is_some_and(|name| hands_down(name, child, &also))
        {
            cmd.env(name, value);
        }
    }
    for (name, value) in set {
        match value {
            Some(value) => cmd.env(name, value),
            None => cmd.env_remove(name),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Modal's sign-in reaches its driver and nothing else: not a step,
    /// whatever program it runs, and not latchkey; the driver gets no
    /// latchkey key.
    #[test]
    fn modal_s_sign_in_reaches_only_its_driver() {
        for name in ["MODAL_TOKEN_ID", "MODAL_TOKEN_SECRET", "MODAL_CONFIG_PATH"] {
            assert!(hands_down(name, Child::Modal, &[]), "{name}");
            for other in [Child::Step, Child::Applet, Child::Latchkey] {
                assert!(!hands_down(name, other, &[]), "{name} to {other:?}");
            }
        }
        assert!(hands_down("HOME", Child::Modal, &[]));
        assert!(hands_down("HTTPS_PROXY", Child::Modal, &[]));
        assert!(!hands_down("LATCHKEY_ENCRYPTION_KEY", Child::Modal, &[]));
    }

    /// A variable of Datalib's own reaches no child unless whoever set it
    /// names it in `DATALIB_CHILD_ENV`.
    #[test]
    fn a_test_s_switch_reaches_a_child_only_when_named() {
        let switches = [
            "DATALIB_HTTP_PLAYBACK",
            "DATALIB_HTTP_PLAYBACK_HOLD",
            "DATALIB_HTTP_PLAYBACK_HOLD_SEALED",
            "DATALIB_HTTP_PLAYBACK_OFFLINE",
            "DATALIB_HTTP_PLAYBACK_DELAY_MS",
            "DATALIB_SEARCH_NOW",
            "DATALIB_SEARCH_NO_WARM",
            "DATALIB_CACHE_DIR",
            "DATALIB_RUNTIME_DIR",
            "DATALIB_GIT_HASH",
            "DATALIB_POOL_ACQUIRE_SECS",
            "DATALIB_MODELS_DIR",
            "DATALIB_MODELS_NO_FETCH",
            "DATALIB_NO_FETCH",
            DATALIB_EMBED_THREADS,
            DATALIB_SQL_CENSUS,
            DATALIB_SQL_VALUES,
        ];
        for name in switches {
            for child in [Child::Step, Child::Applet, Child::Latchkey, Child::Modal] {
                assert!(!hands_down(name, child, &[]), "{name} to {child:?}");
                assert!(hands_down(name, child, &[name.to_string()]), "{name} named");
            }
        }
    }

    /// The server's runner keeps everything but the server's own token,
    /// address and protected-library flag: it is the runner that filters
    /// what each step gets.
    #[test]
    fn the_runner_is_kept_from_the_servers_own_variables_only() {
        let mut cmd = std::process::Command::new("true");
        inherit_for_runner(&mut cmd);
        let removed: Vec<String> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            removed,
            ["DATALIB_BIND", "DATALIB_PROTECTED_LIBRARY", "DATALIB_TOKEN"]
        );
        assert!(
            cmd.get_envs().all(|(_, v)| v.is_none()),
            "nothing is set or cleared"
        );
    }

    /// A child is handed only what it is listed for: the server's API
    /// token and an unrelated secret reach nobody, latchkey's key reaches
    /// latchkey and steps and never an applet.
    #[test]
    fn a_child_is_handed_only_what_it_is_listed_for() {
        for child in [Child::Step, Child::Applet, Child::Latchkey, Child::Modal] {
            assert!(hands_down("PATH", child, &[]));
            assert!(hands_down("LC_ALL", child, &[]));
            assert!(!hands_down("DATALIB_TOKEN", child, &[]));
            assert!(!hands_down("AWS_SECRET_ACCESS_KEY", child, &[]));
            assert!(!hands_down("WHATSAPP_BACKUP_DECRYPTION_KEY", child, &[]));
        }
        assert!(hands_down("LATCHKEY_ENCRYPTION_KEY", Child::Latchkey, &[]));
        assert!(hands_down("LATCHKEY_ENCRYPTION_KEY", Child::Step, &[]));
        assert!(!hands_down("LATCHKEY_ENCRYPTION_KEY", Child::Applet, &[]));
        assert!(!hands_down("DATALIB_HTTP_PLAYBACK", Child::Latchkey, &[]));
        let named = ["MY_BACKUP_KEY".to_string()];
        assert!(hands_down("MY_BACKUP_KEY", Child::Step, &named));
        assert_eq!(
            child_env_names(Some(" A, ,B ")),
            vec!["A".to_string(), "B".to_string()]
        );
    }

    #[test]
    fn read_only_is_one_or_unset() {
        assert_eq!(read_only_from(""), Ok(false));
        assert_eq!(read_only_from("1"), Ok(true));
        for refused in ["0", "true", "yes", " 1"] {
            assert!(read_only_from(refused).is_err(), "{refused:?}");
        }
    }

    /// The macro spells the value from the identifier; a typo in one is a
    /// typo in both, which is the point.
    #[test]
    fn a_name_is_its_own_value() {
        assert_eq!(LATCHKEY_GATEWAY, "LATCHKEY_GATEWAY");
        for list in [DATALIB_STEP_KNOBS, APPLET_PROTOCOL, LATCHKEY] {
            for name in list {
                assert!(
                    name.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'),
                    "{name}"
                );
            }
        }
    }
}
