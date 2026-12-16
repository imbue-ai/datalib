//! Every command the shell registers is one a page may call. Tauri
//! refuses a command that `build.rs` does not declare or no capability
//! grants, and only the page that called it hears: the refusal is never
//! logged, so the one place to catch a missing grant is here.

const MAIN_RS: &str = include_str!("../src/main.rs");
const BUILD_RS: &str = include_str!("../build.rs");
const LIBRARIES_SCREEN: &str = include_str!("../launcher-dist/index.html");
const DEFAULT_CAPABILITY: &str = include_str!("../capabilities/default.json");
const CAPABILITIES: &[&str] = &[
    DEFAULT_CAPABILITY,
    include_str!("../capabilities/confirm-actions.json"),
    include_str!("../capabilities/open-external-urls.json"),
    include_str!("../capabilities/open-raw-stores.json"),
    include_str!("../capabilities/pick-local-paths.json"),
    include_str!("../capabilities/reveal-local-files.json"),
    include_str!("../capabilities/switch-libraries.json"),
    include_str!("../capabilities/window-drag.json"),
];

fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let from = text.find(start).unwrap_or_else(|| panic!("no {start:?}")) + start.len();
    let len = text[from..]
        .find(end)
        .unwrap_or_else(|| panic!("no {end:?} after {start:?}"));
    &text[from..from + len]
}

fn registered() -> Vec<String> {
    between(MAIN_RS, "generate_handler![", "]")
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(String::from)
        .collect()
}

fn declared() -> Vec<String> {
    between(BUILD_RS, ".commands(&[", "]")
        .split(',')
        .map(|name| name.trim().trim_matches('"'))
        .filter(|name| !name.is_empty())
        .map(String::from)
        .collect()
}

fn grants(capability: &str, command: &str) -> bool {
    capability.contains(&format!("\"allow-{}\"", command.replace('_', "-")))
}

/// The libraries screen's calls, by name: `invoke("x"` and `run("x"`.
fn called_by_libraries_screen() -> Vec<String> {
    let mut names = Vec::new();
    for opener in ["invoke(\"", "run(\""] {
        for (at, _) in LIBRARIES_SCREEN.match_indices(opener) {
            let rest = &LIBRARIES_SCREEN[at + opener.len()..];
            names.push(rest[..rest.find('"').unwrap()].to_string());
        }
    }
    assert!(!names.is_empty(), "found no calls in the libraries screen");
    names
}

/// `launcher_open_new` was registered but not declared, so opening a new
/// encrypted library failed with "not allowed by ACL".
#[test]
fn every_registered_command_is_declared() {
    let declared = declared();
    let registered = registered();
    assert!(!registered.is_empty());
    for command in &registered {
        assert!(
            declared.contains(command),
            "build.rs does not declare {command}"
        );
    }
    for command in &declared {
        assert!(
            registered.contains(command),
            "main.rs does not register {command}"
        );
    }
}

#[test]
fn every_declared_command_is_granted() {
    for command in declared() {
        assert!(
            CAPABILITIES.iter().any(|c| grants(c, &command)),
            "no capability grants allow-{}",
            command.replace('_', "-")
        );
    }
}

/// The libraries screen is a local page, so only `default.json`, the one
/// capability with no `remote` block, reaches it.
#[test]
fn the_libraries_screen_may_call_what_it_calls() {
    for command in called_by_libraries_screen() {
        assert!(
            grants(DEFAULT_CAPABILITY, &command),
            "capabilities/default.json does not grant allow-{} for the libraries screen",
            command.replace('_', "-")
        );
    }
}
