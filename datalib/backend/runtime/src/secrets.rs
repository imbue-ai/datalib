//! A secret a person pasted for a step, a token for a service: one file
//! each, `system/secrets/<name>`, holding the value and nothing else. A
//! step's params name it under a key ending in `_secret`, and the step
//! reads the file; the value is never in the config, the environment, an
//! argument or a log (`docs/dev/step_protocol.md` § "A secret your step
//! needs", `docs/dev/security_posture.md` § "The rule for a secret").

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::layout::system_dir;

/// The folder the secrets are in, relative to the data root: the path a
/// step reads, since its working directory is the data root.
pub const SECRETS_DIR_REL: &str = "system/secrets";

/// Far more than any token; small enough that nothing fills the disk
/// through here.
pub const MAX_BYTES: usize = 64 * 1024;

pub fn secrets_dir(data_root: &Path) -> PathBuf {
    system_dir(data_root).join("secrets")
}

/// A name is a file name no shell or path can misread: lowercase letters,
/// digits, `.`, `_` and `-`, starting with a letter or digit.
pub fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let first_ok = bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    first_ok
        && name.len() <= 100
        && bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn path_of(data_root: &Path, name: &str) -> io::Result<PathBuf> {
    if !valid_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name:?} is not a secret's name: lowercase letters, digits, '.', '_' and '-'"),
        ));
    }
    Ok(secrets_dir(data_root).join(name))
}

/// The value, with the whitespace a paste brings trimmed off; `None` when
/// no secret has that name.
pub fn read(data_root: &Path, name: &str) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path_of(data_root, name)?) {
        Ok(value) => Ok(Some(value.trim().to_string())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Store `value`, trimmed, replacing what the name held. The folder is
/// made owner-only and the file 0600.
pub fn write(data_root: &Path, name: &str, value: &str) -> io::Result<()> {
    let path = path_of(data_root, name)?;
    let value = value.trim();
    if value.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a secret cannot be empty",
        ));
    }
    if value.len() > MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("a secret is at most {MAX_BYTES} bytes"),
        ));
    }
    let dir = secrets_dir(data_root);
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    crate::atomic::write_owner_only(&path, value.as_bytes())
}

/// `false` when there was nothing by that name.
pub fn delete(data_root: &Path, name: &str) -> io::Result<bool> {
    match std::fs::remove_file(path_of(data_root, name)?) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Every secret's name and when it was last set, by name. A file whose
/// name is not a secret's (an editor's backup) is not one.
pub fn list(data_root: &Path) -> io::Result<Vec<(String, SystemTime)>> {
    let entries = match std::fs::read_dir(secrets_dir(data_root)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        if !valid_name(&name) || !entry.file_type()?.is_file() {
            continue;
        }
        out.push((name, entry.metadata()?.modified()?));
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_plain_file_names() {
        assert!(valid_name("beeper.token"));
        assert!(valid_name("work-slack_2"));
        assert!(!valid_name(""));
        assert!(!valid_name(".hidden"));
        assert!(!valid_name("../config.toml"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name("Token"));
        assert!(!valid_name(&"a".repeat(101)));
    }

    /// A pasted value comes back without the newline the paste brought,
    /// in a file only its owner can read, and is gone once deleted.
    #[test]
    fn a_written_secret_reads_back_trimmed_and_owner_only() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(read(root.path(), "beeper.token").unwrap(), None);
        write(root.path(), "beeper.token", "  bat_abc\n").unwrap();
        assert_eq!(
            read(root.path(), "beeper.token").unwrap().as_deref(),
            Some("bat_abc")
        );
        let file = root.path().join(SECRETS_DIR_REL).join("beeper.token");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "bat_abc");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(&secrets_dir(root.path())), 0o700);
        }
        let names: Vec<String> = list(root.path())
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["beeper.token"]);
        assert!(delete(root.path(), "beeper.token").unwrap());
        assert!(!delete(root.path(), "beeper.token").unwrap());
        assert!(list(root.path()).unwrap().is_empty());
    }

    #[test]
    fn an_empty_value_or_a_bad_name_is_refused() {
        let root = tempfile::tempdir().unwrap();
        assert!(write(root.path(), "x", " \n").is_err());
        assert!(write(root.path(), "../x", "v").is_err());
        assert!(read(root.path(), "../x").is_err());
    }
}
