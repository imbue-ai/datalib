// A rendered document's images on remote hosts are blocked until asked
// for (issue #648), and a file over a source's size limit is not fetched
// until asked for. The store `system/remote_media.doltlite_db` holds
// two kinds of row: an allow row records a decision to load —
// one URL, everything in one document, everything on one host,
// everything from one source, or one file a source skipped — and a
// media row records a URL the server's retired proxy fetched into the
// folder beside it ([`Kept`]), which nothing writes any more. Each write
// is committed, so `dolt log` is the history of who was let in. One
// table per file.

pub mod allow {
    include!("allow.rs");
}

pub mod media {
    include!("media.rs");
}

/// What an allow row covers. Its `key` is the thing named: the URL,
/// the document's `document_uuid`, the host, the source's id, or for a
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

/// What a reference is loaded for: its URL, its host as a `host` row
/// names one (`datalib_remote_fetch::host_key`), and the document and the
/// source it is in, where the caller knows them.
#[derive(Debug, Clone, Copy)]
pub struct Loading<'a> {
    pub url: &'a str,
    pub host: &'a str,
    pub document: Option<&'a str>,
    pub source: Option<&'a str>,
}

/// The row that lets `what` load, widest first, so the answer names the
/// broadest reason; `None` where no row does. The one judge: the app
/// server's route asks it, and so does a download that owes what a person
/// let load.
pub fn covering<'a>(
    rows: &'a [allow::RemoteMediaAllowRow],
    what: &Loading<'_>,
) -> Option<&'a allow::RemoteMediaAllowRow> {
    let scoped = |scope: AllowScope, key: Option<&str>| {
        let key = key.filter(|k| !k.is_empty())?;
        rows.iter()
            .find(|r| AllowScope::parse(&r.scope) == Some(scope) && r.key == key)
    };
    scoped(AllowScope::Source, what.source)
        .or_else(|| scoped(AllowScope::Document, what.document))
        .or_else(|| scoped(AllowScope::Host, Some(what.host)))
        .or_else(|| scoped(AllowScope::Url, Some(what.url)))
}

/// The ids of the files `source_id` was asked to fetch despite its size
/// limit: its `record` rows.
pub fn files_asked_for(
    rows: &[allow::RemoteMediaAllowRow],
    source_id: &str,
) -> std::collections::HashSet<String> {
    rows.iter()
        .filter(|r| AllowScope::parse(&r.scope) == Some(AllowScope::Record))
        .filter_map(|r| parse_record_key(&r.key))
        .filter(|(source, _)| *source == source_id)
        .map(|(_, ref_id)| ref_id.to_string())
        .collect()
}

/// What the app server's remote-media proxy kept before a source's
/// download fetched remote media itself: each URL's media row, the bytes
/// at `dir/<sha256>`. A download takes a URL it owes from here rather
/// than from its host, which may no longer have it. Read only until a
/// later release deletes the folder and the table.
#[derive(Debug, Clone, Default)]
pub struct Kept {
    pub dir: std::path::PathBuf,
    pub by_url: std::collections::HashMap<String, media::RemoteMediaRow>,
}

impl Kept {
    /// Where the bytes kept for `url` are, and the type they were sent as.
    pub fn of(&self, url: &str) -> Option<(std::path::PathBuf, &str)> {
        let row = self.by_url.get(url)?;
        let name = &row.sha256;
        let plain = name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
        plain.then(|| (self.dir.join(name), row.content_type.as_str()))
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
