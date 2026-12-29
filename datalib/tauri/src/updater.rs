//! The Settings window, and the update check it shows: runs what
//! `updates.rs` decides and keeps where it stands.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use tauri::menu::{Menu, MenuItem, MenuItemKind, PredefinedMenuItem};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, Wry};

use crate::encrypted::HDIUTIL;
use crate::updates::{self, Release, Status, Version};

pub const SETTINGS: &str = "settings";

/// Releases carry the desktop app for Apple Silicon Macs alone.
const HAS_RELEASES: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

#[derive(Default)]
pub struct Updater {
    status: Mutex<Status>,
    /// The `curl` in flight, so quitting stops it.
    curl: Mutex<Option<Child>>,
}

impl Updater {
    fn status(&self) -> Status {
        self.status.lock().expect("update status lock").clone()
    }

    /// Moves to what `next` makes of the status now; refused, with the
    /// status left alone, when it makes nothing.
    fn advance(&self, next: impl FnOnce(&Status) -> Option<Status>) -> bool {
        let mut status = self.status.lock().expect("update status lock");
        match next(&status) {
            Some(moved) => {
                *status = moved;
                true
            }
            None => false,
        }
    }

    fn set(&self, status: Status) {
        *self.status.lock().expect("update status lock") = status;
    }
}

/// Settings… goes where macOS puts it, under About in the app's own menu.
/// On every mac, for lockdown; the updates in it are only where there are
/// releases.
pub fn add_settings_item(app: &AppHandle, menu: &Menu<Wry>) -> tauri::Result<()> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    if let Some(MenuItemKind::Submenu(datalib)) = menu.items()?.into_iter().next() {
        let settings = MenuItem::with_id(app, SETTINGS, "Settings…", true, Some("CmdOrCtrl+,"))?;
        datalib.insert_items(&[&PredefinedMenuItem::separator(app)?, &settings], 1)?;
    }
    Ok(())
}

/// Built on a task: Tauri warns that building a window from a
/// synchronous handler deadlocks on Windows.
pub fn show_settings(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(SETTINGS) {
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let window =
            WebviewWindowBuilder::new(&app, SETTINGS, WebviewUrl::App("settings.html".into()))
                .title("Settings")
                .inner_size(520.0, 640.0)
                .min_inner_size(420.0, 420.0);
        if let Err(e) = crate::keep_to_the_app(window, &app).build() {
            eprintln!("could not open the Settings window: {e}");
        }
    });
}

/// Checks if the person asked for that, and opens the Settings window
/// only when there is an update. A check that fails, on a laptop with no
/// network say, is not worth a dialog at every start.
const NETWORK_LOCKED: &str =
    "The network lock is on (the switch in a library's status bar), so Datalib does not \
     reach GitHub for updates.";

pub fn check_on_startup(app: &AppHandle) {
    if crate::locks(app).network {
        return;
    }
    let asked = settings_file(app).is_some_and(|file| updates::load_on_startup(&file));
    if !HAS_RELEASES || !asked || installed(app).is_none() {
        return;
    }
    if !begin_check(app) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        finish_check(&app);
        match app.state::<Updater>().status() {
            Status::Available(_) => show_settings(&app),
            Status::Failed(why) => eprintln!("could not check for updates: {why}"),
            _ => {}
        }
    });
}

pub fn stop(app: &AppHandle) {
    let curl = app
        .state::<Updater>()
        .curl
        .lock()
        .expect("curl lock")
        .take();
    if let Some(mut curl) = curl {
        let _ = curl.kill();
        let _ = curl.wait();
    }
}

#[tauri::command]
pub fn updates_state(app: AppHandle) -> serde_json::Value {
    let mut state = app
        .state::<Updater>()
        .status()
        .to_json(|file| std::fs::metadata(file).map_or(0, |m| m.len()));
    state["releases"] = HAS_RELEASES.into();
    state["installed"] = installed(&app).map(|v| v.to_string()).into();
    state["on_startup"] = settings_file(&app)
        .is_some_and(|file| updates::load_on_startup(&file))
        .into();
    state
}

#[tauri::command]
pub fn updates_set_on_startup(app: AppHandle, on: bool) -> Result<(), String> {
    let file = settings_file(&app).ok_or("No settings folder.")?;
    updates::save_on_startup(&file, on)
        .map_err(|e| format!("Could not save {}: {e}", file.display()))
}

/// Returns once the status says it is checking, not once it has, so the
/// page's next `updates_state` shows it. `updates_download` likewise.
#[tauri::command]
pub fn updates_check(app: AppHandle) {
    if begin_check(&app) {
        tauri::async_runtime::spawn_blocking(move || finish_check(&app));
    }
}

#[tauri::command]
pub fn updates_download(app: AppHandle) -> Result<(), String> {
    if crate::locks(&app).network {
        return Err(NETWORK_LOCKED.into());
    }
    let dir = app
        .path()
        .app_cache_dir()
        .map_err(|e| format!("No cache folder: {e}"))?
        .join("updates");
    if let Some(release) = begin_download(&app, &dir) {
        tauri::async_runtime::spawn_blocking(move || finish_download(&app, &dir, release));
    }
    Ok(())
}

