//! Datalib Tauri shell.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend_output;
mod deep_link;
mod encrypted;
mod launcher;
mod lockdown;
mod navigation;
mod protected;
mod raw_store;
mod read_access;
#[cfg(target_os = "macos")]
mod secure_enclave;
mod trust;
mod updater;
mod updates;
mod zoom;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tauri::menu::{Menu, MenuItem, MenuItemKind, PredefinedMenuItem, Submenu};
use tauri::webview::{NewWindowFeatures, NewWindowResponse, PageLoadEvent};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder, Wry};
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_window_state::StateFlags;

use navigation::Destination;

/// The spawned `datalib-http` child, managed in tauri state so the
/// exit handler can kill it. `None` until boot succeeds.
struct HttpChild(Mutex<Option<Child>>);

/// The data root the backend was started on; `None` until boot succeeds.
struct DataRoot(Mutex<Option<PathBuf>>);

/// The open library's lockdown: the `log stream` that reads its refusals,
/// and what it has read. Nothing while no lock is on.
#[derive(Default)]
struct Lockdown {
    watch: Mutex<Option<Watch>>,
    refusals: Arc<Mutex<lockdown::Refusals>>,
}

/// `log stream` runs under a shell that kills it once `stdin` closes, so
/// it ends with the app however the app ends.
struct Watch {
    stdin: std::process::ChildStdin,
    child: Child,
}

/// A library the person asked to open and has not said they trust: the
/// libraries screen shows what it would run and asks (`src/trust.rs`).
/// Only `launcher_trust` opens it, so the page cannot name another.
struct PendingTrust(Mutex<Option<Pending>>);

#[derive(Clone)]
struct Pending {
    library: PathBuf,
    init: bool,
    link: Option<deep_link::Link>,
}

/// Held while an encrypted library's volume is attached or detached, so a
/// library opened again while it is being locked waits for the lock.
struct VolumeOps(Mutex<()>);

/// The open library's server (`http://127.0.0.1:<port>/`): what a window
/// may navigate within (`navigation.rs`). `None` on the libraries screen.
struct AppOrigin(Mutex<Option<Url>>);

/// The page zoom the View menu set (zoom.rs), applied to every window
/// and to each page as it loads.
struct PageZoom(Mutex<f64>);

const ZOOM_IN: &str = "zoom-in";
const ZOOM_OUT: &str = "zoom-out";
const ZOOM_ACTUAL: &str = "zoom-actual";
const CLOSE_WINDOW: &str = "close-window";

fn page_zoom(app: &AppHandle) -> f64 {
    *app.state::<PageZoom>().0.lock().unwrap()
}

fn zoom_file(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|dir| zoom::zoom_file(&dir))
}

fn change_zoom(app: &AppHandle, step: impl Fn(f64) -> f64) {
    let state = app.state::<PageZoom>();
    let level = {
        let mut zoom = state.0.lock().unwrap();
        *zoom = step(*zoom);
        *zoom
    };
    for window in app.webview_windows().values() {
        let _ = window.set_zoom(level);
    }
    if let Some(file) = zoom_file(app) {
        if let Err(e) = zoom::save(&file, level) {
            eprintln!("could not keep the zoom in {}: {e}", file.display());
        }
    }
}

/// The app's menu: the platform's default, with Zoom In, Zoom Out and
/// Actual Size at the top of its View menu (one is added where the
/// default has none), and Settings… in the Datalib menu (updater.rs). Zoom In is ⌘=, the key ⌘+ is typed with, as in a
/// browser. Close Window is ⇧⌘W, as in a browser, so ⌘W reaches the page,
/// which closes the tab it shows.
fn app_menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::default(app)?;
    for item in menu.items()? {
        if let MenuItemKind::Submenu(sub) = item {
            close_window_on_shift(app, &sub)?;
        }
    }
    updater::add_settings_item(app, &menu)?;
    let zoom_in = MenuItem::with_id(app, ZOOM_IN, "Zoom In", true, Some("CmdOrCtrl+="))?;
    let zoom_out = MenuItem::with_id(app, ZOOM_OUT, "Zoom Out", true, Some("CmdOrCtrl+-"))?;
    let actual = MenuItem::with_id(app, ZOOM_ACTUAL, "Actual Size", true, Some("CmdOrCtrl+0"))?;
    let separator = PredefinedMenuItem::separator(app)?;
    let view = menu.items()?.into_iter().find_map(|item| match item {
        MenuItemKind::Submenu(sub) if sub.text().ok().as_deref() == Some("View") => Some(sub),
        _ => None,
    });
    match view {
        Some(view) => view.insert_items(&[&actual, &zoom_in, &zoom_out, &separator], 0)?,
        None => menu.append(&Submenu::with_items(
            app,
            "View",
            true,
            &[&actual, &zoom_in, &zoom_out],
        )?)?,
    }
    Ok(menu)
}

/// Puts a Close Window on ⇧⌘W where `sub` has the platform's, on ⌘W.
fn close_window_on_shift(app: &AppHandle, sub: &Submenu<Wry>) -> tauri::Result<()> {
    for (at, item) in sub.items()?.into_iter().enumerate() {
        if let MenuItemKind::Predefined(close) = &item {
            if close.text()? == "Close Window" {
                sub.remove(close)?;
                let ours = MenuItem::with_id(
                    app,
                    CLOSE_WINDOW,
                    "Close Window",
                    true,
                    Some("CmdOrCtrl+Shift+W"),
                )?;
                sub.insert(&ours, at)?;
            }
        }
    }
    Ok(())
}

fn close_focused_window(app: &AppHandle) {
    let windows = app.webview_windows();
    if let Some(window) = windows.values().find(|w| w.is_focused().unwrap_or(false)) {
        let _ = window.close();
    }
}

#[tauri::command]
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

// --- Launcher commands -----------------------------------------------------

#[tauri::command]
fn launcher_state(app: AppHandle) -> serde_json::Value {
    let dir = libraries_dir(&app);
    let dirs = libraries_dirs(&app);
    let container = protected_container();
    let guarded = macos_guards_the_container();
    let home = home_dir(&app).unwrap_or_default();
    // TODO(after 2026-12-09): drop `legacy` and `move_from_documents`
    // with `launcher::move_from_documents`.
    let old_dir = documents_libraries_dir(&app);
    let legacy = old_dir.as_deref().map_or_else(Vec::new, |old| {
        launcher::libraries_in_documents(&launcher::recents_file(&home), old)
    });
    let libraries: Vec<serde_json::Value> =
        launcher::libraries(&launcher::recents_file(&home), &dirs)
            .into_iter()
            .map(|l| {
                // A library in one of the libraries folders is known by its
                // name; only one somewhere else shows where it is.
                let elsewhere = !dirs.iter().any(|d| l.path.parent() == Some(d.as_path()));
                // A library that is not there cannot be followed, which
                // `is_protected` counts as protected; it is only missing.
                let protected = l.found
                    && container
                        .as_deref()
                        .is_some_and(|c| protected::is_protected(&l.path, c));
                let encrypted = launcher::is_encrypted_library(&l.path);
                let server_root = launcher::server_root(&l.path);
                let locked = encrypted && !encrypted::is_attached(&server_root);
                serde_json::json!({
                    "name": launcher::display_name(&l.path),
                    "path": l.path.to_string_lossy(),
                    "shown_path": elsewhere.then(|| launcher::tilde(&l.path, &home)),
                    "protected": protected,
                    "unguarded": protected && !guarded,
                    "forgettable": launcher::forgettable(&l.path, &dirs),
                    "deletable": launcher::deletable(&l.path, &dirs),
                    "found": l.found,
                    "legacy": legacy.contains(&l.path),
                    "encrypted": encrypted,
                    "locked": locked,
                    "summary": (!locked).then(|| launcher::summary(&server_root)).flatten(),
                })
            })
            .collect();
    let move_from = old_dir.filter(|_| !legacy.is_empty()).map(|old| {
        serde_json::json!({
            "count": legacy.len(),
            "from": launcher::tilde(&old, &home),
            "to": launcher::tilde(&dir, &home),
        })
    });
    let trust = pending_trust(&app).map(|Pending { library: root, .. }| {
        let server_root = launcher::server_root(&root);
        let review =
            if launcher::is_encrypted_library(&root) && !encrypted::is_attached(&server_root) {
                trust::Review {
                    unreadable: Some(
                        "It is encrypted, and its settings can't be read until it is unlocked, \
                     which happens as it opens."
                            .into(),
                    ),
                    ..trust::Review::default()
                }
            } else {
                trust::review(&server_root)
            };
        serde_json::json!({
            "name": launcher::display_name(&root),
            "path": launcher::tilde(&root, &home),
            "real_path": root.to_string_lossy(),
            "reads_protected": container
                .as_deref()
                .is_some_and(|c| c.is_dir() && !protected::is_protected(&root, c)),
            "review": review.to_json(),
        })
    });
    serde_json::json!({
        "libraries": libraries,
        "trust": trust,
        "libraries_dir": launcher::tilde(&dir, &home),
        "move_from_documents": move_from,
        "suggested_name": launcher::suggested_name(&dir),
        "protected_available": container.is_some() && guarded,
        "protected_needs_newer_macos": container.is_some() && !guarded,
        "encryption_available": cfg!(target_os = "macos"),
    })
}

// TODO(after 2026-12-09): remove, with `launcher::move_from_documents`.
fn documents_libraries_dir(app: &AppHandle) -> Option<PathBuf> {
    let documents = app.path().document_dir().ok()?;
    Some(launcher::documents_libraries_dir(&documents))
}

