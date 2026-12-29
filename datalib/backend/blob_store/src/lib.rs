//! The blob store: the one part of a step's data that `datalib-http`
//! reads. Its shape is a contract between the step that writes it and
//! the server that hands its bytes out; README.md sets it out.

use std::borrow::Cow;
use std::path::Path;

use anyhow::{Context, Result};
use datalib_sql::{sql, sql_id, Sql};
use mail_parser::{MessageParser, PartKind};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};

pub use datalib_runtime::layout::BLOBS_DB;

/// The store's one table: bytes filed under their blake3, written once
/// and never changed — so no stamp either, since when a row arrived is
/// the date of the commit that brought it.
pub const CAS_OBJECTS_DDL: &str = "CREATE TABLE IF NOT EXISTS cas_objects (
    blake3            TEXT PRIMARY KEY,
    size_bytes        INTEGER NOT NULL,
    content_type      TEXT NULL,
    bytes             BLOB NOT NULL,
    CHECK (length(blake3) = 64)
)";

/// The store's keys: what a document names a file by, which is the edge
/// table its download keeps it under and the ref it gives it there, and
/// the bytes that key holds once they are held. A key not here is not
/// held yet; a document names it all the same, and the server answers
/// "not found" until its bytes land.
pub const REFS_DDL: &str = "CREATE TABLE IF NOT EXISTS refs (
    edge   TEXT NOT NULL,
    ref    TEXT NOT NULL,
    blake3 TEXT NOT NULL,
    PRIMARY KEY (edge, ref),
    CHECK (length(blake3) = 64)
)";

/// How many one-time passes over its rows the store has had, which is its
/// place on its ladder: 1 re-derived every row's type from its bytes, 2
/// renamed `byte_len` to `size_bytes`. Its owner runs them
/// (`datalib_etl::blob_cas`).
pub const SHAPE_VERSION: u32 = 2;

/// The shape this build writes the store in, which every reader requires.
pub fn shape() -> datalib_store_meta::Shape {
    datalib_store_meta::Shape {
        tables: datalib_store_meta::schema_hash([CAS_OBJECTS_DDL, REFS_DDL]),
        indexes: None,
        versions: datalib_store_meta::Versions {
            schema: SHAPE_VERSION,
            shared: 0,
        },
    }
}

/// Makes the store's two tables, on a connection inside the transaction
/// the caller holds.
pub async fn create_tables_in(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    Sql::ddl(sql_id!("blob_store.create_objects_table"), CAS_OBJECTS_DDL)
        .query()
        .execute(&mut *conn)
        .await
        .context("create cas_objects")?;
    Sql::ddl(sql_id!("blob_store.create_refs_table"), REFS_DDL)
        .query()
        .execute(&mut *conn)
        .await
        .context("create refs")?;
    Ok(())
}

/// Records [`shape`] in the store's `_datalib_meta`, inside the
/// transaction the caller holds.
pub async fn record_shape_in(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    datalib_store_meta::write_in(conn, datalib_store_meta::StoreKind::Blobs, &shape()).await?;
    Ok(())
}

/// A new store at this build's shape, its tables and their shape in one
/// transaction: what a step that keeps a blob store, and has no rows an
/// older build wrote, does on opening it.
pub async fn make(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("lock the blob store to make it")?;
    create_tables_in(&mut tx).await?;
    record_shape_in(&mut tx).await?;
    tx.commit().await.context("commit the blob store's tables")
}

/// How long a reader waits out a writer's commit. A commit writes bytes
/// already in memory, so it lasts as long as the disk write.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Where a page finds the bytes `blake3` in the blob store of `step`
/// (`<group>/<function>`).
pub fn address(step: &str, blake3: &str) -> String {
    format!("/data/{step}/blob/{blake3}")
}

/// Where a page finds the MIME part whose decoded bytes hash to `part`,
/// inside the message stored under `message` in the blob store of `step`.
pub fn part_address(step: &str, message: &str, part: &str) -> String {
    format!("{}/part/{part}", address(step, message))
}

/// Where a page finds the MIME part whose decoded bytes hash to `part`,
/// inside the message the key `(edge, ref)` holds in the blob store of
/// `step`, held or not.
pub fn ref_part_address(step: &str, edge: &str, r: &str, part: &str) -> String {
    format!("{}/part/{part}", ref_address(step, edge, r))
}