/// Opens the disk image in Finder and quits, since macOS does not replace
/// an app that is running. The exit handler closes the library.
#[tauri::command]
pub fn updates_install(app: AppHandle) -> Result<(), String> {
    let Status::Ready { dmg, .. } = app.state::<Updater>().status() else {
        return Err("No update is downloaded.".into());
    };
    crate::spawn_open(&[dmg.into()])?;
    app.exit(0);
    Ok(())
}

fn settings_file(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|dir| updates::settings_file(&dir))
}

fn installed(app: &AppHandle) -> Option<Version> {
    updates::installed(
        &app.package_info().version.to_string(),
        env!("CARGO_PKG_VERSION"),
    )
}

fn begin_check(app: &AppHandle) -> bool {
    app.state::<Updater>()
        .advance(|now| (!now.is_busy()).then_some(Status::Checking))
}

/// Blocking.
fn finish_check(app: &AppHandle) {
    let updater = app.state::<Updater>();
    if crate::locks(app).network {
        updater.set(Status::Failed(NETWORK_LOCKED.into()));
        return;
    }
    let latest = curl(&updater, &updates::check_args())
        .map_err(|e| format!("Could not reach GitHub: {e}"))
        .and_then(|json| updates::read_latest(&json));
    updater.set(match latest {
        Ok(release) if updates::is_newer(release.version, installed(app)) => {
            Status::Available(release)
        }
        Ok(release) => Status::UpToDate(release),
        Err(why) => Status::Failed(why),
    });
}

/// The release the last check found, if that is where things stand.
fn begin_download(app: &AppHandle, dir: &Path) -> Option<Release> {
    let mut found = None;
    app.state::<Updater>().advance(|now| match now {
        Status::Available(release) => {
            found = Some(*release);
            Some(Status::Downloading {
                release: *release,
                to: updates::dmg_file(dir, release.version),
            })
        }
        _ => None,
    });
    found
}

/// Blocking.
fn finish_download(app: &AppHandle, dir: &Path, release: Release) {
    let updater = app.state::<Updater>();
    let dmg = updates::dmg_file(dir, release.version);
    let fetched = empty_dir(dir)
        .map_err(|e| format!("Could not write in {}: {e}", dir.display()))
        .and_then(|()| {
            curl(&updater, &updates::download_args(release.version, &dmg))
                .map_err(|e| format!("The download failed: {e}"))
        })
        .and_then(|_| {
            updater.set(Status::Verifying(release));
            verify(&dmg, dir, release.version)
        });
    updater.set(match fetched {
        Ok(()) => Status::Ready { release, dmg },
        Err(why) => {
            let _ = std::fs::remove_file(&dmg);
            Status::Failed(why)
        }
    });
}

/// Nothing of an earlier update is kept.
fn empty_dir(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::create_dir_all(dir)
}

/// Only what this returns `Ok` for is ever offered to be opened.
fn verify(dmg: &Path, dir: &Path, version: Version) -> Result<(), String> {
    let refused = |e| format!("The download is not signed by Imbue, so it was deleted: {e}");
    run(updates::CODESIGN, &updates::verify_dmg_args(dmg)).map_err(refused)?;
    let volume = dir.join("volume");
    std::fs::create_dir_all(&volume).map_err(|e| e.to_string())?;
    run(HDIUTIL, &updates::mount_args(dmg, &volume))
        .map_err(|e| format!("The download does not open: {e}"))?;
    let app = volume.join("Datalib.app");
    let checked = run(updates::CODESIGN, &updates::verify_app_args(&app))
        .map_err(refused)
        .and_then(|_| run(updates::PLUTIL, &updates::app_version_args(&app)))
        .and_then(|found| updates::check_app_version(version, &found));
    if let Err(e) = run(HDIUTIL, &updates::unmount_args(&volume)) {
        eprintln!("could not unmount {}: {e}", volume.display());
    }
    checked
}

/// What `program` printed, or what it said was wrong.
fn run(program: &str, args: &[OsString]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// `curl`, with its process where `stop` finds it.
fn curl(updater: &Updater, args: &[OsString]) -> Result<String, String> {
    let mut child = Command::new(updates::CURL)
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", updates::CURL))?;
    let stdout = read_all(child.stdout.take().expect("piped stdout"));
    let stderr = read_all(child.stderr.take().expect("piped stderr"));
    *updater.curl.lock().expect("curl lock") = Some(child);
    let exited = loop {
        let mut held = updater.curl.lock().expect("curl lock");
        let Some(child) = held.as_mut() else {
            return Err("Datalib is quitting.".into());
        };
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            *held = None;
            break status;
        }
        drop(held);
        std::thread::sleep(Duration::from_millis(100));
    };
    let said = |pipe: std::thread::JoinHandle<Vec<u8>>| {
        String::from_utf8_lossy(&pipe.join().unwrap_or_default()).into_owned()
    };
    if exited.success() {
        Ok(said(stdout))
    } else {
        Err(said(stderr).trim().to_string())
    }
}

/// On a thread, so a pipe that fills never stops the program writing it.
fn read_all(mut pipe: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    })
}