/// Move the recent libraries in the Documents folder into the
/// libraries folder; how many moved. Only from the libraries screen,
/// where no library is open.
// TODO(after 2026-12-09): remove, with `launcher::move_from_documents`.
#[tauri::command]
fn launcher_move_from_documents(app: AppHandle) -> Result<usize, String> {
    if app
        .state::<DataRoot>()
        .0
        .lock()
        .expect("data root lock")
        .is_some()
    {
        return Err("Close the open library first.".into());
    }
    let home = home_dir(&app).ok_or("No home directory.")?;
    let old = documents_libraries_dir(&app).ok_or("No Documents folder.")?;
    launcher::move_from_documents(&launcher::recents_file(&home), &old, &libraries_dir(&app))
        .map(|moved| moved.len())
        .map_err(|e| format!("Could not move the libraries: {e}"))
}

/// What the new-library field names: the folder, as the popover shows
/// it, and what is there now. Null for an empty field.
#[tauri::command]
fn launcher_resolve(app: AppHandle, input: String, protect: bool) -> serde_json::Value {
    let home = home_dir(&app).unwrap_or_default();
    match new_library_root(&app, &input, protect) {
        Some(root) => serde_json::json!({
            "shown_path": launcher::tilde(&root, &home),
            "path": root.to_string_lossy(),
            "target": launcher::classify(&root).as_str(),
        }),
        None => serde_json::Value::Null,
    }
}

/// The folder a new library would go in: a name or a path in the
/// libraries folder, or a plain name in the protected one.
fn new_library_root(app: &AppHandle, input: &str, protect: bool) -> Option<PathBuf> {
    let parent = if protect {
        protected::libraries_dir(&protected_container()?)
    } else {
        libraries_dir(app)
    };
    resolve_new_in(app, input, protect, &parent)
}

fn resolve_new_in(app: &AppHandle, input: &str, protect: bool, parent: &Path) -> Option<PathBuf> {
    if protect {
        return protected::resolve_name(input, parent).map(launcher::with_extension);
    }
    let home = home_dir(app).unwrap_or_default();
    launcher::resolve_new(input, &home, parent)
}

/// Make the library the field names and open it on its Dashboard: the
/// starter config is written before the server starts (`--init`). A
/// folder that is already a library is opened instead.
///
/// An encrypted one is made and unlocked but not opened: what comes back
/// is its recovery key, which the page shows once before it opens the
/// library with `launcher_open_new`. Null for every other library.
#[tauri::command]
async fn launcher_create(
    app: AppHandle,
    input: String,
    protect: bool,
    encrypt: bool,
) -> Result<Option<serde_json::Value>, String> {
    let home = home_dir(&app).unwrap_or_default();
    let refused = if protect {
        "Type a name for the library. A protected library goes in Datalib's protected folder, \
         not in a folder you choose."
    } else {
        "Type a name for the library, or a folder."
    };
    new_library_root(&app, &input, protect).ok_or(refused)?;
    // The folder macOS names, not the one worked out from the home
    // directory: the two are the same, but macOS's is the one it guards.
    let parent = if protect {
        protected::libraries_dir(&make_protected_container()?)
    } else {
        libraries_dir(&app)
    };
    let root = resolve_new_in(&app, &input, protect, &parent).ok_or(refused)?;
    let shown = launcher::tilde(&root, &home);
    match launcher::classify(&root) {
        launcher::Target::Library => open_library(&app, root, false, None),
        launcher::Target::New if encrypt => {
            launcher::create_library_dir(&root, &parent)
                .map_err(|e| format!("Could not create {shown}: {e}"))?;
            trust_made_here(&app, &root);
            let made = tauri::async_runtime::spawn_blocking({
                let app = app.clone();
                let root = root.clone();
                move || make_encrypted(&app, &root)
            })
            .await
            .map_err(|e| e.to_string())?;
            let recovery_key = made.map_err(|e| format!("Could not encrypt {shown}: {e}"))?;
            return Ok(Some(serde_json::json!({
                "path": root.to_string_lossy(),
                "recovery_key": recovery_key,
            })));
        }
        launcher::Target::New => {
            launcher::create_library_dir(&root, &parent)
                .map_err(|e| format!("Could not create {shown}: {e}"))?;
            trust_made_here(&app, &root);
            open_library(&app, root, true, None);
        }
        launcher::Target::Occupied => {
            return Err(format!(
                "{shown} has other files in it. Choose an empty folder, or a new name."
            ))
        }
        launcher::Target::NotAFolder => return Err(format!("{shown} is a file, not a folder.")),
    }
    Ok(None)
}

/// Open an encrypted library `launcher_create` just made, writing its
/// starter config as any new library's. Only one whose volume is attached
/// and still empty.
#[tauri::command]
fn launcher_open_new(app: AppHandle, path: String) -> Result<(), String> {
    let root = PathBuf::from(path);
    let server_root = launcher::server_root(&root);
    let just_made = launcher::is_encrypted_library(&root)
        && encrypted::is_attached(&server_root)
        && !launcher::is_data_root(&server_root);
    if !just_made {
        return Err(format!(
            "{} is not a new encrypted library.",
            root.display()
        ));
    }
    open_library(&app, root, true, None);
    Ok(())
}

/// The native folder picker, for the new-library field: the library the
/// field names, in the chosen folder, comes back as text for the field,
/// and nothing is created until Create.
#[tauri::command]
async fn launcher_choose_folder(app: AppHandle, input: String) -> Option<String> {
    let home = home_dir(&app).unwrap_or_default();
    app.dialog()
        .file()
        .set_title("Choose where the new library goes")
        .blocking_pick_folder()
        .and_then(|choice| choice.into_path().ok())
        .map(|folder| launcher::tilde(&launcher::library_in(&folder, &input), &home))
}

/// Open a library the launcher listed. The path is checked rather than
/// trusted: the entry may have gone stale between render and click.
#[tauri::command]
fn launcher_open(app: AppHandle, path: String) -> Result<(), String> {
    let root = PathBuf::from(path);
    if !launcher::is_library(&root) {
        return Err(format!(
            "{} is no longer a data library — it may have been moved or deleted.",
            root.display()
        ));
    }
    open_library(&app, root, false, None);
    Ok(())
}

/// Open a library by picking its folder. Any folder is accepted: an
/// empty one gets the app's own first-run screen (see
/// `ui/src/views/FirstRunView.vue`). False when the picker was
/// canceled, so the page knows nothing is opening.
#[tauri::command]
async fn launcher_pick(app: AppHandle) -> Result<bool, String> {
    let Some(root) = pick_library(&app)? else {
        return Ok(false);
    };
    if launcher::opening(&root, None) == launcher::Opening::NotAFolder {
        return Err(format!("{} is a file, not a library.", root.display()));
    }
    // A folder that is not a library yet runs nothing until the person
    // chooses its sources here.
    if !launcher::is_library(&root) {
        trust_made_here(&app, &root);
    }
    open_library(&app, root, false, None);
    Ok(true)
}

/// A `.datalib` folder is a package, which a panel choosing folders
/// alone greys out as a file, so on macOS the panel chooses either.
/// Blocking.
#[cfg(target_os = "macos")]
fn pick_library(app: &AppHandle) -> Result<Option<PathBuf>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let picked = rfd::AsyncFileDialog::new()
            .set_title("Open a library")
            .pick_file_or_folder();
        std::thread::spawn(move || {
            let _ = tx.send(tauri::async_runtime::block_on(picked));
        });
    })
    .map_err(|e| e.to_string())?;
    let picked = rx.recv().map_err(|e| e.to_string())?;
    Ok(picked.map(|handle| handle.path().to_path_buf()))
}

#[cfg(not(target_os = "macos"))]
fn pick_library(app: &AppHandle) -> Result<Option<PathBuf>, String> {
    let Some(choice) = app
        .dialog()
        .file()
        .set_title("Open a library folder")
        .blocking_pick_folder()
    else {
        return Ok(None);
    };
    choice
        .into_path()
        .map(Some)
        .map_err(|e| format!("unusable folder selection: {e}"))
}

/// Take a library off the list; its folder is not touched. One in the
/// libraries folder is always listed while it is there, so it cannot be
/// forgotten.
#[tauri::command]
fn launcher_forget(app: AppHandle, path: String) -> Result<(), String> {
    if !launcher::forgettable(Path::new(&path), &libraries_dirs(&app)) {
        return Err("A library in the Datalib folder is always listed.".into());
    }
    let home = home_dir(&app).ok_or("No home directory.")?;
    launcher::forget_recent(&launcher::recents_file(&home), Path::new(&path))
        .map_err(|e| e.to_string())?;
    untrust(&app, Path::new(&path))
}

