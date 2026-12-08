//! An agent-session render, a page of transcripts at a time. The
//! `transcripts` rows (one small row per session file) are read whole up
//! front; a page's `records` only when it renders, and only for the
//! transcripts this run renders, so what a run holds follows the page
//! and not the store (`docs/dev/data_architecture_parse_and_render.md`
//! §"Memory: a page at a time").

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{self, BlobBundle, BlobCas};
use datalib_etl::doltlite_raw::{self, DiffScanSpec};
use datalib_etl::pin::Pin;
use datalib_etl_chat_common::render::{ChatRenderer, RenderProfile};
use datalib_etl_chat_common::types::NormalizedChat;
use datalib_etl_chat_common::{ChatBlobs, RenderTarget};
use datalib_etl_render::inputs::{RawRange, RenderUnit, RenderUnits};
use datalib_etl_render::pages::{batches, PageSize};
use datalib_schema::data_nodes::DataNodeRow;
use serde_json::Value;
use sqlx::SqlitePool;

use crate::TRANSCRIPT_RENDER_UNITS_SQL;
use datalib_sql::{sql_id, Sql};

/// What a record's JSON comes to on average: 4.3 KB across a 2.2 GB
/// Claude Code store, with no session's average over four times that.
/// It turns a page's byte budget into a count of records, which the
/// index answers without reading one.
const RECORD_BYTES: u64 = 4 * 1024;

/// The two parts of reading a page that only its provider can tell apart:
/// the store's answer, and turning that answer into values.
#[derive(Debug, Default)]
pub struct ReadClock {
    load: Cell<Duration>,
    parse: Cell<Duration>,
}

impl ReadClock {
    /// Run `query`, adding its time to the time spent in the store.
    pub async fn load<T>(&self, query: impl Future<Output = T>) -> T {
        let started = Instant::now();
        let answer = query.await;
        self.load.set(self.load.get() + started.elapsed());
        answer
    }

    /// Run `parse`, adding its time to the time spent turning the
    /// store's rows into values.
    pub fn parse<T>(&self, parse: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let values = parse();
        self.parse.set(self.parse.get() + started.elapsed());
        values
    }
}

/// Where a page's time went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PageTimes {
    load: Duration,
    parse: Duration,
    /// All the page's time the other three do not account for.
    render: Duration,
    write: Duration,
}

impl PageTimes {
    fn split(wall: Duration, load: Duration, parse: Duration, write: Duration) -> Self {
        Self {
            load,
            parse,
            render: wall.saturating_sub(load + parse + write),
            write,
        }
    }

    fn add(&mut self, other: Self) {
        self.load += other.load;
        self.parse += other.parse;
        self.render += other.render;
        self.write += other.write;
    }

    fn sentence(&self) -> String {
        format!(
            "where the render's time went: {:.1}s loading records, {:.1}s parsing them, \
             {:.1}s rendering, {:.1}s writing",
            self.load.as_secs_f64(),
            self.parse.as_secs_f64(),
            self.render.as_secs_f64(),
            self.write.as_secs_f64(),
        )
    }
}

fn ms(d: Duration) -> u64 {
    d.as_millis() as u64
}

/// One agent-session source's part of a paged render: how its records
/// load and how a page of them becomes chats.
pub trait SessionRender {
    type Record;

    fn profile(&self) -> RenderProfile;

