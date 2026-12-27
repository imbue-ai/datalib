//! What each of this source's uuids is minted from. The entity kinds are
//! part of the recipe, so they never change.

use datalib_id::{composite_key, IdNamespace, Identity};
use datalib_time::record_stamp_ms;

fn identity(
    source_id: &str,
    entity_kind: &'static str,
    natural_key: String,
    when: Option<&str>,
) -> Identity {
    let at = when.and_then(record_stamp_ms);
    Identity::mint(
        IdNamespace::Pdf,
        source_id,
        None,
        entity_kind,
        natural_key,
        at,
    )
}

/// A PDF is its bytes, so the same one at two paths is one document.
/// `when` is the stamp its node stores, which the bytes say too.
pub fn document(source_id: &str, blake3: &str, when: Option<&str>) -> Identity {
    identity(source_id, "document", blake3.to_string(), when)
}

pub fn page(source_id: &str, blake3: &str, number: u32, when: Option<&str>) -> Identity {
    let key = composite_key(&[blake3, &number.to_string()]);
    identity(source_id, "page", key, when)
}

/// A folder under the source's root, by its path there (`Missions/Borg`).
pub fn folder(source_id: &str, path: &str) -> Identity {
    identity(source_id, "folder", path.to_string(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_its_number_in_its_documents_bytes() {
        let at = "2024-01-15T10:30:00-08:00";
        let document = document("pdf", "abc", Some(at));
        assert_eq!(datalib_id::stamp_of(&document.uuid), record_stamp_ms(at));
        assert_eq!(page("pdf", "abc", 1, None).natural_key, "abc#1");
        assert_ne!(
            page("pdf", "abc", 1, None).uuid,
            page("pdf", "abc", 2, None).uuid
        );
    }
}