/// Move a library in the libraries folder to the Trash, and take it off
/// the recent list. The question is asked here rather than by the page,
/// so nothing the page does skips it. False when the answer was no.
#[tauri::command]
async fn launcher_delete(app: AppHandle, path: String) -> Result<bool, String> {
    let root = PathBuf::from(path);
    if !launcher::deletable(&root, &libraries_dirs(&app)) {
        return Err("Only a library in the Datalib folder can be deleted from here.".into());
    }
    let name = launcher::display_name(&root);
    let folder_name = root
        .file_name()
        .map_or_else(|| name.clone(), |n| n.to_string_lossy().into_owned());
    let in_use = || {
        let server_root = launcher::server_root(&root);
        let unlocked =
            launcher::is_encrypted_library(&root) && encrypted::is_attached(&server_root);
        (launcher::in_use(&server_root) || unlocked).then(|| {
            format!("{name} is open in another Datalib window or a sync is running on it. Close it first.")
        })
    };
    if let Some(refusal) = in_use() {
        return Err(refusal);
    }
    let is_protected = protected_container().is_some_and(|c| protected::is_protected(&root, &c));
    let (message, button) = if is_protected {
        (
            "The library's folder, with everything it has downloaded and its sign-ins, is \
             deleted permanently. It does not go to the Trash and this cannot be undone. Data \
             that a service has since deleted cannot be downloaded again.",
            "Delete Permanently",
        )
    } else {
        (
            "The library's folder, with everything it has downloaded, moves to the Trash. \
             Data that a service has since deleted cannot be downloaded again.",
            "Move to Trash",
        )
    };
    let confirmed = app
        .dialog()
        .message(message)
        .title(format!("Delete the library “{name}”?"))
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            button.into(),
            "Cancel".into(),
        ))
        .blocking_show();
    if !confirmed {
        return Ok(false);
    }
    // The dialog can stay up for any length of time.
    if let Some(refusal) = in_use() {
        return Err(refusal);
    }
    let home = home_dir(&app).ok_or("No home directory.")?;
    let recents = launcher::recents_file(&home);
    untrust(&app, &root)?;
    if is_protected {
        let real_root = root
            .canonicalize()
            .map_err(|e| format!("Could not find {name}: {e}"))?;
        std::fs::remove_dir_all(&real_root).map_err(|e| format!("Could not delete {name}: {e}"))?;
        launcher::forget_recent(&recents, &root).map_err(|e| e.to_string())?;
        delete_keychain_item(&real_root).map_err(|item_error| {
            format!(
                "{name} is deleted, but its keychain item could not be removed ({item_error}). \
                 Remove “Datalib Latchkey - {folder_name}” in Keychain Access."
            )
        })?;
    } else {
        move_to_trash(&root).map_err(|e| format!("Could not move {name} to the Trash: {e}"))?;
        launcher::forget_recent(&recents, &root).map_err(|e| e.to_string())?;
    }
    Ok(true)
}

fn delete_keychain_item(root: &Path) -> Result<(), String> {
    let output = Command::new(protected::SECURITY_TOOL)
        .args(protected::delete_keychain_item_args(root))
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if protected::keychain_item_is_gone(output.status.code()) {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

// The `trash` crate's macOS default scripts Finder, which makes macOS ask
// for permission to control Finder. NSFileManager needs none; Finder may
// then not offer "Put Back", but the folder can be dragged out of the Trash.
fn move_to_trash(path: &Path) -> Result<(), trash::Error> {
    #[allow(unused_mut)]
    let mut ctx = trash::TrashContext::default();
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        ctx.set_delete_method(DeleteMethod::NsFileManager);
    }
    ctx.delete(path)
}

/// Open a library's folder in Finder (or the platform's file manager):
/// the folder itself, not its parent with it selected. Only a library:
/// the page names the path, and this must not open whatever it names.
#[tauri::command]
fn launcher_open_folder(app: AppHandle, path: String) -> Result<(), String> {
    let root = PathBuf::from(&path);
    if !launcher::is_library(&root) {
        return Err(format!("{} is not a library.", root.display()));
    }
    refuse_if_protected(&root, "Finder")?;
    // Named, since a `.datalib` folder left to the OS opens in Datalib.
    let file_manager = cfg!(target_os = "macos").then_some("Finder");
    app.opener()
        .open_path(path, file_manager)
        .map_err(|e| e.to_string())
}

// --- The library menu, from the app's top bar -------------------------------

/// The open library and the others the menu offers.
#[tauri::command]
fn library_menu(app: AppHandle) -> serde_json::Value {
    let current = app
        .state::<DataRoot>()
        .0
        .lock()
        .expect("data root lock")
        .clone();
    let home = home_dir(&app).unwrap_or_default();
    let others: Vec<serde_json::Value> =
        launcher::libraries(&launcher::recents_file(&home), &libraries_dirs(&app))
            .into_iter()
            .filter(|l| Some(&l.path) != current.as_ref())
            .map(|l| {
                serde_json::json!({
                    "name": launcher::display_name(&l.path),
                    "path": l.path.to_string_lossy(),
                    "found": l.found,
                })
            })
            .collect();
    serde_json::json!({
        "current": current.as_ref().map(|p| p.to_string_lossy().into_owned()),
        "current_name": current.as_deref().map(launcher::display_name),
        "others": others,
    })
}

/// Close this library and open another the menu lists.
#[tauri::command]
fn library_switch(app: AppHandle, path: String) -> Result<(), String> {
    let root = PathBuf::from(path);
    let home = home_dir(&app).unwrap_or_default();
    let listed = launcher::libraries(&launcher::recents_file(&home), &libraries_dirs(&app))
        .into_iter()
        .any(|l| l.found && l.path == root);
    if !listed {
        return Err(format!(
            "{} is not a library the menu lists.",
            root.display()
        ));
    }
    leave_library(&app).map_err(|e| e.to_string())?;
    open_library(&app, root, false, None);
    Ok(())
}

/// Close this library and go back to the libraries screen.
#[tauri::command]
fn libraries_show(app: AppHandle) -> Result<(), String> {
    leave_library(&app).map_err(|e| e.to_string())
}

/// Close the open library: the main window goes back to the libraries
/// screen, the library's other windows close, and its server stops.
fn leave_library(app: &AppHandle) -> tauri::Result<()> {
    show_launcher(app)?;
    for (label, window) in app.webview_windows() {
        if label != MAIN_WINDOW && label != updater::SETTINGS {
            let _ = window.destroy();
        }
    }
    let child = app
        .state::<HttpChild>()
        .0
        .lock()
        .expect("http child lock")
        .take();
    if let Some(mut c) = child {
        let _ = c.kill();
        let _ = c.wait();
    }
    stop_watching(app);
    let left = app
        .state::<DataRoot>()
        .0
        .lock()
        .expect("data root lock")
        .take();
    if let Some(library) = left.filter(|l| launcher::is_encrypted_library(l)) {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if let Err(e) = lock_encrypted(&app, &library) {
                let name = launcher::display_name(&library);
                tell(&app, &format!("“{name}” is still unlocked"), e);
            }
        });
    }
    Ok(())
}

// --- Lockdown (src/lockdown.rs) ---------------------------------------------

fn lockdown_file(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_config_dir()
        .map(|dir| lockdown::file(&dir))
        .map_err(|e| format!("No settings folder: {e}"))
}

const ALL_LOCKS: lockdown::Locks = lockdown::Locks {
    network: true,
    writes: true,
};

/// The switches as the person left them, or both on when the file does not
/// read: opening a library says why ([`locks_at_open`]).
fn locks(app: &AppHandle) -> lockdown::Locks {
    lockdown_file(app)
        .and_then(|file| lockdown::load(&file))
        .unwrap_or(ALL_LOCKS)
}

fn locks_at_open(app: &AppHandle) -> lockdown::Locks {
    match lockdown_file(app).and_then(|file| lockdown::load(&file)) {
        Ok(locks) => locks,
        Err(e) => {
            tell(app, "Lockdown is on for the network and for writes", e);
            ALL_LOCKS
        }
    }
}

/// Where the open library's lockdown stands, for the status bar.
#[tauri::command]
fn lockdown_state(app: AppHandle) -> Result<serde_json::Value, String> {
    if !cfg!(target_os = "macos") {
        return Err("Lockdown is only on macOS.".into());
    }
    let locks = locks(&app);
    let refusals = app.state::<Lockdown>().refusals.clone();
    let refusals = refusals.lock().expect("refusals lock");
    let latest: Vec<_> = refusals
        .latest
        .iter()
        .rev()
        .map(|r| serde_json::json!({ "program": r.program, "what": r.what }))
        .collect();
    Ok(serde_json::json!({
        "network": locks.network,
        "writes": locks.writes,
        "refused": refusals.count,
        "latest": latest,
    }))
}

/// Set the switches, and restart the open library, if one is, under them.
/// The person confirms in a dialog the page cannot answer, so a page
/// cannot open a lock by itself. False when the answer was no or nothing
/// changed.
#[tauri::command]
async fn lockdown_set(app: AppHandle, network: bool, writes: bool) -> Result<bool, String> {
    if !cfg!(target_os = "macos") {
        return Err("Lockdown is only on macOS.".into());
    }
    let (now, next) = (locks(&app), lockdown::Locks { network, writes });
    if now == next {
        return Ok(false);
    }
    let open = app
        .state::<DataRoot>()
        .0
        .lock()
        .expect("data root lock")
        .clone();
    let opens = now.opens_from(next);
    let (title, button) = match (opens, open.is_some()) {
        (true, true) => ("Turn off a lock?", "Turn Off and Restart"),
        (true, false) => ("Turn off a lock?", "Turn Off"),
        (false, true) => ("Turn on a lock?", "Turn On and Restart"),
        (false, false) => ("Turn on a lock?", "Turn On"),
    };
    let mut message = String::from(if opens {
        "Libraries will be able to reach the network or write outside their folder again."
    } else {
        "Libraries open under the lock from now on."
    });
    if open.is_some() {
        message.push_str(" The open library restarts, and a sync that is running stops.");
    }
    let confirmed = app
        .dialog()
        .message(message)
        .title(title)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            button.into(),
            "Cancel".into(),
        ))
        .blocking_show();
    if !confirmed {
        return Ok(false);
    }
    let file = lockdown_file(&app)?;
    lockdown::save(&file, next).map_err(|e| format!("write {}: {e}", file.display()))?;
    if let Some(library) = open {
        leave_library(&app).map_err(|e| e.to_string())?;
        open_library(&app, library, false, None);
    }
    Ok(true)
}