    /// What a chat's attachment refs are read through
    /// (`BlobBundle::load_many`), when the source keeps bytes.
    fn blob_projection(&self) -> Option<&'static str> {
        None
    }

    /// The diff scan's `render_unit_query`: which transcripts the
    /// changes since its `?1` touched.
    fn render_unit_query(&self) -> &'static str {
        TRANSCRIPT_RENDER_UNITS_SQL
    }

    /// The document id for a raw transcript id, with no row in hand.
    fn chat_uuid(&self, transcript_id: &str) -> String;

    /// The index on `records` that leads with `transcript_id`: the
    /// store's `records_transcript`, or its key's when the key leads
    /// with it.
    fn records_by_transcript(&self) -> &'static str;

    /// The records of the transcripts named in `ids`, a JSON array to
    /// bind as one value, with its parts timed on `clock`.
    fn load_records(
        &self,
        pool: &SqlitePool,
        ids: &str,
        clock: &ReadClock,
    ) -> impl Future<Output = Result<Vec<Self::Record>>>;

    /// The containers the chat of transcript `id` sits in, top first: its
    /// project, then for a sub-agent its session. `titles` as below.
    fn containers_of(
        &self,
        id: &str,
        meta: &Value,
        titles: &HashMap<String, String>,
    ) -> Vec<DataNodeRow>;

    /// One chat per transcript in `page`, from `records`. `titles` is
    /// every transcript's, for a subagent named after its parent.
    fn build_chats(
        &self,
        page: &[(String, Value)],
        records: &[Self::Record],
        titles: &HashMap<String, String>,
    ) -> Vec<NormalizedChat>;
}

/// What a paged render did. The processor stamps `new_head` once
/// every page's render units are declared.
#[derive(Debug, Default)]
pub struct PagedOutcome {
    pub rendered: usize,
    /// Transcripts left alone: nothing they read changed.
    pub skipped: usize,
    pub new_head: Option<String>,
    /// Every transcript's containers, each once ([`crate::containers`]),
    /// for the processor to emit.
    pub containers: Vec<DataNodeRow>,
}

/// Every transcript's title, by transcript id.
pub fn titles(transcripts: &[(String, Value)]) -> HashMap<String, String> {
    transcripts
        .iter()
        .filter_map(|(id, meta)| crate::str_of(meta, "title").map(|t| (id.clone(), t.to_string())))
        .collect()
}

/// Renders the transcripts in the store at `db_path` that this run has
/// to, a page at a time. `on_render_units` is called with each page's
/// render units before the next page is read; its first call names, with
/// no inputs, the ones whose transcript is gone, so their documents are
/// deleted.
pub fn render_paged<S: SessionRender>(
    source: &S,
    db_path: &Path,
    range: RawRange<'_>,
    size: PageSize,
    target: RenderTarget<'_>,
    on_render_units: &mut dyn FnMut(&[RenderUnit]) -> Result<()>,
) -> Result<PagedOutcome> {
    if !db_path.exists() {
        return Ok(PagedOutcome::default());
    }
    // Pinned at open; no commit means nothing committed to render.
    let Some(reader) = block_on(doltlite_raw::open_reader(db_path, range.pin))? else {
        return Ok(PagedOutcome::default());
    };
    let cas = match source.blob_projection() {
        Some(_) => block_on(blob_cas::open_cas_for_render(db_path)),
        None => Ok(None),
    };
    let rendered = cas.and_then(|cas| {
        let rendered = render_open(
            source,
            reader.pool(),
            cas.as_ref(),
            reader.pin(),
            range,
            size,
            target,
            on_render_units,
        );
        if let Some(cas) = cas {
            block_on(cas.close());
        }
        rendered
    });
    // Closed, not dropped, on the error path too: the next open of this
    // store is a second connection until this one is gone.
    block_on(reader.close());
    rendered
}

