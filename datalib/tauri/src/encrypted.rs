//! An encrypted library on macOS: an encrypted disk image attached at the
//! library's `data/` while it is open, whose passphrase only this Mac's
//! Secure Enclave can unseal, after Touch ID or the login password. What it
//! protects and what it does not: README.md, "An encrypted library".
//!
//! Which files make one is the launcher's (`launcher::is_encrypted_library`);
//! this file holds what `hdiutil` is run with, what its answers mean, and
//! the unlock file. The Secure Enclave calls are in `secure_enclave.rs`.
//!
//! Nothing here may reference `tauri`: `//datalib/tauri:encrypted_test`
//! compiles this file on its own.

use std::ffi::OsString;
use std::path::Path;

pub const HDIUTIL: &str = "/usr/bin/hdiutil";

/// The most the volume can hold. A sparse bundle only takes the space its
/// files fill, so the ceiling costs nothing until it is used.
pub const SIZE_CEILING: &str = "2t";

/// What the volume calls itself. With `-nobrowse` it appears nowhere a
/// person looks, so this is only what `diskutil list` shows.
pub const VOLUME_NAME: &str = "Datalib";

/// Every call reads the passphrase from stdin (`-stdinpass`), so it is on
/// no command line.
pub fn create_args(volume: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "create",
        "-type",
        "SPARSEBUNDLE",
        "-fs",
        "APFS",
        "-encryption",
        "AES-256",
        "-stdinpass",
        "-size",
        SIZE_CEILING,
        "-volname",
        VOLUME_NAME,
    ]
    .map(OsString::from)
    .into();
    args.push(volume.into());
    args
}

/// Attached out of Finder's sidebar and off the desktop (`-nobrowse`), at
/// the library's own folder rather than under `/Volumes`, with file owners
/// kept, so the person's files are theirs on it. Attaching a volume that
/// is already attached there does nothing and succeeds.
pub fn attach_args(volume: &Path, mount_point: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["attach", "-stdinpass", "-nobrowse", "-owners", "on"]
        .map(OsString::from)
        .into();
    args.push("-mountpoint".into());
    args.push(mount_point.into());
    args.push(volume.into());
    args
}