/// Start reading the kernel's reports of the lockdown's refusals, and wait
/// until the stream reads: a refusal made before then is never reported.
/// It reads only the kernel's messages (`--process 0`), so a program that
/// floods the system log costs it nothing.
fn watch_refusals(app: &AppHandle) -> std::io::Result<()> {
    use std::io::BufRead;
    stop_watching(app);
    let state = app.state::<Lockdown>();
    state.refusals.lock().expect("refusals lock").count = 0;
    state.refusals.lock().expect("refusals lock").latest.clear();
    let predicate = format!("eventMessage CONTAINS \"{}\"", lockdown::TAG);
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            "/usr/bin/log stream --process 0 --style ndjson --predicate \"$1\" & pid=$!; read _; kill $pid",
            "sh",
            &predicate,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let refusals = state.refusals.clone();
    let (reading, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut lines = std::io::BufReader::new(stdout).lines();
        if lines.next().is_some() {
            let _ = reading.send(());
        }
        for line in lines.map_while(Result::ok) {
            let message = serde_json::from_str::<serde_json::Value>(&line)
                .ok()
                .and_then(|v| v.get("eventMessage")?.as_str().map(String::from));
            if let Some(refusal) = message.as_deref().and_then(lockdown::refusal) {
                refusals.lock().expect("refusals lock").record(refusal);
            }
        }
    });
    if read
        .recv_timeout(std::time::Duration::from_secs(10))
        .is_err()
    {
        let _ = child.kill();
        return Err(std::io::Error::other("log stream did not start reading"));
    }
    *state.watch.lock().expect("watch lock") = Some(Watch { stdin, child });
    Ok(())
}

fn stop_watching(app: &AppHandle) {
    let taken = app
        .state::<Lockdown>()
        .watch
        .lock()
        .expect("watch lock")
        .take();
    if let Some(Watch { stdin, mut child }) = taken {
        drop(stdin);
        let _ = child.wait();
    }
}

// --- An encrypted library (src/encrypted.rs) -------------------------------

/// A Touch ID prompt the person canceled: the library stays locked.
#[derive(Debug)]
struct StillLocked;

impl std::fmt::Display for StillLocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the library is still locked")
    }
}

impl std::error::Error for StillLocked {}

/// macOS kept this run of the app out of a protected, encrypted library's
/// volume: the person said Don't Allow, or the app has been refused since
/// without being asked. macOS asks again only once the app relaunches.
#[derive(Debug)]
struct MacosRefused;

impl std::fmt::Display for MacosRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("macOS did not let Datalib into the library")
    }
}

impl std::error::Error for MacosRefused {}

/// Make `library` an encrypted one: a new passphrase, sealed to a new
/// Secure Enclave key, and the volume made and attached with it. Returns
/// the passphrase, which is the recovery key. Blocking.
#[cfg(target_os = "macos")]
fn make_encrypted(app: &AppHandle, library: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut random = [0u8; encrypted::RECOVERY_KEY_BYTES];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut random))
        .map_err(|e| format!("no random bytes: {e}"))?;
    let passphrase = encrypted::recovery_key(&random);
    let unlock = secure_enclave::seal_with_new_key(passphrase.as_bytes())?;
    let volume = library.join(launcher::ENCRYPTED_VOLUME);
    let made = run_hdiutil(&encrypted::create_args(&volume), passphrase.as_bytes())
        .and_then(|out| match out.status.success() {
            true => Ok(()),
            false => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        })
        .and_then(|()| {
            std::fs::create_dir_all(library.join(launcher::ENCRYPTED_DATA))
                .map_err(|e| e.to_string())
        })
        // Written last: with it the folder is an encrypted library.
        .and_then(|()| {
            std::fs::write(library.join(launcher::UNLOCK_FILE), unlock.to_json())
                .map_err(|e| e.to_string())
        });
    if let Err(e) = made {
        let _ = std::fs::remove_dir_all(&volume);
        let _ = std::fs::remove_dir(library.join(launcher::ENCRYPTED_DATA));
        return Err(e);
    }
    let ops = app.state::<VolumeOps>();
    let _held = ops.0.lock().expect("volume ops lock");
    attach_encrypted(library, passphrase.as_bytes())?;
    Ok(passphrase)
}

#[cfg(not(target_os = "macos"))]
fn make_encrypted(_app: &AppHandle, _library: &Path) -> Result<String, String> {
    Err("An encrypted library needs macOS.".into())
}

/// Attach `library`'s volume at its data folder, asking for Touch ID
/// unless it is attached already (a crash leaves it so). Blocking.
#[cfg(target_os = "macos")]
fn unlock_encrypted(app: &AppHandle, library: &Path) -> anyhow::Result<()> {
    let ops = app.state::<VolumeOps>();
    let _held = ops.0.lock().expect("volume ops lock");
    if encrypted::is_attached(&launcher::server_root(library)) {
        return Ok(());
    }
    let file = library.join(launcher::UNLOCK_FILE);
    let text = std::fs::read_to_string(&file)
        .map_err(|e| anyhow::anyhow!("read {}: {e}", file.display()))?;
    let unlock = encrypted::Unlock::from_json(&text)
        .map_err(|e| anyhow::anyhow!("{} cannot be used: {e}", file.display()))?;
    let name = launcher::display_name(library);
    let passphrase = secure_enclave::unseal(&unlock, &format!("open the library “{name}”"))
        .map_err(|e| match e {
            secure_enclave::UnsealError::Canceled => anyhow::Error::new(StillLocked),
            secure_enclave::UnsealError::Failed(why) => anyhow::anyhow!(
                "could not unlock it with this Mac's Secure Enclave: {why}. A library \
                 made on another Mac opens with its recovery key: in Finder, Control-click \
                 the library, choose Show Package Contents, double-click {} and type the \
                 key.",
                launcher::ENCRYPTED_VOLUME
            ),
        })?;
    attach_encrypted(library, &passphrase).map_err(|e| anyhow::anyhow!(e))
}

#[cfg(not(target_os = "macos"))]
fn unlock_encrypted(_app: &AppHandle, _library: &Path) -> anyhow::Result<()> {
    anyhow::bail!("An encrypted library opens only on macOS.")
}

fn attach_encrypted(library: &Path, passphrase: &[u8]) -> Result<(), String> {
    let data = launcher::server_root(library);
    std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    let volume = library.join(launcher::ENCRYPTED_VOLUME);
    let out = run_hdiutil(&encrypted::attach_args(&volume, &data), passphrase)?;
    encrypted::attach_outcome(out.status.code(), &String::from_utf8_lossy(&out.stderr)).map_err(
        |e| match e {
            encrypted::AttachError::WrongPassphrase => {
                "its volume did not take the passphrase in its unlock file".to_string()
            }
            encrypted::AttachError::Failed(why) => why,
        },
    )
}

/// Detach `library`'s volume once nothing holds the library: its server
/// has been stopped, and its runner and their steps exit soon after.
/// Nothing to do if it was opened again meanwhile. Blocking.
fn lock_encrypted(app: &AppHandle, library: &Path) -> Result<(), String> {
    const GIVE_UP_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
    let ops = app.state::<VolumeOps>();
    let _held = ops.0.lock().expect("volume ops lock");
    let open = app
        .state::<DataRoot>()
        .0
        .lock()
        .expect("data root lock")
        .clone();
    let data = launcher::server_root(library);
    if open.as_deref() == Some(library) || !encrypted::is_attached(&data) {
        return Ok(());
    }
    let started = std::time::Instant::now();
    loop {
        if !launcher::in_use(&data) {
            let out = run_hdiutil(&encrypted::detach_args(&data), b"")?;
            match encrypted::detach_outcome(
                out.status.code(),
                &String::from_utf8_lossy(&out.stderr),
            ) {
                Ok(()) => return Ok(()),
                Err(encrypted::DetachError::Busy) => {}
                Err(encrypted::DetachError::Failed(why)) => return Err(why),
            }
        }
        if started.elapsed() > GIVE_UP_AFTER {
            return Err(
                "A program still has a file in it open, so it could not be locked. Quit that \
                 program, then open the library and close it again."
                    .into(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// `hdiutil` with `stdin` as its standard input, which is closed after.
fn run_hdiutil(args: &[std::ffi::OsString], stdin: &[u8]) -> Result<std::process::Output, String> {
    use std::io::Write;
    let mut child = Command::new(encrypted::HDIUTIL)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", encrypted::HDIUTIL))?;
    let written = child.stdin.take().expect("piped stdin").write_all(stdin);
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    written.map_err(|e| format!("could not hand hdiutil its passphrase: {e}"))?;
    Ok(out)
}

// --- Check a chosen path can be read (src/read_access.rs) ------------------

/// What refused, or `None` when the path reads. Runs in this process
/// because the grant a picker earns is recorded against the app, which
/// the steps it spawns read under.
#[tauri::command]
fn check_read_access(path: String) -> Option<String> {
    read_access::check(Path::new(&path)).err()
}

// --- Browse a raw store (src/raw_store.rs) ---------------------------------

/// Returns what the store was opened in, for the page to say.
#[tauri::command]
fn open_raw_store(app: AppHandle, path: String) -> Result<String, String> {
    let root = app
        .state::<DataRoot>()
        .0
        .lock()
        .expect("data root lock")
        .clone()
        .ok_or("No data library is open.")?;
    refuse_if_protected(&root, "another app")?;
    let store = raw_store::check_store(&launcher::server_root(&root), Path::new(&path))?;
    match raw_store::choose(default_handler(&store)) {
        raw_store::Launch::DbBrowser { app: db_browser } => {
            spawn_open(&raw_store::db_browser_args(&db_browser, &store))?;
            Ok("DB Browser for SQLite".into())
        }
        raw_store::Launch::Shell => {
            let doltlite = resolve_bundled(&app, "datalib-doltlite", "DATALIB_DOLTLITE_BIN")
                .ok_or("The doltlite shell is not bundled with this app.")?;
            let script = write_shell_script(&raw_store::shell_script(&doltlite, &store))?;
            spawn_open(&[script.into()])?;
            Ok("a doltlite shell".into())
        }
    }
}

#[cfg(target_os = "macos")]
fn default_handler(file: &Path) -> Option<raw_store::Handler> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(file.to_str()?));
    let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url)?;
    Some(raw_store::Handler {
        app: PathBuf::from(app.path()?.to_string()),
        bundle_id: NSBundle::bundleWithURL(&app)
            .and_then(|b| b.bundleIdentifier())
            .map(|id| id.to_string()),
    })
}

#[cfg(not(target_os = "macos"))]
fn default_handler(_file: &Path) -> Option<raw_store::Handler> {
    None
}

/// A fresh name per click: Terminal may not have read the last script
/// yet, and each deletes itself once it runs.
fn write_shell_script(body: &str) -> Result<PathBuf, String> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "datalib-browse-{}-{}.command",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&path, body).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(path)
}