#[allow(clippy::too_many_arguments)]
fn render_open<S: SessionRender>(
    source: &S,
    pool: &SqlitePool,
    cas: Option<&BlobCas>,
    pin: &Pin,
    range: RawRange<'_>,
    size: PageSize,
    target: RenderTarget<'_>,
    on_render_units: &mut dyn FnMut(&[RenderUnit]) -> Result<()>,
) -> Result<PagedOutcome> {
    let (transcripts, scan) = block_on(async {
        let transcripts = doltlite_raw::load_payloads_with_id(pool, "transcripts").await?;
        let scan = doltlite_raw::scan_render_units(
            pool,
            range.cursor,
            pin,
            &DiffScanSpec {
                fanout_query: None,
                render_unit_query: source.render_unit_query(),
            },
        )
        .await?;
        anyhow::Ok((transcripts, scan))
    })?;

    let titles = titles(&transcripts);
    let documents: HashSet<String> = transcripts
        .iter()
        .map(|(id, _)| source.chat_uuid(id))
        .collect();
    let containers = crate::containers(
        transcripts
            .iter()
            .map(|(id, meta)| source.containers_of(id, meta, &titles)),
        &documents,
    );
    // No early return on an empty store: a run that deleted every
    // transcript still has to declare their render units empty so the
    // documents are deleted.
    let plan = plan(transcripts, range, scan.render.as_ref());
    on_render_units(&plan.gone)?;
    let counts = block_on(record_counts(
        pool,
        source.records_by_transcript(),
        &plan.render,
    ))?;

    let profile = source.profile();
    // Writing happens inside rendering, in the callback, so its time is
    // counted where it happens and taken out of the render's.
    let writing = Cell::new(Duration::ZERO);
    let on_doc_complete = target.on_doc_complete;
    let mut timed_doc = |doc| {
        let started = Instant::now();
        let written = on_doc_complete(doc);
        writing.set(writing.get() + started.elapsed());
        written
    };
    let mut renderer = ChatRenderer::new(
        &profile,
        target.source_id,
        target.blob_step,
        plan.render.len(),
        target.progress,
        &mut timed_doc,
    );
    let weights: Vec<u64> = plan
        .render
        .iter()
        .map(|(id, _)| counts.get(id).copied().unwrap_or(0))
        .collect();
    let no_blobs = BlobBundle::default();
    let projection_sql = source.blob_projection();
    let projection = move |_: &NormalizedChat| projection_sql.unwrap_or_default();
    let blobs = projection_sql.map(|_| ChatBlobs::new(pool, cas, &projection));
    let reading = ReadClock::default();
    let mut total = PageTimes::default();
    for (n, page) in pages(&weights, size).into_iter().enumerate() {
        let page = &plan.render[page];
        let ids: Vec<&str> = page.iter().map(|(id, _)| id.as_str()).collect();
        let ids = serde_json::to_string(&ids)?;
        let started = Instant::now();
        let (load_before, parse_before, write_before) =
            (reading.load.get(), reading.parse.get(), writing.get());
        let records = block_on(source.load_records(pool, &ids, &reading))?;
        let chats = source.build_chats(page, &records, &titles);
        let bundles = match &blobs {
            Some(blobs) => blobs.load(&chats.iter().collect::<Vec<_>>())?,
            None => HashMap::new(),
        };
        for chat in &chats {
            renderer.render_chat(chat, bundles.get(&chat.id).unwrap_or(&no_blobs))?;
        }
        let declaring = Instant::now();
        on_render_units(&renderer.take_render_units())?;
        writing.set(writing.get() + declaring.elapsed());
        let times = PageTimes::split(
            started.elapsed(),
            reading.load.get() - load_before,
            reading.parse.get() - parse_before,
            writing.get() - write_before,
        );
        tracing::debug!(
            page = n,
            transcripts = page.len(),
            records = records.len(),
            load_ms = ms(times.load),
            parse_ms = ms(times.parse),
            render_ms = ms(times.render),
            write_ms = ms(times.write),
            "a page of the render"
        );
        total.add(times);
    }
    tracing::info!(
        transcripts = plan.render.len(),
        load_ms = ms(total.load),
        parse_ms = ms(total.parse),
        render_ms = ms(total.render),
        write_ms = ms(total.write),
        "{}",
        total.sentence()
    );
    Ok(PagedOutcome {
        rendered: renderer.finish().docs_rendered,
        skipped: plan.skipped,
        new_head: scan.new_head,
        containers,
    })
}

/// The transcripts a run renders, and the render units it names empty first.
#[derive(Debug)]
struct Plan {
    render: Vec<(String, Value)>,
    /// The changed transcripts with no row left, as render units with no
    /// inputs.
    gone: RenderUnits,
    skipped: usize,
}