/// The end of the name of an edge that keys a third party's file by the
/// URL it is fetched from (`email_remote_media`). Loading one tells its
/// host who read the document, so a page holds it back until a person
/// lets the source's download fetch it (`ui/src/cards/blob_address.ts`).
pub const REMOTE_EDGE_SUFFIX: &str = "_remote_media";

/// Where a page finds what the key `(edge, ref)` holds in the blob store
/// of `step`, held or not. The ref is percent-encoded into one segment.
pub fn ref_address(step: &str, edge: &str, r: &str) -> String {
    format!("/data/{step}/ref/{edge}/{}", urlencoding::encode(r))
}

/// A key address read back: the step, the key, and the part named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyAddress {
    pub group: String,
    pub function: String,
    pub edge: String,
    pub r: String,
    pub part: Option<String>,
}

/// The key `address` names, when it is a key address exactly as
/// [`ref_address`] writes one, with an optional `/part/<hash>`; `None`
/// for anything else.
pub fn parse_ref_address(address: &str) -> Option<KeyAddress> {
    let rest = address.strip_prefix("/data/")?;
    let (key, part) = match rest.rsplit_once("/part/") {
        Some((key, part)) if is_hash(part) => (key, Some(part.to_string())),
        _ => (rest, None),
    };
    let [group, function, "ref", edge, encoded] = key.split('/').collect::<Vec<_>>()[..] else {
        return None;
    };
    let r = urlencoding::decode(encoded).ok()?.into_owned();
    let canonical = ref_address(&format!("{group}/{function}"), edge, &r);
    (is_edge(edge) && !r.is_empty() && canonical == format!("/data/{key}")).then(|| KeyAddress {
        group: group.to_string(),
        function: function.to_string(),
        edge: edge.to_string(),
        r,
        part,
    })
}

/// Whether `s` can name an edge table: lowercase letters, digits and `_`.
pub fn is_edge(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Whether `s` is a key the store could hold: a blake3 in lowercase hex.
pub fn is_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The store at `path`, read-only, once it records this build's
/// [`shape`]; one in any other shape is refused naming the step whose run
/// brings it up to date. Nothing to pin: a reader sees committed
/// transactions only, and a row never changes once there.
pub async fn open_reader(path: &Path) -> Result<SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(datalib_runtime::plain_sqlite::uri(path))
        .read_only(true)
        .busy_timeout(BUSY_TIMEOUT);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(opts)
        .await
        .with_context(|| format!("open blob store {}", path.display()))?;
    let step = datalib_store_meta::step_of(path);
    let checked = match datalib_store_meta::read(&pool).await {
        Ok(meta) => datalib_store_meta::require(path, step.as_deref(), meta.as_ref(), &shape()),
        Err(e) => Err(e),
    };
    if let Err(e) = checked {
        pool.close().await;
        return Err(e);
    }
    Ok(pool)
}

/// One row's bytes, and the type its writer stored with them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

pub async fn get(pool: &SqlitePool, blake3: &str) -> Result<Option<Stored>> {
    let row = sql!(
        "blob_store.read_blob",
        "SELECT content_type, bytes FROM cas_objects WHERE blake3 = ?"
    )
    .query()
    .bind(blake3)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("read blob {blake3}"))?;
    row.map(|r| {
        Ok(Stored {
            content_type: r.try_get("content_type")?,
            bytes: r.try_get("bytes")?,
        })
    })
    .transpose()
}

/// The bytes the key `(edge, ref)` holds, or `None` while it holds none.
pub async fn get_ref(pool: &SqlitePool, edge: &str, r: &str) -> Result<Option<Stored>> {
    let row = sql!(
        "blob_store.read_ref",
        "SELECT o.content_type, o.bytes FROM refs k JOIN cas_objects o ON o.blake3 = k.blake3
          WHERE k.edge = ? AND k.ref = ?"
    )
    .query()
    .bind(edge)
    .bind(r)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("read the key {edge}/{r}"))?;
    row.map(|r| {
        Ok(Stored {
            content_type: r.try_get("content_type")?,
            bytes: r.try_get("bytes")?,
        })
    })
    .transpose()
}