#[cfg(target_os = "macos")]
fn spawn_open(args: &[std::ffi::OsString]) -> Result<(), String> {
    let out = Command::new("/usr/bin/open")
        .args(args)
        .output()
        .map_err(|e| format!("open: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "open failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

#[cfg(not(target_os = "macos"))]
fn spawn_open(_args: &[std::ffi::OsString]) -> Result<(), String> {
    Err("Opening a raw store is only built for macOS.".into())
}

fn home_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path().home_dir().ok()
}

fn libraries_dir(app: &AppHandle) -> PathBuf {
    let home = home_dir(app).expect("the platform names a home directory");
    launcher::libraries_dir(&home)
}

/// The folders whose libraries the screen lists whether or not they were
/// opened: `~/Datalib`, and on macOS the protected one.
fn libraries_dirs(app: &AppHandle) -> Vec<PathBuf> {
    let mut dirs = vec![libraries_dir(app)];
    if let Some(container) = protected_container() {
        dirs.push(protected::libraries_dir(&container));
    }
    dirs
}

/// Before any web view opens, and only for someone who has protected
/// libraries.
fn clear_old_web_cache(app: &AppHandle) {
    let (Some(container), Some(home)) = (protected_container(), home_dir(app)) else {
        return;
    };
    if !container.is_dir() {
        return;
    }
    let cache = protected::web_cache(&home);
    if let Err(e) = std::fs::remove_dir_all(&cache) {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!("could not clear the web cache {}: {e}", cache.display());
        }
    }
}

/// Where the protected folder is, whether or not it exists yet. `None`
/// off macOS, which has no such folder.
fn protected_container() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    Some(protected::container(&account_home()?))
}

/// Whether the person has a protected folder. From then on everything the
/// app starts can read it, so the app takes nothing from its launch
/// environment, and opens no library outside it unasked.
fn has_protected_folder() -> bool {
    protected_container().is_some_and(|c| c.is_dir())
}

/// The home directory the account database names. Not `$HOME`, nor
/// `CFFIXED_USER_HOME`, which `NSHomeDirectory` reads: whoever launches
/// the app chooses those, and a home of their choosing would hide the
/// protected folder from the checks that guard it.
#[cfg(unix)]
fn account_home() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: `passwd` is plain data, for which all zeroes is a valid value.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: every pointer is to a live local, and `buf.len()` is its
    // length. `pw_dir` points into `buf`, which outlives the copy below.
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut entry,
            buf.as_mut_ptr(),
            buf.len(),
            &mut found,
        )
    };
    if status != 0 || found.is_null() || entry.pw_dir.is_null() {
        return None;
    }
    // SAFETY: `getpwuid_r` succeeded, so `pw_dir` is a NUL-terminated
    // string inside `buf`.
    let dir = unsafe { CStr::from_ptr(entry.pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

#[cfg(not(unix))]
fn account_home() -> Option<PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn macos_guards_the_container() -> bool {
    let version = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    protected::macos_guards_the_container(version.majorVersion)
}

#[cfg(not(target_os = "macos"))]
fn macos_guards_the_container() -> bool {
    false
}

/// Ask macOS for the protected folder, which it makes the first time.
#[cfg(target_os = "macos")]
fn make_protected_container() -> Result<PathBuf, String> {
    use objc2_foundation::{NSFileManager, NSString};
    if !macos_guards_the_container() {
        return Err(
            "A protected library needs macOS 15 or later. On this version, \
                    macOS does not keep other apps out of the folder."
                .into(),
        );
    }
    let url = NSFileManager::defaultManager()
        .containerURLForSecurityApplicationGroupIdentifier(&NSString::from_str(protected::GROUP_ID))
        .ok_or("macOS gave Datalib no protected folder. Only a copy of Datalib signed by Imbue has one.")?;
    let path = url
        .path()
        .ok_or("macOS named a protected folder that is not on disk.")?;
    Ok(PathBuf::from(path.to_string()))
}

#[cfg(not(target_os = "macos"))]
fn make_protected_container() -> Result<PathBuf, String> {
    Err("A protected library is only built for macOS.".into())
}

/// A protected library is opened by Datalib alone. Handing it to Finder
/// or Terminal would make macOS ask the person to let that app in, and a
/// yes lasts as long as the app runs: for Finder, until the next log out.
fn refuse_if_protected(root: &Path, who: &str) -> Result<(), String> {
    match protected_container() {
        Some(container) if protected::is_protected(root, &container) => Err(format!(
            "This library is in Datalib's protected folder, so {who} cannot open it \
             without macOS asking you to let it in, and keeping it in afterwards."
        )),
        _ => Ok(()),
    }
}

fn main() {
    // The release runs this on the signed app before shipping it: macOS
    // refuses to start a program whose entitlements its signature cannot
    // back, and that refusal happens here, before any window.
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("Datalib {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    #[cfg(target_os = "macos")]
    if !has_protected_folder() {
        inherit_shell_path();
    }

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        // `datalib:` links from other apps (`src/deep_link.rs`). macOS
        // learns the scheme from the bundle's Info.plist, which the
        // plugin's `tauri.conf.json` entry writes.
        .plugin(tauri_plugin_deep_link::init())
        // Backs two things: the grid's "Reveal in Finder" action, and
        // handing an off-origin link to the OS browser (the `↗`
        // outlink and any link inside a rendered document). The webview
        // is granted those two commands and no others — notably not
        // `open_path`, which launches a local file's default
        // application. See `capabilities/reveal-local-files.json` and
        // `capabilities/open-external-urls.json`, which also explain
        // why both need a `remote` block at all (this app loads its UI
        // from localhost as an external URL, and Tauri withholds IPC
        // from remote origins by default).
        // Without `open_js_links_on_click(false)` the plugin injects a
        // click handler that sends every `target="_blank"` link to the OS
        // browser, same-origin included, so `on_new_window` never runs and
        // the card's ↗ lands in a browser with no session cookie.
        // Off-origin links are `ui/src/externalLinks.ts`'s job.
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        // The main window reopens at the size it was closed at, kept in
        // `.window-state.json` in the app's config directory. Card
        // windows are numbered per run, so a saved size would never
        // match one again.
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(StateFlags::SIZE | StateFlags::MAXIMIZED)
                .with_filter(|label| label == MAIN_WINDOW)
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            version,
            launcher_state,
            launcher_resolve,
            launcher_create,
            launcher_open_new,
            launcher_choose_folder,
            launcher_open,
            launcher_pick,
            launcher_forget,
            launcher_delete,
            launcher_open_folder,
            launcher_move_from_documents,
            launcher_trust,
            launcher_trust_cancel,
            library_menu,
            library_switch,
            libraries_show,
            open_raw_store,
            check_read_access,
            updater::updates_state,
            updater::updates_check,
            updater::updates_download,
            updater::updates_install,
            updater::updates_set_on_startup,
            lockdown_state,
            lockdown_set
        ])
        .manage(updater::Updater::default())
        .manage(HttpChild(Mutex::new(None)))
        .manage(DataRoot(Mutex::new(None)))
        .manage(Lockdown::default())
        .manage(PendingTrust(Mutex::new(None)))
        .manage(VolumeOps(Mutex::new(())))
        .manage(AppOrigin(Mutex::new(None)))
        .manage(PageZoom(Mutex::new(zoom::ACTUAL)))
        .on_menu_event(|app, event| match event.id().as_ref() {
            ZOOM_IN => change_zoom(app, zoom::zoom_in),
            ZOOM_OUT => change_zoom(app, zoom::zoom_out),
            ZOOM_ACTUAL => change_zoom(app, |_| zoom::ACTUAL),
            CLOSE_WINDOW => close_focused_window(app),
            updater::SETTINGS => updater::show_settings(app),
            _ => {}
        })
        .setup(|app| {
            let handle = app.handle().clone();
            clear_old_web_cache(&handle);
            if let Some(file) = zoom_file(&handle) {
                *handle.state::<PageZoom>().0.lock().unwrap() = zoom::load(&file);
            }
            handle.set_menu(app_menu(&handle)?)?;
            let links = handle.clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    open_url(&links, &url);
                }
            });
            // What the app was launched to open reaches the plugin before
            // this listener exists, so it is only kept, not handed on.
            let launched_with = app.deep_link().get_current().ok().flatten();
            // A data root named on the command line or in
            // `$DATALIB_DATA_ROOT` opens as one double-clicked in Finder
            // would: whoever launched the app chose it, maybe not the person.
            seed_trust(&handle);
            show_launcher(&handle)?;
            if let Some(root) = explicit_data_root() {
                open_folder(&handle, root);
            }
            for url in launched_with.unwrap_or_default() {
                open_url(&handle, &url);
            }
            updater::check_on_startup(&handle);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the Datalib app");

    app.run(|app, event| {
        // The backend child must not outlive the window: an orphaned
        // server would keep the doltlite file open and hold the port.
        if let tauri::RunEvent::Exit = event {
            updater::stop(app);
            let taken = app
                .state::<HttpChild>()
                .0
                .lock()
                .expect("http child lock")
                .take();
            if let Some(mut c) = taken {
                let _ = c.kill();
                let _ = c.wait();
            }
            stop_watching(app);
            let open = app
                .state::<DataRoot>()
                .0
                .lock()
                .expect("data root lock")
                .take();
            if let Some(library) = open.filter(|l| launcher::is_encrypted_library(l)) {
                if let Err(e) = lock_encrypted(app, &library) {
                    eprintln!("could not lock {}: {e}", library.display());
                }
            }
        }
    });
}