/// Cut `transcripts` down to the ones the provider's diff names in
/// `changed` and the ones the driver found stale, both by transcript id.
fn plan(
    transcripts: Vec<(String, Value)>,
    range: RawRange<'_>,
    changed: Option<&HashSet<String>>,
) -> Plan {
    let Some(wanted) = range.narrow(changed) else {
        return Plan {
            render: transcripts,
            gone: Vec::new(),
            skipped: 0,
        };
    };
    let total = transcripts.len();
    let render: Vec<(String, Value)> = transcripts
        .into_iter()
        .filter(|(id, _)| wanted.contains(id))
        .collect();
    let held: HashSet<&str> = render.iter().map(|(id, _)| id.as_str()).collect();
    let gone = wanted
        .iter()
        .filter(|id| !held.contains(id.as_str()))
        .cloned()
        .collect::<BTreeSet<String>>()
        .into_iter()
        .map(|key| RenderUnit {
            key,
            inputs: Vec::new(),
        })
        .collect();
    Plan {
        skipped: total - render.len(),
        render,
        gone,
    }
}

/// `weights` (records per transcript) cut into pages of at most
/// `size.bytes` worth of records and `size.render_units` transcripts. One
/// transcript over the budget is a page of its own.
fn pages(weights: &[u64], size: PageSize) -> Vec<Range<usize>> {
    let per_page = size.render_units.max(1);
    let mut out = Vec::new();
    for batch in batches(weights, (size.bytes / RECORD_BYTES).max(1)) {
        let mut start = batch.start;
        while start < batch.end {
            let end = (start + per_page).min(batch.end);
            out.push(start..end);
            start = end;
        }
    }
    out
}

/// How many records each of `transcripts` has, from `by_transcript`, an
/// index that leads with `transcript_id`: no record is read, and no
/// transcript but these is counted.
async fn record_counts(
    pool: &SqlitePool,
    by_transcript: &str,
    transcripts: &[(String, Value)],
) -> Result<HashMap<String, u64>> {
    let ids: Vec<&str> = transcripts.iter().map(|(id, _)| id.as_str()).collect();
    // Audited: the index is a source's `&'static str`; the ids are bound.
    let rows: Vec<(String, i64)> = Sql::dynamic(
        sql_id!("etl.agent_sessions_render.count_records_of_transcripts"),
        format!(
            "SELECT transcript_id, count(*) FROM records INDEXED BY {by_transcript} \
             WHERE transcript_id IN (SELECT value FROM json_each(?1)) \
             GROUP BY transcript_id"
        ),
    )
    .query_as()
    .bind(serde_json::to_string(&ids)?)
    .fetch_all(pool)
    .await
    .context("count each transcript's records")?;
    Ok(rows
        .into_iter()
        .map(|(id, n)| (id, n.max(0) as u64))
        .collect())
}

