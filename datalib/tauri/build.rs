use std::fs;
use std::path::Path;

/// Everything `bundle.resources` expects under `binaries/`, staged at
/// `tauri build` time: all but `latchkey` by the config's
/// beforeBuildCommand (copied from Bazel output), the `latchkey`
/// wrapper by stage-runtime.sh (installed from scripts/latchkey-wrapper.sh).
const STAGED_BINARIES: &[&str] = &[
    "binaries/datalib-http",
    "binaries/datalib-pipeline",
    "binaries/datalib-step",
    "binaries/datalib-applet",
    "binaries/datalib-migrate-config",
    "binaries/latchkey-curl-router",
    "binaries/curl-impersonate",
    "binaries/latchkey",
    "binaries/datalib-doltlite",
];

/// What `tauri.windows.conf.json` lists instead, staged by
/// stage-windows.sh: no `latchkey` yet (docs/dev/windows.md).
const STAGED_WINDOWS_BINARIES: &[&str] = &[
    "binaries/datalib-http.exe",
    "binaries/datalib-pipeline.exe",
    "binaries/datalib-step.exe",
    "binaries/datalib-applet.exe",
    "binaries/datalib-migrate-config.exe",
    "binaries/datalib-doltlite.exe",
    "binaries/datalib-sandbox-exec.exe",
    "binaries/latchkey-curl-router.exe",
    "binaries/curl-impersonate.exe",
];

fn main() {
    let staged_binaries = match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => STAGED_WINDOWS_BINARIES,
        _ => STAGED_BINARIES,
    };
    for staged in staged_binaries {
        let staged = Path::new(staged);

        // Tauri validates `bundle.resources` paths at compile time, but the
        // real binaries are staged into `binaries/` by the config's
        // beforeBuildCommand — which only runs under `tauri build`, not a
        // bare `cargo check`/`cargo build`. Drop a placeholder so those still
        // compile. A real `tauri build` stages the actual binary before this
        // runs (so we leave the content), and `bundled_sync_bin` finds
        // nothing to bundle in a non-`.app` dev run anyway.
        if !staged.exists() {
            let _ = fs::create_dir_all("binaries");
            let _ = fs::write(
                staged,
                b"placeholder: replaced by beforeBuildCommand at `tauri build`\n",
            );
        }

        // The staged binary is copied from Bazel's read-only output, so it —
        // and every copy Tauri makes from it — lands read-only. Tauri copies
        // resources next to the profile binary (`target/<profile>/binaries/`)
        // during this build script; on the next build it can't overwrite its
        // own read-only copy (EACCES). Force the staged source writable, and
        // remove any stale read-only profile-dir copy so Tauri regenerates it
        // writable. Both run before `tauri_build::build()` below.
        #[cfg(unix)]
        if staged.exists() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(staged, fs::Permissions::from_mode(0o755));
        }
        if let Ok(out_dir) = std::env::var("OUT_DIR") {
            // OUT_DIR = target/<profile>/build/<pkg>-<hash>/out, so its 3rd
            // ancestor is target/<profile>, where Tauri drops the resource.
            if let Some(profile_dir) = Path::new(&out_dir).ancestors().nth(3) {
                let _ = fs::remove_file(profile_dir.join(staged));
            }
        }
    }

    // `binaries/git-hash` is the commit the sidecars came from, written
    // by stage-runtime.sh. Same placeholder story as the binaries above;
    // a placeholder is not a commit, and `datalib_runs::git_hash` says
    // nothing rather than something wrong.
    if !Path::new("binaries/git-hash").exists() {
        let _ = fs::create_dir_all("binaries");
        let _ = fs::write("binaries/git-hash", b"placeholder\n");
    }

    // `bundle.resources` also lists `runtime/` — the Node runtime +
    // latchkey package tree — and `licenses/`, the third-party
    // notices, both staged by stage-runtime.sh, which (like the binaries
    // above) only runs under `tauri build`. Tauri validates the paths at
    // compile time, so make sure the directories exist for bare
    // `cargo check`/`cargo build`. No read-only dance needed: the
    // staging rsyncs writable copies out of Bazel's read-only outputs.
    let _ = fs::create_dir_all("runtime");
    let _ = fs::create_dir_all("licenses");

    // Declaring the app's commands is what lets a capability grant one
    // to the main window, whose page comes from a remote origin (the
    // backend's localhost URL): Tauri refuses a remote page any app
    // command no capability names. Once declared, every app command is
    // checked, so each one here must be granted somewhere
    // (`capabilities/default.json`, `capabilities/open-raw-stores.json`,
    // `capabilities/switch-libraries.json`, `capabilities/pick-local-paths.json`,
    // `capabilities/settings.json`).
    // A command registered in main.rs but missing here is refused too;
    // `tests/app_commands.rs` checks the three lists agree.
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "version",
            "launcher_state",
            "launcher_resolve",
            "launcher_create",
            "launcher_open_new",
            "launcher_choose_folder",
            "launcher_open",
            "launcher_pick",
            "launcher_forget",
            "launcher_delete",
            "launcher_open_folder",
            "launcher_move_from_documents",
            "launcher_trust",
            "launcher_trust_cancel",
            "library_menu",
            "library_switch",
            "libraries_show",
            "open_raw_store",
            "check_read_access",
            "updates_state",
            "updates_check",
            "updates_download",
            "updates_install",
            "updates_set_on_startup",
            "lockdown_state",
            "lockdown_set",
        ]),
    ))
    .expect("failed to run tauri-build")
}