/// Never `-force`: it detaches under a process still writing, which can
/// cut off a store's write halfway.
pub fn detach_args(mount_point: &Path) -> Vec<OsString> {
    vec!["detach".into(), mount_point.into()]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachError {
    /// The passphrase does not open the volume.
    WrongPassphrase,
    Failed(String),
}

/// `hdiutil attach` exits 1 for a wrong passphrase as for most failures;
/// only its message tells them apart.
pub fn attach_outcome(exit_code: Option<i32>, stderr: &str) -> Result<(), AttachError> {
    match exit_code {
        Some(0) => Ok(()),
        _ if stderr.contains("Authentication error") => Err(AttachError::WrongPassphrase),
        _ => Err(AttachError::Failed(stderr.trim().to_string())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetachError {
    /// A process still has a file on the volume open (`Resource busy`).
    Busy,
    Failed(String),
}

pub fn detach_outcome(exit_code: Option<i32>, stderr: &str) -> Result<(), DetachError> {
    match exit_code {
        Some(0) => Ok(()),
        Some(16) => Err(DetachError::Busy),
        _ => Err(DetachError::Failed(stderr.trim().to_string())),
    }
}

/// Something is attached at `mount_point`: it is on another filesystem than
/// the folder that holds it.
#[cfg(unix)]
pub fn is_attached(mount_point: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev());
    match (dev(mount_point), mount_point.parent().map(dev)) {
        (Ok(inner), Some(Ok(outer))) => inner != outer,
        _ => false,
    }
}

#[cfg(not(unix))]
pub fn is_attached(_mount_point: &Path) -> bool {
    false
}

/// How many random bytes make a recovery key: 160 bits, written as 32
/// characters.
pub const RECOVERY_KEY_BYTES: usize = 20;

/// Crockford's base-32 letters: no I, L, O or U, so nothing read off a
/// printout is mistaken for another letter.
const RECOVERY_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// The recovery key, which is the volume's passphrase itself, in groups of
/// four as FileVault shows its own. Exactly this text opens the volume,
/// in Datalib or in Finder's password prompt for the bundle.
pub fn recovery_key(random: &[u8; RECOVERY_KEY_BYTES]) -> String {
    let mut chars = Vec::with_capacity(32);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &byte in random {
        acc = (acc << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            chars.push(RECOVERY_ALPHABET[((acc >> bits) & 31) as usize] as char);
        }
    }
    chars
        .chunks(4)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

/// What `unlock.json` holds: the Secure Enclave's own encryption of the key
/// it made (useless on any other Mac), and the passphrase sealed to that
/// key's public half. No secret is in it in the clear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlock {
    pub secure_enclave_key: Vec<u8>,
    pub sealed_passphrase: Vec<u8>,
}

/// The one way a passphrase is sealed: ECIES on P-256 with a one-time key,
/// X9.63 KDF over SHA-256, AES-GCM (Security framework's
/// `kSecKeyAlgorithmECIESEncryptionCofactorVariableIVX963SHA256AESGCM`).
pub const SEAL_ALGORITHM: &str = "ecies-cofactor-variable-iv-x963-sha256-aes-gcm";

const UNLOCK_VERSION: u64 = 1;

impl Unlock {
    pub fn to_json(&self) -> String {
        let json = serde_json::json!({
            "version": UNLOCK_VERSION,
            "algorithm": SEAL_ALGORITHM,
            "secure_enclave_key": hex(&self.secure_enclave_key),
            "sealed_passphrase": hex(&self.sealed_passphrase),
        });
        serde_json::to_string_pretty(&json).expect("a JSON object serializes") + "\n"
    }

    /// Refuses a file this build cannot use, naming what it found.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let json: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
        let version = json.get("version").and_then(|v| v.as_u64());
        if version != Some(UNLOCK_VERSION) {
            return Err(format!("version {version:?}, expected {UNLOCK_VERSION}"));
        }
        let algorithm = json.get("algorithm").and_then(|v| v.as_str());
        if algorithm != Some(SEAL_ALGORITHM) {
            return Err(format!(
                "algorithm {algorithm:?}, expected {SEAL_ALGORITHM}"
            ));
        }
        let field = |name: &str| {
            json.get(name)
                .and_then(|v| v.as_str())
                .and_then(unhex)
                .ok_or_else(|| format!("no hex {name}"))
        };
        Ok(Unlock {
            secure_enclave_key: field("secure_enclave_key")?,
            sealed_passphrase: field("sealed_passphrase")?,
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn every_call_reads_the_passphrase_from_stdin() {
        let volume = Path::new("/L/Secret/library.sparsebundle");
        let data = Path::new("/L/Secret/data");
        let create = create_args(volume);
        assert!(create.contains(&"-stdinpass".into()));
        assert!(create.contains(&"AES-256".into()));
        assert_eq!(create.last(), Some(&OsString::from(volume)));
        let attach = attach_args(volume, data);
        assert_eq!(attach[0], "attach");
        assert!(attach.contains(&"-stdinpass".into()));
        assert!(attach.contains(&"-nobrowse".into()));
        assert_eq!(
            attach[attach.len() - 3..],
            [
                "-mountpoint".into(),
                OsString::from(data),
                OsString::from(volume)
            ]
        );
    }

    /// A detach under a process that is still writing can leave a store
    /// half-written, so it is never forced.
    #[test]
    fn a_detach_is_never_forced() {
        let args = detach_args(Path::new("/L/Secret/data"));
        assert_eq!(args, ["detach".into(), OsString::from("/L/Secret/data")]);
        assert!(!args.iter().any(|a| a.to_string_lossy().contains("force")));
    }

    /// The exit codes and messages measured on macOS 26.7.2.
    #[test]
    fn hdiutils_answers_are_told_apart() {
        assert_eq!(attach_outcome(Some(0), ""), Ok(()));
        assert_eq!(
            attach_outcome(Some(1), "hdiutil: attach failed - Authentication error\n"),
            Err(AttachError::WrongPassphrase)
        );
        assert_eq!(
            attach_outcome(
                Some(1),
                "hdiutil: attach failed - No such file or directory\n"
            ),
            Err(AttachError::Failed(
                "hdiutil: attach failed - No such file or directory".into()
            ))
        );
        assert_eq!(
            attach_outcome(None, ""),
            Err(AttachError::Failed("".into()))
        );
        assert_eq!(detach_outcome(Some(0), ""), Ok(()));
        assert_eq!(
            detach_outcome(
                Some(16),
                "hdiutil: couldn't unmount \"disk7\" - Resource busy"
            ),
            Err(DetachError::Busy)
        );
        assert!(matches!(
            detach_outcome(
                Some(1),
                "hdiutil: detach failed - No such file or directory"
            ),
            Err(DetachError::Failed(_))
        ));
    }

    #[test]
    fn an_ordinary_folder_has_nothing_attached() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        std::fs::create_dir(&data).unwrap();
        assert!(!is_attached(&data));
        assert!(!is_attached(&tmp.path().join("missing")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mount_point_is_attached() {
        // The Preboot volume, attached inside `/System/Volumes` on every Mac
        // since Big Sur. Not the Data volume: `/` and `/System/Volumes`
        // report its device too, through the firmlinks.
        assert!(is_attached(&PathBuf::from("/System/Volumes/Preboot")));
    }

    /// Every bit of the random bytes reaches the key, in letters that
    /// cannot be misread, so the key is as strong as the bytes.
    #[test]
    fn a_recovery_key_spells_out_every_random_bit() {
        assert_eq!(
            recovery_key(&[0; RECOVERY_KEY_BYTES]),
            "0000-0000-0000-0000-0000-0000-0000-0000"
        );
        assert_eq!(
            recovery_key(&[0xff; RECOVERY_KEY_BYTES]),
            "ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ"
        );
        let mut one_bit = [0; RECOVERY_KEY_BYTES];
        one_bit[RECOVERY_KEY_BYTES - 1] = 1;
        assert_eq!(
            recovery_key(&one_bit),
            "0000-0000-0000-0000-0000-0000-0000-0001"
        );
        let key = recovery_key(&[0x5a; RECOVERY_KEY_BYTES]);
        assert!(!key.contains(['I', 'L', 'O', 'U']), "{key}");
        assert_eq!(key.replace('-', "").len(), 32);
    }

    #[test]
    fn the_unlock_file_reads_back_what_it_wrote() {
        let unlock = Unlock {
            secure_enclave_key: vec![0, 1, 0xab, 0xff],
            sealed_passphrase: vec![9; 125],
        };
        let text = unlock.to_json();
        assert!(text.contains(SEAL_ALGORITHM));
        assert_eq!(Unlock::from_json(&text), Ok(unlock));
    }

    /// A file a later build wrote, or one damaged, is refused by name
    /// rather than tried with the wrong key.
    #[test]
    fn an_unlock_file_this_build_cannot_use_is_refused() {
        let ok = Unlock {
            secure_enclave_key: vec![1],
            sealed_passphrase: vec![2],
        }
        .to_json();
        let later = ok.replace("\"version\": 1", "\"version\": 2");
        assert!(Unlock::from_json(&later).unwrap_err().contains("version"));
        let other = ok.replace(SEAL_ALGORITHM, "rot13");
        assert!(Unlock::from_json(&other).unwrap_err().contains("algorithm"));
        let odd = ok.replace("\"02\"", "\"0\"");
        assert!(Unlock::from_json(&odd)
            .unwrap_err()
            .contains("sealed_passphrase"));
        assert!(Unlock::from_json("{").is_err());
    }
}
