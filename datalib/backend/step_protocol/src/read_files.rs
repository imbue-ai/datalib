//! The files a step reads that no step writes, told by what they hold, so
//! that neither a clock nor a copy of the library makes one look changed.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

/// Path under the data root → [`file_hash`] as it was before the read.
pub type ReadFiles = BTreeMap<String, Option<String>>;

/// The BLAKE3 of a file, in lowercase hex; `None` where there is no file.
pub fn file_hash(path: &Path) -> std::io::Result<Option<String>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let hash = blake3::Hasher::new().update_reader(file)?.finalize();
    Ok(Some(hash.to_hex().to_string()))
}