/// Which of `keys`, each an `(edge, ref)`, hold bytes in the store at
/// `path`, in one query; none when there is no store there.
pub async fn held_refs(path: &Path, keys: &[(&str, &str)]) -> Result<Vec<(String, String)>> {
    if keys.is_empty() || !path.is_file() {
        return Ok(Vec::new());
    }
    let pool = open_reader(path).await?;
    let held = sql!(
        "blob_store.list_held_refs",
        "SELECT k.edge, k.ref FROM json_each(?) AS asked
           JOIN refs AS k ON k.edge = asked.value->>0 AND k.ref = asked.value->>1
           JOIN cas_objects AS o ON o.blake3 = k.blake3"
    )
    .query_as::<(String, String)>()
    .bind(serde_json::to_string(keys)?)
    .fetch_all(&pool)
    .await
    .with_context(|| format!("read which keys {} holds", path.display()));
    pool.close().await;
    held
}

/// [`get_ref`] in the store at `path`, then the part `part` of what it
/// holds when one is named. `None` when there is no store there, the key
/// holds nothing yet, or the part is not in it.
pub async fn read_ref(
    path: &Path,
    edge: &str,
    r: &str,
    part: Option<&str>,
) -> Result<Option<Stored>> {
    if !path.is_file() {
        return Ok(None);
    }
    let pool = open_reader(path).await?;
    let got = get_ref(&pool, edge, r).await;
    pool.close().await;
    Ok(match part {
        None => got?,
        Some(part) => got?.and_then(|stored| part_of(&stored, part).ok()),
    })
}

/// One lookup in the store at `path`, opened and closed around it.
/// `None` when there is no store there, or it does not hold `blake3`.
pub async fn read(path: &Path, blake3: &str) -> Result<Option<Stored>> {
    if !path.is_file() {
        return Ok(None);
    }
    let pool = open_reader(path).await?;
    let got = get(&pool, blake3).await;
    pool.close().await;
    got
}

/// [`read`], then the part of that row whose decoded bytes hash to
/// `part`, when the row is a message. `None` when the store, the row or
/// the part is not there, or the row is not a message.
pub async fn read_part(path: &Path, message: &str, part: &str) -> Result<Option<Stored>> {
    Ok(read(path, message)
        .await?
        .and_then(|stored| part_of(&stored, part).ok()))
}

/// Why a stored row gave no part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoPart {
    /// The row is not a message: typed as something else, or untyped and
    /// with no headers. `content_type` is what it is typed as.
    NotAMessage { content_type: Option<String> },
    /// It is a message, and no part's decoded bytes hash to the one asked
    /// for.
    NoSuchPart,
}

/// The part of the message `stored` whose decoded bytes hash to `part`,
/// typed as the message says it is. Text comes out as UTF-8 whatever
/// charset it was sent in, and is typed so.
pub fn part_of(stored: &Stored, part: &str) -> Result<Stored, NoPart> {
    let not_a_message = || NoPart::NotAMessage {
        content_type: stored.content_type.clone(),
    };
    let msg = MessageParser::default()
        .parse(&stored.bytes)
        .ok_or_else(not_a_message)?;
    if !is_a_message(stored.content_type.as_deref(), !msg.headers().is_empty()) {
        return Err(not_a_message());
    }
    let found = msg.root().parts().find_map(|p| {
        let declared = p.content_type().map(|ct| match ct.subtype() {
            Some(sub) => format!("{}/{sub}", ct.ctype()),
            None => ct.ctype().to_string(),
        });
        let (bytes, content_type) = match p.kind() {
            PartKind::Binary | PartKind::InlineBinary | PartKind::Message(_) => {
                (p.decoded(), declared)
            }
            PartKind::Text => (text_bytes(p.text()?), Some(utf8(declared, "text/plain"))),
            PartKind::Html => (text_bytes(p.text()?), Some(utf8(declared, "text/html"))),
            PartKind::Multipart => return None,
        };
        (blake3::hash(&bytes).to_hex().as_str() == part).then(|| Stored {
            content_type,
            bytes: bytes.into_owned(),
        })
    });
    found.ok_or(NoPart::NoSuchPart)
}