/// Apps launched from Finder/Dock inherit launchd's minimal PATH
/// (`/usr/bin:/bin:/usr/sbin:/sbin`), which lacks the Homebrew / nvm
/// directories where a person's own programs live. The backend runs
/// latchkey from the bundled runtime under `Resources/runtime/` and
/// needs no host Node, but a step's command is looked up on the host's
/// PATH after the binaries' own directory (`datalib_config::step_path`),
/// so a custom step that runs a program from Homebrew or nvm needs the
/// login shell's. Capture it (the spawned `datalib-http` child inherits
/// it), the same trick as the `fix-path-env` crate, without the extra
/// dependency. Not once there is a protected folder: the login shell
/// runs the person's dotfiles, which any program can write, and the server
/// gets `protected::SYSTEM_PATH` instead.
#[cfg(target_os = "macos")]
fn inherit_shell_path() {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let Ok(out) = std::process::Command::new(&shell)
        .args(["-lc", "printf %s \"$PATH\""])
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    if let Ok(path) = String::from_utf8(out.stdout) {
        let path = path.trim();
        if !path.is_empty() {
            std::env::set_var("PATH", path);
        }
    }
}

/// A data root supplied without the picker: first positional CLI arg,
/// else `$DATALIB_DATA_ROOT`. A leading `~` is expanded against
/// `$HOME` (same convention as `dev.sh`), since `open --env` and shell
/// exports don't do tilde expansion. Returns `None` when neither is set,
/// leaving the interactive picker as the default.
fn explicit_data_root() -> Option<PathBuf> {
    let raw = std::env::args()
        .nth(1)
        .filter(|a| !a.is_empty())
        .or_else(|| std::env::var("DATALIB_DATA_ROOT").ok())
        .filter(|a| !a.is_empty())?;
    let expanded = match raw.strip_prefix('~') {
        Some("") => std::env::var("HOME").unwrap_or(raw.clone()),
        Some(rest) if rest.starts_with('/') => {
            format!("{}{}", std::env::var("HOME").unwrap_or_default(), rest)
        }
        _ => raw,
    };
    Some(PathBuf::from(expanded))
}

/// Show the libraries screen in the main window, opening the window if
/// there is none yet.
fn show_launcher(app: &AppHandle) -> tauri::Result<()> {
    *app.state::<AppOrigin>().0.lock().expect("app origin lock") = None;
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        return window.navigate(launcher_page_url());
    }
    main_window(app, WebviewUrl::App("index.html".into())).build()?;
    Ok(())
}

/// Where the shell serves its bundled page, as a URL to navigate to:
/// a custom scheme on macOS and Linux, a `http://tauri.localhost` host
/// on Windows.
fn launcher_page_url() -> Url {
    let base = if cfg!(windows) {
        "http://tauri.localhost/"
    } else {
        "tauri://localhost/"
    };
    format!("{base}index.html")
        .parse()
        .expect("the bundled page's URL parses")
}

/// The app's one window: the libraries screen, or the open library's
/// page. Its label is what `capabilities/` grant commands to — a window
/// missing from every capability gets no IPC, and the page's first
/// `invoke` fails with nothing on screen to say why.
const MAIN_WINDOW: &str = "main";

/// Wide enough that the toolbar keeps its search box at its min-width
/// and still shows part of the library name, beside the window buttons,
/// back/forward and the sync pill, at comfortable density
/// (`.datalib-toolbar-search` in `datalib/ui/src/App.vue`).
const MIN_WINDOW_WIDTH: f64 = 720.0;
const MIN_WINDOW_HEIGHT: f64 = 480.0;

fn main_window(app: &AppHandle, url: WebviewUrl) -> WebviewWindowBuilder<'_, Wry, AppHandle> {
    app_window(
        WebviewWindowBuilder::new(app, MAIN_WINDOW, url)
            .title("Datalib")
            .inner_size(1280.0, 800.0)
            .min_inner_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
        app,
    )
}

/// Locate a bundled binary. In a debug build the override `$<env>` wins
/// (point it at a fresh Bazel build without rebundling); a release build
/// ignores it, since whoever launches the app chooses its environment.
/// Otherwise the copy bundled
/// under `Contents/Resources/binaries/` (see `tauri.conf.json`
/// `bundle.resources`), which `resource_dir()` resolves regardless of
/// where the bundle lives. The backend finds its own siblings there
/// (`binaries::resolve_binary_dir`), so only what the shell itself
/// runs is looked up here.
fn resolve_bundled(app: &AppHandle, name: &str, env: &str) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(env).filter(|_| cfg!(debug_assertions)) {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
        eprintln!("${env}={} is not a file", p.display());
    }
    let p = app.path().resource_dir().ok()?.join("binaries").join(name);
    p.is_file().then_some(p)
}

use opening::open_library;

/// The one way a library opens. `boot` is private to this module, so
/// nothing else in the shell can start a library's server without the
/// trust check (`src/trust.rs`).
mod opening {
    use super::*;

    /// Open `library` if the person trusts it; otherwise show the
    /// libraries screen, which shows what it would run and asks. `init`
    /// writes the starter config first, for a library just created; `link`
    /// is where to go once it is open.
    pub(super) fn open_library(
        app: &AppHandle,
        library: PathBuf,
        init: bool,
        link: Option<deep_link::Link>,
    ) {
        if is_trusted(app, &library) {
            tauri::async_runtime::spawn(boot(app.clone(), library, init, link));
            return;
        }
        *app.state::<PendingTrust>()
            .0
            .lock()
            .expect("pending trust lock") = Some(Pending {
            library,
            init,
            link,
        });
        if let Err(e) = show_launcher(app) {
            boot_failed(app, format!("could not show the libraries screen: {e}"));
        }
    }

    /// Start `root`'s server and show it in the main window, at `then` when
    /// a link asked for it. `init` writes the starter config first, for a
    /// library just created.
    async fn boot(app: AppHandle, root: PathBuf, init: bool, then: Option<deep_link::Link>) {
        remember(&app, &root);
        let opened = root.clone();
        let name = launcher::display_name(&root);
        let url = match tauri::async_runtime::spawn_blocking({
            let app = app.clone();
            move || start_backend(&app, root, init)
        })
        .await
        {
            Ok(Ok(url)) => url,
            Ok(Err(e)) if e.is::<StillLocked>() => return still_locked(&app, &name),
            Ok(Err(e)) if e.is::<MacosRefused>() => return macos_refused(&app, &name),
            Ok(Err(e)) => return boot_failed(&app, format!("could not start the backend: {e:#}")),
            Err(e) => return boot_failed(&app, format!("backend startup task panicked: {e}")),
        };
        keep_trust(&app, &opened);
        let Ok(launch) = url.parse::<Url>() else {
            return boot_failed(&app, format!("backend produced an unusable URL: {url}"));
        };
        *app.state::<AppOrigin>().0.lock().expect("app origin lock") = Some(launch.clone());
        let url = then
            .and_then(|link| link_address(&launch, &link))
            .unwrap_or(launch);
        let shown = match app.get_webview_window(MAIN_WINDOW) {
            Some(window) => window.navigate(url),
            None => main_window(&app, WebviewUrl::External(url))
                .build()
                .map(|_| ()),
        };
        if let Err(e) = shown {
            boot_failed(&app, format!("could not open the library: {e}"));
        }
    }
}

// --- `datalib:` links from other apps (src/deep_link.rs) -----------------

/// On macOS the deep-link plugin hands on every URL the app is asked to
/// open: a `datalib:` link, and a `file:` URL for a `.datalib` folder
/// double-clicked in Finder (`fileAssociations` in `tauri.conf.json`).
fn open_url(app: &AppHandle, url: &Url) {
    match url.to_file_path() {
        // macOS names a folder with a trailing `/`, which collecting the
        // components drops, so the path matches the recent list's.
        Ok(folder) => open_folder(app, folder.components().collect()),
        Err(()) => open_link(app, url.as_str()),
    }
}

/// Show `raw` in the open library, or in the one it names once the person
/// agrees to open it. Any app or page can hand the OS a `datalib:` link,
/// so a link never closes or opens a library unasked.
fn open_link(app: &AppHandle, raw: &str) {
    let Some(link) = deep_link::read(raw) else {
        return tell(
            app,
            "Datalib cannot open that link",
            format!("{raw} is not a link Datalib opens."),
        );
    };
    let open = app
        .state::<DataRoot>()
        .0
        .lock()
        .expect("data root lock")
        .clone();
    let home = home_dir(app).unwrap_or_default();
    let known: Vec<PathBuf> =
        launcher::libraries(&launcher::recents_file(&home), &libraries_dirs(app))
            .into_iter()
            .filter(|l| l.found)
            .map(|l| launcher::server_root(&l.path))
            .collect();
    let open_server_root = open.as_deref().map(launcher::server_root);
    match deep_link::plan(&link, open_server_root.as_deref(), &known) {
        deep_link::Plan::Here => show_link(app, &link),
        deep_link::Plan::Open(root) => {
            ask_to_open(app, launcher::library_of(&root), open, Some(link))
        }
        deep_link::Plan::NoSuchLibrary => tell(
            app,
            "That link is for another library",
            "No library on this computer has the id the link names. It may be on another \
             computer, or deleted."
                .into(),
        ),
        deep_link::Plan::NoneOpen => tell(
            app,
            "Open a library first",
            "The link does not say which library it is from. Open that library, then open \
             the link again."
                .into(),
        ),
    }
}

