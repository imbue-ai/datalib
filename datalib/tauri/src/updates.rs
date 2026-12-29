//! What the Settings window's update check decides: which release is
//! newer, what is run to fetch it, who must have signed it, and where the
//! "check on startup" choice is kept. Nothing here may reference `tauri`
//! (BUILD.bazel's `updates_test` compiles this file alone).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Named in full, since whoever launches the app chooses its `PATH`.
pub const CURL: &str = "/usr/bin/curl";
pub const CODESIGN: &str = "/usr/bin/codesign";
pub const PLUTIL: &str = "/usr/bin/plutil";

const LATEST_RELEASE: &str = "https://api.github.com/repos/imbue-ai/datalib/releases/latest";
const RELEASES: &str = "https://github.com/imbue-ai/datalib/releases";
const DMG: &str = "Datalib-aarch64-apple-darwin.dmg";
const BUNDLE_ID: &str = "com.imbue.datalib";

/// The Team ID Imbue's Developer ID certificate signs a release with.
const TEAM_ID: &str = "LDDYAR29MP";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    major: u32,
    minor: u32,
    patch: u32,
}

impl Version {
    /// `1.2.3` and nothing else: the text becomes part of a URL and of a
    /// file's name.
    pub fn parse(text: &str) -> Option<Version> {
        let mut parts = text.split('.').map(|part| {
            let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| part.parse::<u32>().ok()).flatten()
        });
        let version = Version {
            major: parts.next()??,
            minor: parts.next()??,
            patch: parts.next()??,
        };
        parts.next().is_none().then_some(version)
    }

    pub fn dmg_url(self) -> String {
        format!("{RELEASES}/download/v{self}/{DMG}")
    }

    pub fn notes_url(self) -> String {
        format!("{RELEASES}/tag/v{self}")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The release this app is, or `None` for a build from source, which
/// bundles as `source_version`: a release overrides `tauri.conf.json`'s
/// version with its tag's (`build-signed-app.sh`).
pub fn installed(bundle_version: &str, source_version: &str) -> Option<Version> {
    Version::parse(bundle_version).filter(|_| bundle_version != source_version)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Of its disk image.
    pub bytes: u64,
}

/// Reads GitHub's answer about the latest release. Its links are not
/// used: `Version::dmg_url` names the file from the version alone.
pub fn read_latest(json: &str) -> Result<Release, String> {
    let answer: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("GitHub's answer is not JSON: {e}"))?;
    let tag = answer["tag_name"]
        .as_str()
        .ok_or("GitHub's answer names no release.")?;
    let version = tag
        .strip_prefix('v')
        .and_then(Version::parse)
        .ok_or_else(|| format!("GitHub's latest release, {tag:?}, is not a version."))?;
    let bytes = answer["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|asset| asset["name"] == DMG)
        .and_then(|asset| asset["size"].as_u64())
        .ok_or_else(|| format!("Datalib {version} has no {DMG}."))?;
    Ok(Release { version, bytes })
}

pub fn is_newer(release: Version, installed: Option<Version>) -> bool {
    installed.is_none_or(|installed| release > installed)
}

/// `-q` first, so a `~/.curlrc` adds nothing. Nothing sent says who is
/// asking or which version they have.
fn curl_args(url: &str) -> Vec<OsString> {
    [
        "-q",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--connect-timeout",
        "30",
        "--user-agent",
        "datalib",
        url,
    ]
    .map(OsString::from)
    .to_vec()
}

pub fn check_args() -> Vec<OsString> {
    let mut args = curl_args(LATEST_RELEASE);
    args.extend(["--max-time", "30"].map(OsString::from));
    args
}

pub fn download_args(version: Version, to: &Path) -> Vec<OsString> {
    let mut args = curl_args(&version.dmg_url());
    // Slower than 1 kB/s for a minute is a stalled download.
    args.extend(["--speed-limit", "1000", "--speed-time", "60", "--output"].map(OsString::from));
    args.push(to.into());
    args
}

/// The disk image is Imbue's. `codesign` also refuses one cut short or
/// changed since it was signed.
pub fn verify_dmg_args(dmg: &Path) -> Vec<OsString> {
    let signed_by_imbue =
        format!(r#"=anchor apple generic and certificate leaf[subject.OU] = "{TEAM_ID}""#);
    vec![
        "--verify".into(),
        "--strict".into(),
        "-R".into(),
        signed_by_imbue.into(),
        dmg.into(),
    ]
}

/// The app in it is Datalib, signed by Imbue and notarized by Apple.
pub fn verify_app_args(app: &Path) -> Vec<OsString> {
    let requirement = format!(
        r#"=anchor apple generic and certificate leaf[subject.OU] = "{TEAM_ID}" and identifier "{BUNDLE_ID}" and notarized"#
    );
    vec![
        "--verify".into(),
        "--deep".into(),
        "--strict".into(),
        "-R".into(),
        requirement.into(),
        app.into(),
    ]
}

pub fn mount_args(dmg: &Path, at: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["attach", "-nobrowse", "-readonly", "-noautoopen"]
        .map(OsString::from)
        .to_vec();
    args.extend(["-mountpoint".into(), at.into(), dmg.into()]);
    args
}

pub fn unmount_args(at: &Path) -> Vec<OsString> {
    vec!["detach".into(), "-force".into(), at.into()]
}

pub fn app_version_args(app: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-extract", "CFBundleShortVersionString", "raw", "-o", "-"]
        .map(OsString::from)
        .to_vec();
    args.push(app.join("Contents/Info.plist").into());
    args
}

/// An older release is signed by Imbue too, and whoever can publish on
/// GitHub could offer one again as if it were new.
pub fn check_app_version(promised: Version, plist_says: &str) -> Result<(), String> {
    let found = plist_says.trim();
    if Version::parse(found) == Some(promised) {
        return Ok(());
    }
    Err(format!(
        "GitHub offered Datalib {promised}, but the download holds {found:?}."
    ))
}

pub fn dmg_file(dir: &Path, version: Version) -> PathBuf {
    dir.join(format!("Datalib-{version}.dmg"))
}

/// Where the check stands. Kept by the shell, drawn by the Settings
/// window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    NotChecked,
    Checking,
    UpToDate(Release),
    Available(Release),
    Downloading {
        release: Release,
        to: PathBuf,
    },
    Verifying(Release),
    Ready {
        release: Release,
        dmg: PathBuf,
    },
    Failed(String),
}

impl Status {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Status::Checking | Status::Downloading { .. } | Status::Verifying(_)
        )
    }

    /// For the page. `downloaded` is how much of the file is on disk.
    pub fn to_json(&self, downloaded: impl Fn(&Path) -> u64) -> serde_json::Value {
        let about = |state: &str, release: &Release| {
            serde_json::json!({
                "state": state,
                "version": release.version.to_string(),
                "bytes": release.bytes,
                "notes_url": release.version.notes_url(),
            })
        };
        match self {
            Status::NotChecked => serde_json::json!({ "state": "not_checked" }),
            Status::Checking => serde_json::json!({ "state": "checking" }),
            Status::UpToDate(release) => about("up_to_date", release),
            Status::Available(release) => about("available", release),
            Status::Downloading { release, to } => {
                let mut json = about("downloading", release);
                json["downloaded"] = downloaded(to).into();
                json
            }
            Status::Verifying(release) => about("verifying", release),
            Status::Ready { release, .. } => about("ready", release),
            Status::Failed(why) => serde_json::json!({ "state": "failed", "message": why }),
        }
    }
}