fn text_bytes(text: Cow<'_, str>) -> Cow<'_, [u8]> {
    match text {
        Cow::Borrowed(s) => Cow::Borrowed(s.as_bytes()),
        Cow::Owned(s) => Cow::Owned(s.into_bytes()),
    }
}

fn utf8(declared: Option<String>, otherwise: &str) -> String {
    format!(
        "{}; charset=utf-8",
        declared.as_deref().unwrap_or(otherwise)
    )
}

/// A row stored as `message/rfc822`, or stored with no type and reading
/// as a message with headers. A row its writer typed as anything else is
/// not one, however leniently the parser would read it.
fn is_a_message(content_type: Option<&str>, has_headers: bool) -> bool {
    match content_type {
        Some(ct) => ct
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("message/rfc822"),
        None => has_headers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    async fn store_with(path: &Path, rows: &[(&str, Option<&str>, &[u8])]) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        make(&pool).await.unwrap();
        for (hash, ct, bytes) in rows {
            test_sql!("INSERT INTO cas_objects (blake3, size_bytes, content_type, bytes) VALUES (?, ?, ?, ?)").query()
            .bind(hash)
            .bind(bytes.len() as i64)
            .bind(ct)
            .bind(*bytes)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;
    }

    /// A row comes back with the type it was stored under; a hash the
    /// store lacks, or a step with no store at all, is `None` rather
    /// than an error, so the server can answer "not found".
    #[tokio::test]
    async fn reads_a_row_by_hash_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(BLOBS_DB);
        let hash = blake3::hash(b"tea").to_hex().to_string();
        store_with(&path, &[(&hash, Some("text/plain"), b"tea")]).await;

        assert_eq!(
            read(&path, &hash).await.unwrap(),
            Some(Stored {
                content_type: Some("text/plain".into()),
                bytes: b"tea".to_vec()
            })
        );
        let other = blake3::hash(b"earl grey").to_hex().to_string();
        assert_eq!(read(&path, &other).await.unwrap(), None);
        assert_eq!(
            read(&dir.path().join("absent.sqlite"), &hash)
                .await
                .unwrap(),
            None
        );
    }

    /// A store that records no shape, as a step that only made the tables
    /// leaves one, is refused with the step to run, not read as empty.
    #[tokio::test]
    async fn a_store_that_records_no_shape_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("pdfs/ingest");
        std::fs::create_dir_all(&tree).unwrap();
        let path = tree.join(BLOBS_DB);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        Sql::ddl(test_sql_id!(), CAS_OBJECTS_DDL)
            .query()
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let hash = blake3::hash(b"tea").to_hex().to_string();
        let refused = read(&path, &hash).await.unwrap_err();
        let other = datalib_store_meta::other_shape(&refused).expect("refused for its shape");
        assert_eq!(other.have, None);
        assert_eq!(other.step.as_deref(), Some("pdfs/ingest"));
    }

    /// A key answers the bytes it holds once they are held, and nothing
    /// before; the same bytes under two keys are one row.
    #[tokio::test]
    async fn a_key_holds_its_bytes_once_they_land() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(BLOBS_DB);
        let hash = blake3::hash(b"tea").to_hex().to_string();
        store_with(&path, &[(&hash, Some("text/plain"), b"tea")]).await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        let slot = "https://files.example/ws/9c/tea.txt";
        assert_eq!(
            read_ref(&path, "notion_attachments", slot, None)
                .await
                .unwrap(),
            None,
            "a key nothing has been stored under"
        );
        for (edge, r) in [("notion_attachments", slot), ("slack_attachments", "F0TEA")] {
            test_sql!("INSERT INTO refs (edge, ref, blake3) VALUES (?, ?, ?)")
                .query()
                .bind(edge)
                .bind(r)
                .bind(&hash)
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;

        let tea = Some(Stored {
            content_type: Some("text/plain".into()),
            bytes: b"tea".to_vec(),
        });
        assert_eq!(
            read_ref(&path, "notion_attachments", slot, None)
                .await
                .unwrap(),
            tea
        );
        assert_eq!(
            read_ref(&path, "slack_attachments", "F0TEA", None)
                .await
                .unwrap(),
            tea
        );
        assert_eq!(
            read_ref(&path, "slack_attachments", slot, None)
                .await
                .unwrap(),
            None
        );
        let mut held = held_refs(
            &path,
            &[
                ("slack_attachments", "F0TEA"),
                ("slack_attachments", slot),
                ("notion_attachments", slot),
            ],
        )
        .await
        .unwrap();
        held.sort();
        assert_eq!(
            held,
            [
                ("notion_attachments".to_string(), slot.to_string()),
                ("slack_attachments".to_string(), "F0TEA".to_string()),
            ],
            "the keys held, and not one held only under another edge"
        );
    }

    /// A key address reads back to the key it was written from, and
    /// nothing but that exact spelling does: a page sends what it found
    /// in a body, which its sender wrote.
    #[test]
    fn a_key_address_reads_back_only_as_written() {
        let slot = "https://f.example/a b.png";
        let address = ref_address("notion/ingest", "notion_attachments", slot);
        let key = KeyAddress {
            group: "notion".into(),
            function: "ingest".into(),
            edge: "notion_attachments".into(),
            r: slot.into(),
            part: None,
        };
        assert_eq!(parse_ref_address(&address), Some(key.clone()));
        let part = "ab".repeat(32);
        assert_eq!(
            parse_ref_address(&format!("{address}/part/{part}")),
            Some(KeyAddress {
                part: Some(part),
                ..key
            })
        );
        for other in [
            "/data/notion/ingest/ref/notion_attachments/https://f.example/a b.png",
            "/data/notion/ingest/ref/notion_attachments/F%30",
            "/data/notion/ingest/blob/notion_attachments/F0",
            "/data/notion/ingest/ref/Notion/F0",
            "/data/notion/ingest/ref/notion_attachments/",
            "/data/../ingest/ref/notion_attachments/F0/x",
            "data/notion/ingest/ref/notion_attachments/F0",
        ] {
            assert_eq!(parse_ref_address(other), None, "{other}");
        }
    }

    /// A ref is one segment of its address, whatever it holds.
    #[test]
    fn a_ref_address_names_the_edge_then_the_encoded_ref() {
        assert_eq!(
            ref_address(
                "notion/ingest",
                "notion_attachments",
                "https://f.example/a b.png"
            ),
            "/data/notion/ingest/ref/notion_attachments/https%3A%2F%2Ff.example%2Fa%20b.png"
        );
        assert!(is_edge("slack_attachments"));
        assert!(!is_edge("../system") && !is_edge("") && !is_edge("Slack"));
    }

    const EML: &[u8] = b"From: Geordi La Forge <geordi@enterprise.example>\r\n\
To: Data <data@enterprise.example>\r\n\
Subject: Warp core schematic\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\
\r\n\
--b\r\n\
Content-Type: text/html; charset=iso-8859-1\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
<p>Caf=E9</p>\r\n\
--b\r\n\
Content-Type: image/png\r\n\
Content-Disposition: attachment; filename=\"core.png\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--b--\r\n";

    fn message(content_type: Option<&str>, bytes: &[u8]) -> Stored {
        Stored {
            content_type: content_type.map(str::to_string),
            bytes: bytes.to_vec(),
        }
    }

    /// A part is found by the hash of its decoded bytes, not of the
    /// base64 or quoted-printable the message carries, and text comes out
    /// as UTF-8, typed so.
    #[test]
    fn a_part_comes_out_of_a_message_by_its_decoded_hash() {
        let eml = message(Some("message/rfc822"), EML);
        let png = b"\x89PNG\r\n\x1a\n";
        let image = part_of(&eml, &blake3::hash(png).to_hex()).expect("the image part");
        assert_eq!(image, message(Some("image/png"), png));

        let html = "<p>Caf\u{e9}</p>".as_bytes();
        let text = part_of(&eml, &blake3::hash(html).to_hex()).expect("the html part");
        assert_eq!(text, message(Some("text/html; charset=utf-8"), html));

        assert_eq!(
            part_of(&eml, &blake3::hash(b"never").to_hex()),
            Err(NoPart::NoSuchPart)
        );
    }

    /// A part is found inside the message a key holds, as a document
    /// links an email's attachment; a key that holds nothing has no part.
    #[tokio::test]
    async fn a_part_is_read_inside_the_message_its_key_holds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(BLOBS_DB);
        let hash = blake3::hash(EML).to_hex().to_string();
        store_with(&path, &[(&hash, Some("message/rfc822"), EML)]).await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        test_sql!("INSERT INTO refs (edge, ref, blake3) VALUES ('email_blobs', 'M1', ?)")
            .query()
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let png = b"\x89PNG\r\n\x1a\n";
        let part = blake3::hash(png).to_hex().to_string();
        assert_eq!(
            read_ref(&path, "email_blobs", "M1", Some(&part))
                .await
                .unwrap(),
            Some(message(Some("image/png"), png))
        );
        let never = blake3::hash(b"never").to_hex().to_string();
        assert_eq!(
            read_ref(&path, "email_blobs", "M1", Some(&never))
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            read_ref(&path, "email_blobs", "M2", Some(&part))
                .await
                .unwrap(),
            None
        );
    }

    /// Base64 without its final `=` still decodes to every byte; mail-parser
    /// 0.11 dropped the last unpadded group, so the part's hash, and the
    /// address a render wrote for it, missed its tail.
    #[test]
    fn an_unpadded_base64_part_keeps_its_last_bytes() {
        const UNPADDED: &[u8] = b"From: Data <data@enterprise.example>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\
\r\n\
--b\r\n\
Content-Type: text/plain\r\n\
\r\n\
Attached.\r\n\
--b\r\n\
Content-Type: application/octet-stream\r\n\
Content-Disposition: attachment; filename=\"order.bin\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
VGVhLCBFYXJsIEdyZXksIGhvdA\r\n\
--b--\r\n";
        let order = b"Tea, Earl Grey, hot";
        let part = part_of(
            &message(Some("message/rfc822"), UNPADDED),
            &blake3::hash(order).to_hex(),
        );
        assert_eq!(part, Ok(message(Some("application/octet-stream"), order)));
    }

    /// A link to an email attached to an email found nothing to serve.
    #[test]
    fn an_attached_email_is_a_part_of_its_message() {
        let inner = "From: Data <data@enterprise.ufp>\r\n\r\nAll nominal.\r\n";
        let eml = format!(
            "From: Picard <picard@enterprise.ufp>\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n\
             --b\r\nContent-Type: message/rfc822\r\n\r\n{inner}\r\n--b--\r\n"
        );
        let stored = message(Some("message/rfc822"), eml.as_bytes());
        let parsed = MessageParser::default().parse(&stored.bytes).unwrap();
        let attached = parsed
            .root()
            .parts()
            .find(|p| p.is_message())
            .unwrap()
            .decoded()
            .into_owned();
        let part = blake3::hash(&attached).to_hex().to_string();
        let got = part_of(&stored, &part).unwrap();
        assert_eq!(got.content_type.as_deref(), Some("message/rfc822"));
        assert_eq!(got.bytes, attached);
    }

    /// Only a row that is a message is taken apart: one stored as
    /// `message/rfc822`, or with no type and headers. A row typed as
    /// anything else is not, though it holds the same bytes.
    #[test]
    fn only_a_message_is_taken_apart() {
        let png = blake3::hash(b"\x89PNG\r\n\x1a\n").to_hex().to_string();
        assert!(part_of(&message(None, EML), &png).is_ok());
        assert!(part_of(&message(Some("Message/RFC822; x=y"), EML), &png).is_ok());
        for typed in ["text/plain; charset=utf-8", "application/pdf"] {
            assert_eq!(
                part_of(&message(Some(typed), EML), &png),
                Err(NoPart::NotAMessage {
                    content_type: Some(typed.to_string())
                })
            );
        }
    }

    #[test]
    fn a_part_address_follows_its_messages() {
        assert_eq!(
            part_address("gmail/ingest", "ab", "cd"),
            "/data/gmail/ingest/blob/ab/part/cd"
        );
    }

    #[test]
    fn a_hash_is_64_lowercase_hex_digits() {
        let hash = blake3::hash(b"tea").to_hex().to_string();
        assert!(is_hash(&hash));
        assert!(!is_hash(&hash.to_uppercase()));
        assert!(!is_hash(&hash[1..]));
        assert!(!is_hash(&format!("../{}", &hash[3..])));
    }

    #[test]
    fn an_address_names_the_step_then_the_hash() {
        assert_eq!(address("gmail/ingest", "ab"), "/data/gmail/ingest/blob/ab");
    }
}