fn show_link(app: &AppHandle, link: &deep_link::Link) {
    let (Some(launch), Some(window)) = (app_origin(app), app.get_webview_window(MAIN_WINDOW))
    else {
        return tell(
            app,
            "Datalib is still opening the library",
            "Open the link again in a moment.".into(),
        );
    };
    if let Some(url) = link_address(&launch, link) {
        let _ = window.navigate(url);
        let _ = window.set_focus();
    }
}

/// Open `folder`, a library double-clicked in Finder or named to `open`
/// by another program. One library is open at a time, so closing another
/// asks first.
fn open_folder(app: &AppHandle, folder: PathBuf) {
    let open = app
        .state::<DataRoot>()
        .0
        .lock()
        .expect("data root lock")
        .clone();
    match launcher::opening(&folder, open.as_deref()) {
        launcher::Opening::AlreadyOpen => {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                let _ = window.set_focus();
            }
        }
        launcher::Opening::Open if open.is_none() => open_library(app, folder, false, None),
        launcher::Opening::Open => ask_to_open(app, folder, open, None),
        launcher::Opening::NotAFolder => tell(
            app,
            "Datalib cannot open that",
            format!("{} is not a library folder.", folder.display()),
        ),
    }
}

/// Close the open library, if any, and open `root`, at `link` when one
/// asked for it, once the person says so.
fn ask_to_open(
    app: &AppHandle,
    root: PathBuf,
    open: Option<PathBuf>,
    link: Option<deep_link::Link>,
) {
    let name = launcher::display_name(&root);
    let from = link
        .as_ref()
        .map(|_| format!("The link is from the library “{name}”. "))
        .unwrap_or_default();
    let closes = open
        .as_deref()
        .map(|open| {
            format!(
                "Opening it closes “{}”, whose syncing stops until you open it again. ",
                launcher::display_name(open)
            )
        })
        .unwrap_or_default();
    let review = match is_trusted(app, &root) {
        true => "",
        false => "You haven't said you trust it, so first Datalib shows what it would run.",
    };
    let message = format!("{from}{closes}{review}").trim_end().to_string();
    let app = app.clone();
    app.dialog()
        .message(message)
        .title(format!("Open the library “{name}”?"))
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Open".into(),
            "Cancel".into(),
        ))
        .show(move |yes| {
            if !yes {
                return;
            }
            if open.is_some() {
                if let Err(e) = leave_library(&app) {
                    return tell(
                        &app,
                        "Datalib could not close the open library",
                        e.to_string(),
                    );
                }
            }
            open_library(&app, root, false, link);
        });
}

// --- Library trust (src/trust.rs) -------------------------------------------

fn trust_file(app: &AppHandle) -> Option<PathBuf> {
    let home = home_dir(app)?;
    let container = protected_container().filter(|c| c.is_dir());
    Some(trust::trust_file(
        &home,
        container.as_deref(),
        cfg!(debug_assertions),
    ))
}

fn is_trusted(app: &AppHandle, library: &Path) -> bool {
    trust_file(app).is_some_and(|f| trust::is_trusted(&f, library))
}

fn pending_trust(app: &AppHandle) -> Option<Pending> {
    app.state::<PendingTrust>()
        .0
        .lock()
        .expect("pending trust lock")
        .clone()
}

/// The person said they trust the library the screen asked about: open it.
/// It stays pending until that is saved, so Open can be clicked again.
#[tauri::command]
fn launcher_trust(app: AppHandle) -> Result<(), String> {
    let Pending {
        library,
        init,
        link,
    } = pending_trust(&app).ok_or("No library is waiting to be trusted.")?;
    let file = trust_file(&app).ok_or("No home directory.")?;
    let name = launcher::display_name(&library);
    trust::record(&file, &library).map_err(|e| {
        format!("“{name}” did not open, because Datalib could not save that you trust it: {e}")
    })?;
    clear_pending_trust(&app);
    open_library(&app, library, init, link);
    Ok(())
}

#[tauri::command]
fn launcher_trust_cancel(app: AppHandle) {
    clear_pending_trust(&app);
}

fn clear_pending_trust(app: &AppHandle) {
    app.state::<PendingTrust>()
        .0
        .lock()
        .expect("pending trust lock")
        .take();
}

/// A library made here, from nothing, is the person's own. Best-effort:
/// failing costs a question when it opens, never the library.
fn trust_made_here(app: &AppHandle, library: &Path) {
    if let Some(file) = trust_file(app) {
        if let Err(e) = trust::record(&file, library) {
            eprintln!("could not trust {}: {e}", library.display());
        }
    }
}

/// A trusted library that has just opened is recorded again, with the id
/// its server has now written (`trust::record`).
fn keep_trust(app: &AppHandle, library: &Path) {
    if is_trusted(app, library) {
        trust_made_here(app, library);
    }
}

fn untrust(app: &AppHandle, library: &Path) -> Result<(), String> {
    let file = trust_file(app).ok_or("No home directory.")?;
    trust::forget(&file, library).map_err(|e| e.to_string())
}

/// The first time this build runs, the libraries already opened here are
/// trusted: they have run their programs already. With a protected
/// folder, only the libraries in it: any program can write the recent
/// list.
fn seed_trust(app: &AppHandle) {
    let (Some(file), Some(home)) = (trust_file(app), home_dir(app)) else {
        return;
    };
    let already = match protected_container().filter(|c| c.is_dir()) {
        Some(container) => {
            let protected = protected::libraries_dir(&container);
            launcher::libraries(
                &launcher::recents_file(&home),
                std::slice::from_ref(&protected),
            )
            .into_iter()
            .map(|l| l.path)
            .filter(|p| launcher::directly_inside(p, &protected) && launcher::is_library(p))
            .collect()
        }
        None => launcher::recents(&launcher::recents_file(&home)),
    };
    if let Err(e) = trust::seed(&file, &already) {
        eprintln!("could not write {}: {e}", file.display());
    }
}

/// Where `link` opens at the server `launch` started.
fn link_address(launch: &Url, link: &deep_link::Link) -> Option<Url> {
    deep_link::address(launch.as_str(), link)?.parse().ok()
}

fn tell(app: &AppHandle, title: &str, message: String) {
    app.dialog()
        .message(message)
        .title(title)
        .kind(MessageDialogKind::Info)
        .show(|_| {});
}

/// A boot that did not show its library. The main window is still on
/// the libraries screen, which reloads to take its buttons back.
fn boot_failed(app: &AppHandle, msg: String) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return fatal(app, msg);
    };
    eprintln!("{msg}");
    let _ = window.eval("location.reload()");
    app.dialog()
        .message(msg)
        .title("Datalib could not open that data library")
        .kind(MessageDialogKind::Error)
        .show(|_| {});
}

/// The libraries screen comes back, with a dialog that names the way out:
/// quitting is the only thing that makes macOS ask again.
fn macos_refused(app: &AppHandle, name: &str) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.eval("location.reload()");
    }
    let handle = app.clone();
    app.dialog()
        .message(
            "This library is encrypted and in the protected folder, so each time Datalib \
             starts, macOS asks whether to let it “access data from other apps”. This time \
             it was not allowed, and macOS won't ask again until Datalib quits.\n\n\
             Quit and reopen Datalib, click Allow when macOS asks, then open the library \
             again. Allow lets Datalib and the programs it runs read other apps' data too, \
             until Datalib quits.",
        )
        .title(format!("macOS didn't let Datalib open “{name}”"))
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Quit and Reopen".into(),
            "Not Now".into(),
        ))
        .show(move |reopen| {
            if reopen {
                handle.request_restart();
            }
        });
}

/// The person canceled the Touch ID prompt: the libraries screen stays,
/// saying so, with its buttons back.
fn still_locked(app: &AppHandle, name: &str) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let said = serde_json::Value::from(format!("“{name}” is still locked."));
    let _ = window.eval(format!("setBusy(false); fail({said});"));
}

/// Add `root` to the launcher's recent list. Best-effort: a home
/// directory we cannot resolve or write to costs the user a
/// convenience, never a launch.
fn remember(app: &AppHandle, root: &Path) {
    let Some(home) = home_dir(app) else { return };
    if let Err(e) = launcher::record_recent(&launcher::recents_file(&home), root) {
        eprintln!("could not record the recent data root: {e}");
    }
}

/// Windows the app opened on itself, numbered so their labels never
/// collide. `card-*` is what the capability files grant, so a window
/// opened this way can reveal files and pick paths like the main one.
static OPENED_WINDOWS: AtomicUsize = AtomicUsize::new(0);

/// On macOS the page draws its own toolbar where the title bar was:
/// the window's content runs under the bar, the title text is hidden,
/// and the three window buttons sit centred in the toolbar's 40px row.
/// The y is set by eye: the buttons' middle lands about 1pt above it.
/// The UI leaves them room and marks the toolbar as a drag region
/// (`App.vue`, capabilities/window-drag.json).
fn under_title_bar<'a>(
    builder: WebviewWindowBuilder<'a, Wry, AppHandle>,
) -> WebviewWindowBuilder<'a, Wry, AppHandle> {
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(16.0, 21.0));
    builder
}

/// The two rules every window of the app follows (`navigation.rs`).
///
/// **A window shows the app, never someone else's page.** Rendered
/// documents carry links we did not author — the `↗` outlink, and every
/// `<a>` that came out of the source content (a "Sent via Superhuman"
/// footer, a newsletter's tracking link). Following one in place would
/// replace the whole UI with a marketing page and leave no chrome to
/// come back from, so a web, mail or phone link goes to the OS, and any
/// other scheme nowhere.
///
/// **A `target="_blank"` link opens a window.** A webview has no tab
/// strip, so without this the card chrome's "open this card alone" ↗
/// and the grid's double-click would do nothing in the app. A page of the app
/// gets a second window of the app, under the same rules; anything else
/// goes where a navigation to it would.
///
/// The app's origin is read at each navigation, not fixed when the
/// window opens: the main window moves between the libraries screen and
/// each library's server, and each server has a port of its own.
fn app_window<'a>(
    builder: WebviewWindowBuilder<'a, Wry, AppHandle>,
    app: &AppHandle,
) -> WebviewWindowBuilder<'a, Wry, AppHandle> {
    keep_to_the_app(under_title_bar(builder), app)
}