fn block_on<F: Future>(f: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_sql::{test_sql, test_sql_id, Sql};
    use serde_json::json;

    fn transcripts(ids: &[&str]) -> Vec<(String, Value)> {
        ids.iter()
            .map(|id| (id.to_string(), json!({ "title": id })))
            .collect()
    }

    fn ids(plan: &Plan) -> Vec<&str> {
        plan.render.iter().map(|(id, _)| id.as_str()).collect()
    }

    fn keys(render_units: &RenderUnits) -> Vec<&str> {
        render_units.iter().map(|b| b.key.as_str()).collect()
    }

    /// The narrowed run loads only the transcripts the diff or the
    /// driver named, and names the ones with no row left empty.
    #[test]
    fn a_narrowed_run_renders_only_what_changed() {
        let changed: HashSet<String> = ["b", "gone"].map(String::from).into();
        let stale: HashSet<String> = ["c", "deleted"].map(String::from).into();
        let range = RawRange {
            cursor: Some("abc"),
            pin: None,
            stale: Some(&stale),
        };
        let plan = plan(transcripts(&["a", "b", "c", "d"]), range, Some(&changed));
        assert_eq!(ids(&plan), ["b", "c"]);
        assert_eq!(plan.skipped, 2);
        assert_eq!(keys(&plan.gone), ["deleted", "gone"]);
        assert!(plan.gone.iter().all(|b| b.inputs.is_empty()));
    }

    /// Weighing a narrowed pass's pages counted the records of every
    /// transcript in the store, a pass where one transcript changed
    /// included. It counts the records of the transcripts it renders.
    #[tokio::test(flavor = "multi_thread")]
    async fn weighing_a_narrowed_pass_counts_only_the_transcripts_it_renders() {
        const RECORDS: i64 = 2_000;
        // Counting covers only connections opened after it starts.
        datalib_sql_work::budget::start_counting();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        test_sql!(
            "CREATE TABLE records (id TEXT PRIMARY KEY, payload TEXT, transcript_id TEXT NOT NULL)"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        Sql::dynamic(
            test_sql_id!(),
            datalib_etl_agent_sessions::RECORDS_BY_TRANSCRIPT,
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        test_sql!(
            "WITH RECURSIVE s(value) AS (SELECT 1 UNION ALL SELECT value + 1 FROM s WHERE value < ?1)
             INSERT INTO records (id, payload, transcript_id)
             SELECT t || '#' || value, '{}', t
               FROM s, (SELECT 'picard' AS t UNION ALL SELECT 'riker' UNION ALL SELECT 'data')"
        )
        .query()
        .bind(RECORDS)
        .execute(&pool)
        .await
        .unwrap();
        test_sql!(
            "INSERT INTO records (id, payload, transcript_id) VALUES \
             ('worf#1', '{}', 'worf'), ('worf#2', '{}', 'worf'), ('worf#3', '{}', 'worf')"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        let changed: HashSet<String> = ["worf".to_string()].into();
        let stale = HashSet::new();
        let range = RawRange {
            cursor: Some("abc"),
            pin: None,
            stale: Some(&stale),
        };
        let plan = plan(
            transcripts(&["picard", "riker", "data", "worf"]),
            range,
            Some(&changed),
        );
        assert_eq!(ids(&plan), ["worf"], "the pass is narrowed");

        let (counts, statements) = datalib_sql_work::Budget::rows_scanned(50)
            .check(
                "weighing the pages of a narrowed pass",
                record_counts(
                    &pool,
                    datalib_etl_agent_sessions::RECORDS_TRANSCRIPT,
                    &plan.render,
                ),
            )
            .await;

        assert_eq!(counts.unwrap(), [("worf".to_string(), 3)].into());
        let counted = statements.get("etl.agent_sessions_render.count_records_of_transcripts");
        assert_eq!(counted.map(|w| w.runs), Some(1), "{statements:?}");
    }

    #[test]
    fn a_run_that_cannot_narrow_renders_everything() {
        let plan = plan(transcripts(&["a", "b"]), RawRange::cold(), None);
        assert_eq!(ids(&plan), ["a", "b"]);
        assert_eq!(plan.skipped, 0);
        assert!(plan.gone.is_empty());
    }

    #[test]
    fn a_pages_time_is_split_with_the_render_as_what_is_left() {
        let s = Duration::from_secs;
        let times = PageTimes::split(s(10), s(5), s(1), s(2));
        assert_eq!(times.render, s(2));
        let mut total = PageTimes::default();
        total.add(times);
        total.add(times);
        assert_eq!(
            total.sentence(),
            "where the render's time went: 10.0s loading records, 2.0s parsing them, \
             4.0s rendering, 4.0s writing"
        );
        assert_eq!(
            PageTimes::split(s(1), s(5), s(0), s(0)).render,
            s(0),
            "a clock that runs ahead of the wall leaves nothing, not a panic"
        );
    }

    #[test]
    fn pages_hold_a_budget_of_records_and_a_count_of_transcripts() {
        let size = PageSize {
            render_units: 2,
            bytes: 10 * RECORD_BYTES,
        };
        assert_eq!(
            pages(&[4, 4, 4, 1, 1, 1, 1, 30, 0], size),
            vec![0..2, 2..4, 4..6, 6..7, 7..8, 8..9]
        );
        assert!(pages(&[], size).is_empty());
    }
}