const ON_STARTUP: &str = "check_for_updates_on_startup";

pub fn settings_file(config_dir: &Path) -> PathBuf {
    config_dir.join("settings.json")
}

/// Off unless the file says otherwise, so a file that cannot be read
/// never sends anything.
pub fn load_on_startup(file: &Path) -> bool {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some_and(|settings| settings[ON_STARTUP] == true)
}

pub fn save_on_startup(file: &Path, on: bool) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(
        file,
        format!("{:#}\n", serde_json::json!({ ON_STARTUP: on })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn answer(tag: &str, asset: &str) -> String {
        serde_json::json!({
            "tag_name": tag,
            "assets": [
                { "name": "datalib-aarch64-apple-darwin.tar.gz", "size": 1 },
                { "name": asset, "size": 159_472_640, "browser_download_url": "https://example.com/x" },
            ],
        })
        .to_string()
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(v("0.100.0") > v("0.64.9"));
        assert!(v("1.0.0") > v("0.100.0"));
        assert_eq!(v("0.64.0").to_string(), "0.64.0");
    }

    #[test]
    fn only_three_plain_numbers_are_a_version() {
        for text in [
            "",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "+1.2.3",
            "1.2.3-rc1",
            "1.2./3",
            "1..3",
        ] {
            assert_eq!(Version::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn only_a_later_release_is_an_update() {
        assert!(is_newer(v("0.65.0"), Some(v("0.64.0"))));
        assert!(!is_newer(v("0.64.0"), Some(v("0.64.0"))));
        assert!(!is_newer(v("0.63.0"), Some(v("0.64.0"))));
        assert!(is_newer(v("0.64.0"), None));
    }

    #[test]
    fn a_build_from_source_is_no_release() {
        assert_eq!(installed("0.64.0", "0.10.0"), Some(v("0.64.0")));
        assert_eq!(installed("0.10.0", "0.10.0"), None);
    }

    /// The shell tells a source build by the crate's version, which only
    /// works while the bundle's checked-in one is the same.
    #[test]
    fn the_crate_and_the_bundle_have_one_version_in_the_tree() {
        let version_of = |text: &str, key: &str| {
            let rest = &text[text.find(key).unwrap() + key.len()..];
            rest.split('"').next().unwrap().to_string()
        };
        assert_eq!(
            version_of(include_str!("../tauri.conf.json"), r#""version": ""#),
            version_of(include_str!("../Cargo.toml"), "\nversion = \""),
        );
    }

    #[test]
    fn the_download_is_named_from_the_version_not_from_the_answer() {
        let release = read_latest(&answer("v0.65.0", DMG)).unwrap();
        assert_eq!(release.version, v("0.65.0"));
        assert_eq!(release.bytes, 159_472_640);
        assert_eq!(
            release.version.dmg_url(),
            "https://github.com/imbue-ai/datalib/releases/download/v0.65.0/Datalib-aarch64-apple-darwin.dmg"
        );
    }

    #[test]
    fn an_answer_with_no_release_for_this_mac_is_an_error() {
        for (json, says) in [
            ("<html>".to_string(), "not JSON"),
            ("{}".to_string(), "names no release"),
            (answer("nightly", DMG), "is not a version"),
            (answer("v1.0.0/../../x", DMG), "is not a version"),
            (answer("v0.65.0", "Datalib.exe"), "has no Datalib-aarch64"),
        ] {
            let err = read_latest(&json).unwrap_err();
            assert!(err.contains(says), "{err}");
        }
    }

    #[test]
    fn curl_reads_no_config_and_speaks_only_https() {
        let to = Path::new("/tmp/x.dmg");
        for args in [check_args(), download_args(v("0.65.0"), to)] {
            assert_eq!(args[0], "-q");
            for flag in ["--proto", "--proto-redir"] {
                let at = args.iter().position(|a| a == flag).unwrap();
                assert_eq!(args[at + 1], "=https");
            }
        }
    }

    #[test]
    fn an_older_app_under_a_new_tag_is_refused() {
        assert_eq!(check_app_version(v("0.65.0"), "0.65.0\n"), Ok(()));
        let err = check_app_version(v("0.65.0"), "0.51.0\n").unwrap_err();
        assert!(err.contains("0.65.0") && err.contains("0.51.0"), "{err}");
    }

    #[test]
    fn checking_on_startup_is_off_until_turned_on() {
        let tmp = tempfile::tempdir().unwrap();
        let file = settings_file(&tmp.path().join("config"));
        assert!(!load_on_startup(&file));
        save_on_startup(&file, true).unwrap();
        assert!(load_on_startup(&file));
        save_on_startup(&file, false).unwrap();
        assert!(!load_on_startup(&file));
        for unreadable in [
            "nonsense",
            "{}",
            r#"{"check_for_updates_on_startup": "yes"}"#,
        ] {
            std::fs::write(&file, unreadable).unwrap();
            assert!(!load_on_startup(&file), "{unreadable}");
        }
    }

    #[test]
    fn a_download_reports_how_far_it_is() {
        let release = Release {
            version: v("0.65.0"),
            bytes: 200,
        };
        let status = Status::Downloading {
            release,
            to: "/u/x.dmg".into(),
        };
        assert!(status.is_busy());
        let json = status.to_json(|file| {
            assert_eq!(file, Path::new("/u/x.dmg"));
            50
        });
        assert_eq!(json["state"], "downloading");
        assert_eq!(
            (&json["downloaded"], &json["bytes"]),
            (&50.into(), &200.into())
        );
    }
}
