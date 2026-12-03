//! The images a change request's bodies load. One its forge holds (an
//! image uploaded to a description or a comment) is the source's own
//! file: an edge of `<source>_attachments`, fetched in the download as
//! the source's own account (`datalib_etl_web::remote_media::fetch_own`).
//! One on any other host is remote media, an edge of
//! `<source>_remote_media`, fetched once a person lets it load. Both are
//! keyed by the URL and owned by the change request, whose records are
//! listed whole each time it is stored.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl::remote_media::{self, Text};
use datalib_sql::Sql;
use futures::TryStreamExt;
use serde_json::Value;
use sqlx::{Sqlite, SqliteConnection, Transaction};

/// What a forge's bodies mean by a URL.
#[derive(Debug)]
pub struct Hosts {
    /// Whether the forge holds `url`: an upload to a body.
    pub own: fn(&str) -> bool,
    /// What a path from the root in the change request `owner` is under,
    /// where the forge reads one so (GitLab's `/uploads/…`).
    pub base: fn(&str) -> Option<String>,
}

impl Hosts {
    /// `owner`'s URLs, those the forge holds first.
    fn split(&self, owner: &str, records: &[Value]) -> (Vec<String>, Vec<String>) {
        let base = (self.base)(owner);
        let kind = base.as_deref().map_or(Text::Markdown, Text::MarkdownUnder);
        remote_media::urls_in_json(kind, records)
            .into_iter()
            .partition(|url| (self.own)(url))
    }

    /// The image `url` as `owner`'s render names it: the edge it is on.
    pub fn edge<'e>(&self, url: &str, own: &'e str, remote: &'e str) -> &'e str {
        if (self.own)(url) {
            own
        } else {
            remote
        }
    }
}

/// Lists what `records`, every record of the change request `owner` as
/// stored, load: the forge's uploads as `A`, the rest as `R`. An edge
/// they no longer name is deleted.
pub async fn list<A: CasEdgeRow, R: CasEdgeRow>(
    tx: &mut Transaction<'_, Sqlite>,
    hosts: &Hosts,
    owner: &str,
    records: &[Value],
) -> Result<()> {
    let (own, other) = hosts.split(owner, records);
    remote_media::list::<A>(tx, owner, &own, true).await?;
    remote_media::list::<R>(tx, owner, &other, true).await
}

/// For the rung that adds `A` and `R` to a store already holding change
/// requests: makes their tables, then lists what each change request's
/// records load. `records` answers `(owner, payload)`, the payload as
/// JSON text, every record of each change request.
pub async fn add_and_list<A: CasEdgeRow, R: CasEdgeRow>(
    conn: &mut SqliteConnection,
    hosts: &Hosts,
    records: Sql,
) -> Result<()> {
    remote_media::add_tables::<A>(conn).await?;
    remote_media::add_tables::<R>(conn).await?;
    let mut by_owner: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    {
        let mut rows = records
            .query_as::<(String, Option<String>)>()
            .fetch(&mut *conn);
        while let Some((owner, payload)) = rows.try_next().await? {
            let Some(payload) = payload else { continue };
            let record = serde_json::from_str(&payload)
                .with_context(|| format!("a record of {owner} is not JSON"))?;
            by_owner.entry(owner).or_default().push(record);
        }
    }
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    for (owner, records) in by_owner {
        list::<A, R>(&mut tx, hosts, &owner, &records).await?;
    }
    tx.commit().await?;
    Ok(())
}
