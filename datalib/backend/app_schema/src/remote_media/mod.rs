// A rendered document's images on remote hosts are blocked until asked
// for (issue #648), and a file over a source's size limit is not fetched
// until asked for. The store `system/remote_media.doltlite_db` holds
// two kinds of row: an allow row records a decision to load —
// one URL, everything in one document, everything on one host,
// everything from one source, or one file a source skipped — and a
// media row records a URL fetched into the download CAS beside it, so
// opening the document again never reaches the host a second time. Both
// are committed per write, so `dolt log` is the history of who was let
// in. One table per file.

pub mod allow {
    include!("allow.rs");
}

pub mod media {
    include!("media.rs");
}

/// What an allow row covers. Its `key` is the thing named: the URL,
/// the document's `markdown_uuid`, the host, the source's id, or for a
/// `record`, [`record_key`].
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum AllowScope {
    Url,
    Document,
    Host,
    Source,
    /// One file a source's download skipped for its size limit, to be
    /// fetched anyway by that source's own ingest step on its next run.
    Record,
}

/// The `key` of a [`AllowScope::Record`] row: the source's id, then the
/// file's id as the source's download and its render both name it.
/// A source id never holds a `/`, so the first one splits the two.
pub fn record_key(source_id: &str, ref_id: &str) -> String {
    format!("{source_id}/{ref_id}")
}

/// The `(source id, file id)` a [`record_key`] names, or `None` for a
/// key that is not one: a part missing or empty.
pub fn parse_record_key(key: &str) -> Option<(&str, &str)> {
    let (source_id, ref_id) = key.split_once('/')?;
    (!source_id.is_empty() && !ref_id.is_empty()).then_some((source_id, ref_id))
}

impl AllowScope {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

/// Every table of the store, for its DDL and its schema hash.
pub const DDL: &[(&str, &str)] = &[allow::DDL[0], media::DDL[0]];

#[cfg(test)]
mod tests {
    use super::*;
    use strum::VariantArray;

    /// The scope is bound as text and read back through `parse`, so
    /// the two spellings have to be one.
    #[test]
    fn allow_scope_strum_and_serde_agree() {
        for scope in AllowScope::VARIANTS {
            let json = serde_json::to_string(scope).unwrap();
            assert_eq!(json, format!("\"{}\"", scope.as_str()));
            assert_eq!(AllowScope::parse(scope.as_str()), Some(*scope));
        }
        assert_eq!(AllowScope::parse("everything"), None);
    }

    #[test]
    fn a_record_key_splits_at_its_first_slash() {
        let key = record_key("slack-imbue", "F0/with/slashes");
        assert_eq!(
            parse_record_key(&key),
            Some(("slack-imbue", "F0/with/slashes"))
        );
        for bad in ["", "slack-imbue", "slack-imbue/", "/F0"] {
            assert_eq!(parse_record_key(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn both_tables_present() {
        assert_eq!(DDL[0].0, "remote_media_allow");
        assert_eq!(DDL[1].0, "remote_media");
        let (_, cols) = allow::COLUMNS[0];
        assert!(cols.contains(&"scope") && cols.contains(&"key"));
        let (_, cols) = media::COLUMNS[0];
        assert!(cols.contains(&"sha256"));
    }
}