/// Those rules, for a window that keeps the system's title bar.
fn keep_to_the_app<'a>(
    builder: WebviewWindowBuilder<'a, Wry, AppHandle>,
    app: &AppHandle,
) -> WebviewWindowBuilder<'a, Wry, AppHandle> {
    let nav_app = app.clone();
    let new_app = app.clone();
    let zoom_app = app.clone();
    builder
        // Tauri's file-drop handler claims every drag over the webview,
        // so WebKit never fires a page's own dragover or drop: the grids'
        // drag-a-column-to-group bar (SortableJS) would do nothing. Nothing
        // here listens for Tauri's drop events. Without it, a file
        // dropped from Finder is WebKit's to open: see `on_navigation`.
        .disable_drag_drop_handler()
        // A new page starts at the webview's default zoom; put it back at
        // the View menu's.
        .on_page_load(move |window, payload| {
            if payload.event() == PageLoadEvent::Finished {
                let _ = window.set_zoom(page_zoom(&zoom_app));
            }
        })
        // A file dropped on the window is a `file:` navigation, which goes
        // nowhere: WebKit would show it in place of the app.
        .on_navigation(move |next| {
            match navigation::navigation(next, app_origin(&nav_app).as_ref(), &launcher_page_url())
            {
                Destination::App => true,
                Destination::Os => {
                    open_externally(&nav_app, next);
                    false
                }
                Destination::Nowhere => {
                    eprintln!("refused to navigate to {next}");
                    false
                }
            }
        })
        .on_new_window(move |url, _features: NewWindowFeatures| {
            match navigation::new_window(&url, app_origin(&new_app).as_ref(), &launcher_page_url())
            {
                Destination::App => open_card_window(&new_app, url),
                Destination::Os => open_externally(&new_app, &url),
                Destination::Nowhere => eprintln!("refused to open a window at {url}"),
            }
            NewWindowResponse::Deny
        })
}

/// A second window of the app at `url`, built afresh rather than handed
/// back to WebKit as the answer to `window.open`. That answer must use
/// the opener's configuration, scripts included, and Tauri's script
/// naming the window (`__TAURI_INTERNALS__.metadata`) cannot be
/// redefined, so the opener's runs first and wins: a window built that
/// way believes it is `main`, and dragging its toolbar moves the main
/// window. Both windows use the default website data store, so they
/// still share the session cookie. Built on a task, not in the
/// callback: Tauri warns that building a window from a synchronous
/// handler deadlocks on Windows.
fn open_card_window(app: &AppHandle, url: Url) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let label = format!("card-{}", OPENED_WINDOWS.fetch_add(1, Ordering::Relaxed));
        let built = app_window(
            WebviewWindowBuilder::new(&app, &label, WebviewUrl::External(url.clone()))
                .title("Datalib")
                .inner_size(1100.0, 760.0)
                .min_inner_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
            &app,
        )
        .build();
        if let Err(e) = built {
            eprintln!("could not open a window for {url}: {e}");
        }
    });
}

fn open_externally(app: &AppHandle, url: &Url) {
    if let Err(e) = app.opener().open_url(url.as_str(), None::<&str>) {
        eprintln!("could not open {url} externally: {e}");
    }
}

fn app_origin(app: &AppHandle) -> Option<Url> {
    app.state::<AppOrigin>()
        .0
        .lock()
        .expect("app origin lock")
        .clone()
}

/// Spawn the bundled `datalib-http` against `root` on an ephemeral
/// localhost port and wait for it to print its URL. Blocking: run on a
/// worker thread, not the event loop.
fn start_backend(app: &AppHandle, library: PathBuf, init: bool) -> anyhow::Result<String> {
    let http_bin = resolve_bundled(app, "datalib-http", "DATALIB_HTTP_BIN").ok_or_else(|| {
        anyhow::anyhow!(
            "datalib-http binary not found (no bundled copy, and \
             only a debug build reads $DATALIB_HTTP_BIN)"
        )
    })?;

    if launcher::is_encrypted_library(&library) {
        unlock_encrypted(app, &library)?;
    }
    let root = launcher::server_root(&library);
    backend_output::remove_left_behind(&std::env::temp_dir());
    let protected_env = protected_server_env(&root, &library)?;
    let own_map_tiles = (launcher::is_encrypted_library(&library) || !protected_env.is_empty())
        .then(|| launcher::own_map_tiles_dir(&root));
    let locks = if cfg!(target_os = "macos") {
        locks_at_open(app)
    } else {
        lockdown::Locks::default()
    };
    let lockdown_env = if locks.any() {
        let real = |p: &Path| {
            p.canonicalize()
                .map_err(|e| anyhow::anyhow!("follow {}: {e}", p.display()))
        };
        let (real_root, real_library) = (real(&root)?, real(&library)?);
        for folder in lockdown::folders(locks, &real_root) {
            std::fs::create_dir_all(&folder)
                .map_err(|e| anyhow::anyhow!("make {}: {e}", folder.display()))?;
        }
        watch_refusals(app).map_err(|e| anyhow::anyhow!("start log stream: {e}"))?;
        let shared_map_tiles = if locks.writes && own_map_tiles.is_none() {
            make_shared_map_tiles_dir()
        } else {
            None
        };
        let writable = lockdown::writable(&real_library, &real_root, shared_map_tiles);
        Some((
            lockdown::profile(locks, &writable),
            lockdown::server_env(locks, &real_root),
        ))
    } else {
        None
    };

    let mut server = match &lockdown_env {
        Some((profile, _)) => {
            let mut held = Command::new("/usr/bin/sandbox-exec");
            held.args(profile.args()).arg(&http_bin);
            held
        }
        None => Command::new(&http_bin),
    };
    if has_protected_folder() {
        let home = account_home()
            .ok_or_else(|| anyhow::anyhow!("the account database names no home directory"))?;
        server
            .env_clear()
            .envs(
                std::env::vars_os()
                    .filter(|(name, _)| name.to_str().is_some_and(protected::server_inherits)),
            )
            .env("PATH", protected::SYSTEM_PATH)
            .env("HOME", home);
    }
    let mut child = server
        .arg(&root)
        .arg("--no-open")
        .arg("--url-stdout")
        .args(init.then_some("--init"))
        .env("DATALIB_BIND", "127.0.0.1:0")
        // The backend exits when this pipe hits EOF, which the kernel
        // arranges however the shell goes — the `kill` at exit is for
        // the ways it can still run code, this is for the ones it
        // can't. `child` keeps the write end; never `take()` it.
        .env("DATALIB_PARENT_PIPE", "0")
        .envs(protected_env)
        // `datalib_runtime::cache::MAP_TILES_DIR_ENV`.
        .envs(own_map_tiles.map(|dir| ("DATALIB_MAP_TILES_DIR", dir)))
        .envs(lockdown_env.into_iter().flat_map(|(_, env)| env))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow::anyhow!("spawn {}: {e}", http_bin.display()))?;

    let url = backend_output::await_url(&mut child, &root, std::time::Duration::from_secs(15))
        .map_err(|e| anyhow::anyhow!(e))?;

    *app.state::<HttpChild>().0.lock().expect("http child lock") = Some(child);
    *app.state::<DataRoot>().0.lock().expect("data root lock") = Some(library);
    Ok(url)
}

/// The shared map tiles' folder by its real path, made here because a
/// server under the write lock cannot make its parent. A library opens
/// without it: its maps then say why they keep no tiles.
fn make_shared_map_tiles_dir() -> Option<PathBuf> {
    let home = if has_protected_folder() {
        account_home()
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    };
    let dir = launcher::shared_map_tiles_dir(&home?);
    match std::fs::create_dir_all(&dir).and_then(|()| dir.canonicalize()) {
        Ok(dir) => Some(dir),
        Err(e) => {
            eprintln!("make the shared map tiles' folder {}: {e}", dir.display());
            None
        }
    }
}

/// What keeps a protected library's sign-ins and temp files in its folder;
/// nothing for any other library, which uses latchkey's and the OS's defaults.
fn protected_server_env(
    root: &Path,
    library: &Path,
) -> anyhow::Result<Vec<(&'static str, std::ffi::OsString)>> {
    let Some(container) = protected_container() else {
        return Ok(Vec::new());
    };
    if !protected::is_protected(root, &container) {
        return Ok(Vec::new());
    }
    let refused = |e: std::io::Error, what: String| {
        if launcher::is_encrypted_library(library) && protected::refused_by_macos(&e) {
            anyhow::Error::new(MacosRefused)
        } else {
            anyhow::anyhow!("{what}: {e}")
        }
    };
    let real_root = root
        .canonicalize()
        .map_err(|e| refused(e, format!("follow {}", root.display())))?;
    protected::reach(&real_root).map_err(|e| {
        refused(
            e,
            format!("write in {}", protected::temp_dir(&real_root).display()),
        )
    })?;
    let real_library = library
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("follow {}: {e}", library.display()))?;
    Ok(protected::server_env(&real_root, &real_library))
}

fn fatal(app: &AppHandle, msg: String) {
    eprintln!("{msg}");
    let handle = app.clone();
    app.dialog()
        .message(msg)
        .title("Datalib failed to start")
        .kind(MessageDialogKind::Error)
        .show(move |_| handle.exit(1));
}
