//! Turn a Garmin raw store into its documents: the overview with the
//! weight plot, a page per family of daily metrics, the daily log, one
//! page per activity, and the account's records and badges. Every one
//! is in the render unit keyed by the overview's uuid, since each run reads
//! the store whole and emits them all.

use std::collections::HashMap;
use std::fmt::Write as _;

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_render::blocks::{
    bullets, facts, heading, note, strong, text as plain, Block, Inline,
};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::parts;
use datalib_etl_render::section::{Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_etl_timeseries_render::text::{iso, short_ts, stamp};
use datalib_id::{composite_key, entity_id_str, IdNamespace, Identity};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;

use super::activities;
use super::daily::{self, Days, Family};
use super::parse::{Activity, ParsedGarmin};
use super::records;
use super::stamps::day_start_iso;
use super::time_series;
use super::RENDER_VERSION;
use datalib_etl_timeseries_render::time_series::time_series_chart;

const ID_NAMESPACE: IdNamespace = IdNamespace::Garmin;
const KIND_PAGE: &str = "weight";
const KIND_DEVICE: &str = "device";
const KIND_METRIC_PAGE: &str = "metric_page";
const KIND_DAILY_LOG: &str = "daily_log";
const KIND_DAY: &str = "day";
const KIND_ACTIVITY: &str = "activity";
const KIND_LISTINGS: &str = "listings";
const KIND_ITEM: &str = "item";
const KIND_PART: &str = "part";

/// The page's `document_uuid`: one page per source and no Garmin-side
/// object behind it, so its key is the source id. No stamp: the page's
/// `created_at` is its first weigh-in, not the page's own.
pub fn document_uuid(source_id: &str) -> String {
    entity_id_str(ID_NAMESPACE, source_id, None, KIND_PAGE, source_id, None)
}

/// A device's row, keyed on the id Garmin issues it. No stamp: the
/// row's `created_at` is its last sync, which moves.
pub fn device_uuid(source_id: &str, device_id: &str) -> String {
    entity_id_str(ID_NAMESPACE, source_id, None, KIND_DEVICE, device_id, None)
}

pub fn metric_page_uuid(source_id: &str, family: Family) -> String {
    entity_id_str(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_METRIC_PAGE,
        family.slug(),
        None,
    )
}

pub fn daily_log_uuid(source_id: &str) -> String {
    entity_id_str(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_DAILY_LOG,
        source_id,
        None,
    )
}

/// A day's row, keyed on its calendar date. No stamp: the offset its
/// `created_at` needs can arrive after the day does.
pub fn day_uuid(source_id: &str, date: &str) -> String {
    entity_id_str(ID_NAMESPACE, source_id, None, KIND_DAY, date, None)
}

/// An activity's page, keyed on Garmin's `activityId` and stamped with
/// its start.
pub fn activity_uuid(source_id: &str, activity_id: &str, start_ms: Option<i64>) -> String {
    entity_id_str(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_ACTIVITY,
        activity_id,
        start_ms,
    )
}

pub fn listings_uuid(source_id: &str) -> String {
    entity_id_str(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_LISTINGS,
        source_id,
        None,
    )
}

/// A listing row, keyed on its `garmin_items` id (`<kind>#<id>`).
pub fn item_uuid(source_id: &str, item_id: &str) -> String {
    entity_id_str(ID_NAMESPACE, source_id, None, KIND_ITEM, item_id, None)
}

/// A part of a page Datalib composes, the opening or a group: `page`
/// is the page's upstream kind and key, `part` what the part is. No
/// stamp: a part has no time of its own.
pub fn part_id(source_id: &str, page: (&str, &str), part: &str) -> Identity {
    Identity::mint(
        ID_NAMESPACE,
        source_id,
        None,
        KIND_PART,
        composite_key(&[page.0, page.1, part]),
        None,
    )
}

/// How many of the newest weigh-ins the table shows. The plot has all
/// of them; the table is for reading the recent ones off.
const TABLE_ROWS: usize = 30;

#[derive(Debug, Default, Clone)]
pub struct RenderSummary {
    pub weigh_ins: usize,
    pub devices: usize,
    pub plots: usize,
    pub metric_pages: usize,
    pub days: usize,
    pub activities: usize,
    pub items: usize,
}

/// Where documents go, and the one render unit they all go in.
struct Out<'a> {
    source_id: &'a str,
    render_unit: String,
    on_doc: &'a mut dyn FnMut(RenderedDocument) -> Result<()>,
}

impl Out<'_> {
    fn emit(
        &mut self,
        kind: Kind,
        m_uuid: &str,
        (front, pieces): (Front, Pieces),
        build_rows: impl FnOnce(&mut Vec<ProblemRow>) -> Vec<DatalibNode>,
    ) -> Result<()> {
        let mut problems: Vec<ProblemRow> = Vec::new();
        let mut rows = build_rows(&mut problems);
        for (node, words) in &pieces.composed {
            rows.extend(
                DatalibNode::builder()
                    .node(node)
                    .provider(Provider::Garmin)
                    .source_label("Garmin")
                    .words(words.clone())
                    .document_uuid(Some(m_uuid.to_string()))
                    .build_or_record(self.source_id, m_uuid, RENDER_VERSION, &mut problems),
            );
        }
        place(self.source_id, kind, m_uuid, &pieces.held, &mut rows);
        let sections = pieces.sections;
        (self.on_doc)(RenderedDocument {
            heading: None,
            text_hash_blake3: None,
            document_uuid: m_uuid.to_string(),
            source_id: self.source_id.to_string(),
            // Not the raw HEAD: it moves on every ingest, and a row whose
            // content did not change may carry nothing per-run.
            render_unit_key: Some(self.render_unit.clone()),
            render_version: RENDER_VERSION,
            rows,
            sections,
            front,
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            images: Vec::new(),
            problems,
        })
        .with_context(|| format!("on_doc_complete {m_uuid}"))
    }
}

/// Puts the document's own row at the top of the source, a record a
/// group holds (a device, a listing) under the group, and every other
/// row it holds (a day, an opening, a group) under the document's row.
fn place(
    source_id: &str,
    kind: Kind,
    m_uuid: &str,
    held: &HashMap<String, Lineage>,
    rows: &mut [DatalibNode],
) {
    let Some(doc) = rows.iter_mut().find(|r| r.uuid == m_uuid) else {
        return;
    };
    debug_assert_eq!(doc.kind, kind, "a document's node is its own row's kind");
    let mut node = DataNodeRow::new(m_uuid, source_id, kind).named(doc.name.clone());
    if let (Some(kind), Some(id)) = (&doc.upstream_entity_kind, &doc.upstream_id) {
        node = node.upstream(kind.clone(), id.clone(), doc.upstream_account.clone());
    }
    doc.set_node(&node);
    let inside = Lineage::top().below(&node);
    for row in rows.iter_mut().filter(|r| r.uuid != m_uuid) {
        let at = held.get(&row.uuid).unwrap_or(&inside);
        row.parent_uuid = at.parent_uuid.clone();
        row.place_uuid = at.place_uuid.clone();
    }
}

/// A document's pieces, each one node's body: the document's own when
/// it is the only piece, else an opening, the groups Datalib composes,
/// and the records (a device, a day, a listing) they hold.
struct Pieces {
    source_id: String,
    /// The page's upstream kind and key, which its parts' ids name.
    page: (&'static str, String),
    inside: Lineage,
    sections: Vec<Section>,
    /// The nodes Datalib composes, with their search words.
    composed: Vec<(DataNodeRow, String)>,
    /// Where a record a group holds goes.
    held: HashMap<String, Lineage>,
}

impl Pieces {
    fn new(source_id: &str, kind: Kind, m_uuid: &str, page: (&'static str, &str)) -> Self {
        Pieces {
            source_id: source_id.to_string(),
            page: (page.0, page.1.to_string()),
            inside: Lineage::top().below(&DataNodeRow::new(m_uuid, source_id, kind)),
            sections: Vec::new(),
            composed: Vec::new(),
            held: HashMap::new(),
        }
    }

    /// A document that is one piece, the body of its own node.
    fn whole(m_uuid: &str, says: Vec<Block>) -> Self {
        Pieces {
            source_id: String::new(),
            page: ("", String::new()),
            inside: Lineage::top(),
            sections: vec![Section::says(Some(m_uuid), says)],
            composed: Vec::new(),
            held: HashMap::new(),
        }
    }

    fn id(&self, part: &str) -> Identity {
        part_id(&self.source_id, (self.page.0, &self.page.1), part)
    }

    fn opening(&mut self, says: Vec<Block>) {
        let node = parts::opening(self.id("opening"), &self.source_id, &self.inside);
        self.compose(node, says);
    }

    /// A group called `name` whose body is `says`; where what it holds goes.
    fn group(&mut self, key: &str, name: &str, sort_key: &str, says: Vec<Block>) -> Lineage {
        let node = parts::named(self.id(key), &self.source_id, &self.inside, name, sort_key);
        let at = self.inside.below(&node);
        self.compose(node, says);
        at
    }

    fn compose(&mut self, node: DataNodeRow, says: Vec<Block>) {
        let words = datalib_etl_render::blocks::row_words(&says);
        self.sections.push(Section::says(Some(&node.uuid), says));
        self.composed.push((node, words));
    }

    /// A record of the source's own, boxed; `at` is the group holding it.
    fn record(&mut self, uuid: &str, at: Option<&Lineage>, says: Vec<Block>) {
        if let Some(at) = at {
            self.held.insert(uuid.to_string(), at.clone());
        }
        self.sections.push(part(uuid, says));
    }
}

/// Front matter, and the text every document opens with: its title.
fn head(m_uuid: &str, title: &str, created_at: Option<&str>) -> (Front, Block) {
    let front = Front::new()
        .plain("document_uuid", m_uuid)
        .plain("provider", Provider::Garmin)
        .name("name", title)
        .text_if("created_at", created_at);
    let title = Title {
        suffix: None,
        text: title,
        document_uuid: Some(m_uuid),
        source_url: None,
    };
    (front, title.block())
}

/// A part of a page that has a node of its own.
fn part(uuid: &str, says: Vec<Block>) -> Section {
    Section::in_box(uuid, format!("msg msg--garmin {PAGE_PART}"), says)
}

/// The raw store's HEAD moves on every ingest (the bookkeeping stamps
/// alone see to that), so the page is rendered on every run the ingest
/// ran; an unchanged page writes identical rows, which the render store
/// records as no change.
pub fn render_all(
    parsed: &ParsedGarmin,
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    let families: Vec<Family> = Family::ALL
        .into_iter()
        .filter(|f| daily::has_any(&parsed.days, *f))
        .collect();
    let docs = 2 + families.len() + 1 + parsed.activities.len() + 1;
    progress.set_length(Some(docs as u64));

    let mut summary = RenderSummary {
        weigh_ins: parsed.weigh_ins.len(),
        devices: parsed.devices.len(),
        ..Default::default()
    };
    if !parsed.weigh_ins.is_empty() {
        summary.plots = 1;
    }
    progress.inc(1);

    let m_uuid = document_uuid(source_id);
    let mut out = Out {
        source_id,
        render_unit: m_uuid.clone(),
        on_doc: on_doc_complete,
    };
    let doc = render_markdown(parsed, source_id, &m_uuid);
    out.emit(crate::kinds::GARMIN_WEIGHT, &m_uuid, doc, |problems| {
        build_datalib_nodes(parsed, source_id, &m_uuid, problems)
    })?;
    progress.inc(1);

    let who = who(parsed, source_id);
    for family in families {
        if render_family(&mut out, parsed, &who, family)? {
            summary.plots += 1;
        }
        summary.metric_pages += 1;
        progress.inc(1);
    }
    summary.days = render_daily_log(&mut out, parsed, &who)?;
    progress.inc(1);
    let device_names: HashMap<&str, &str> = parsed
        .devices
        .iter()
        .map(|d| (d.id.as_str(), d.name.as_str()))
        .collect();
    for a in &parsed.activities {
        render_activity(&mut out, parsed, a, &device_names)?;
        summary.activities += 1;
        progress.inc(1);
    }
    summary.items = render_listings(&mut out, parsed, &who)?;
    progress.inc(1);
    if parsed.head.is_none() {
        tracing::warn!(
            event = "garmin_render_no_head",
            source = source_id,
            "dolt_log() returned no HEAD; the render cursor stays put and the next run re-renders"
        );
    }
    Ok(summary)
}

/// The account holder's name, else the source's id: what every title
/// after a dash says.
fn who(parsed: &ParsedGarmin, source_id: &str) -> String {
    parsed
        .full_name
        .as_deref()
        .or(parsed.display_name.as_deref())
        .unwrap_or(source_id)
        .to_string()
}

fn day_iso(days: &Days, date: &str) -> Option<String> {
    day_start_iso(date, days.get(date)?.offset_secs?)
}

/// One family's page and its charts; `true` when it has one.
fn render_family(
    out: &mut Out<'_>,
    parsed: &ParsedGarmin,
    who: &str,
    family: Family,
) -> Result<bool> {
    let source_id = out.source_id;
    let days = &parsed.days;
    let with_data: Vec<&String> = days
        .iter()
        .filter(|(_, d)| daily::family_line(family, d).is_some())
        .map(|(date, _)| date)
        .collect();
    let (Some(first), Some(last)) = (with_data.first(), with_data.last()) else {
        return Ok(false);
    };
    let latest = daily::family_line(family, &days[*last]).unwrap_or_default();
    let title = format!("{} — {who}", family.title());
    let m_uuid = metric_page_uuid(source_id, family);
    let created_at = day_iso(days, first);
    let modified_at = day_iso(days, last);

    let charts = time_series::family_charts(source_id, family, days);
    let (front, title_line) = head(&m_uuid, &title, created_at.as_deref());
    let on = Inline::Strong(vec![Inline::Time(last.to_string()), plain(":")]);
    let mut body = vec![
        title_line,
        Block::Para(vec![on, plain(format!(" {latest}"))]),
    ];
    body.extend(charts.iter().map(|ids| time_series_chart(ids)));
    let shown = daily::TABLE_DAYS.min(with_data.len());
    body.push(heading(3, format!("Latest {shown} days")));
    body.push(daily::family_table(family, days));

    let text = format!(
        "{title}\n{last}: {latest}\n{} days since {first}",
        with_data.len()
    );
    out.emit(
        crate::kinds::GARMIN_METRICS,
        &m_uuid,
        (front, Pieces::whole(&m_uuid, body)),
        |problems| {
            DatalibNode::builder()
                .uuid(m_uuid.clone())
                .provider(Provider::Garmin)
                .kind(crate::kinds::GARMIN_METRICS)
                .source_label("Garmin")
                .is_document(true)
                .item_count(Some(with_data.len() as i64))
                .created_at(created_at.clone())
                .modified_at(modified_at.clone())
                .author(parsed.full_name.clone())
                .name(Some(title.clone()))
                .words(text)
                .document_uuid(Some(m_uuid.clone()))
                .upstream_id(Some(family.slug().to_string()))
                .upstream_entity_kind(Some(KIND_METRIC_PAGE.to_string()))
                .build_or_record(source_id, &m_uuid, RENDER_VERSION, problems)
                .into_iter()
                .collect()
        },
    )?;
    Ok(!charts.is_empty())
}

/// One section and one node per day with any value, newest first.
/// Returns how many days.
fn render_daily_log(out: &mut Out<'_>, parsed: &ParsedGarmin, who: &str) -> Result<usize> {
    let source_id = out.source_id;
    let days = &parsed.days;
    let title = format!("Daily log — {who}");
    let m_uuid = daily_log_uuid(source_id);
    let first = days.keys().next().cloned();
    let last = days.keys().next_back().cloned();
    let (front, title_line) = head(
        &m_uuid,
        &title,
        first.as_deref().and_then(|d| day_iso(days, d)).as_deref(),
    );
    let mut top = vec![title_line];
    top.extend(
        days.is_empty()
            .then(|| note("(no per-day metrics mirrored yet)")),
    );
    let mut pieces = Pieces::new(
        source_id,
        crate::kinds::GARMIN_DAILY_LOG,
        &m_uuid,
        (KIND_DAILY_LOG, source_id),
    );
    pieces.opening(top);
    let mut lines: Vec<(&String, Vec<(Family, String)>)> = Vec::new();
    for (date, day) in days.iter().rev() {
        let by_family: Vec<(Family, String)> = Family::ALL
            .into_iter()
            .filter_map(|f| daily::family_line(f, day).map(|l| (f, l)))
            .collect();
        let uuid = day_uuid(source_id, date);
        let each = by_family.iter().map(|(family, line)| {
            let title = strong(format!("{}:", family.title()));
            vec![title, plain(format!(" {line}"))]
        });
        let day = Block::Heading(3, vec![Inline::Time(date.clone())]);
        pieces.record(&uuid, None, vec![day, bullets(each.collect())]);
        lines.push((date, by_family));
    }
    let count = lines.len();
    let doc = (front, pieces);
    out.emit(crate::kinds::GARMIN_DAILY_LOG, &m_uuid, doc, |problems| {
        let mut rows: Vec<DatalibNode> = DatalibNode::builder()
            .uuid(m_uuid.clone())
            .provider(Provider::Garmin)
            .kind(crate::kinds::GARMIN_DAILY_LOG)
            .source_label("Garmin")
            .is_document(true)
            .item_count(Some(count as i64))
            .created_at(first.as_deref().and_then(|d| day_iso(days, d)))
            .modified_at(last.as_deref().and_then(|d| day_iso(days, d)))
            .author(parsed.full_name.clone())
            .name(Some(title.clone()))
            .words(format!("{title}\n{count} days"))
            .document_uuid(Some(m_uuid.clone()))
            .upstream_id(Some(source_id.to_string()))
            .upstream_entity_kind(Some(KIND_DAILY_LOG.to_string()))
            .build_or_record(source_id, &m_uuid, RENDER_VERSION, problems)
            .into_iter()
            .collect();
        for (idx, (date, by_family)) in lines.iter().enumerate() {
            let mut text: Vec<&str> = Vec::new();
            let lead = daily::headline(&days[*date]);
            text.extend(lead.as_deref());
            text.extend(by_family.iter().map(|(_, l)| l.as_str()));
            rows.extend(
                DatalibNode::builder()
                    .uuid(day_uuid(source_id, date))
                    .provider(Provider::Garmin)
                    .kind(crate::kinds::GARMIN_DAY)
                    .source_label("Garmin")
                    .created_at(day_iso(days, date))
                    .author(parsed.full_name.clone())
                    .message_index(Some(idx as i64))
                    .words(format!("{date}\n{}", text.join("\n")))
                    .upstream_id(Some((*date).clone()))
                    .upstream_entity_kind(Some(KIND_DAY.to_string()))
                    .document_uuid(Some(m_uuid.clone()))
                    .build_or_record(source_id, &m_uuid, RENDER_VERSION, problems),
            );
        }
        rows
    })?;
    Ok(count)
}

fn render_activity(
    out: &mut Out<'_>,
    parsed: &ParsedGarmin,
    a: &Activity,
    device_names: &HashMap<&str, &str>,
) -> Result<()> {
    let source_id = out.source_id;
    let m_uuid = activity_uuid(source_id, &a.id, a.start_gmt_ms());
    let name = a.name();
    let created_at = a.start_iso();
    let device = a
        .device_id()
        .and_then(|id| device_names.get(id.as_str()).map(|n| n.to_string()));
    let (front, title_line) = head(&m_uuid, &name, created_at.as_deref());
    let mut body = vec![title_line];
    if a.fit_blake3.is_some() {
        let ids = time_series::activity_chart(source_id, &a.id);
        body.push(time_series_chart(&ids));
    }
    body.push(activities::body(a, device.as_deref()));
    out.emit(
        crate::kinds::GARMIN_ACTIVITY,
        &m_uuid,
        (front, Pieces::whole(&m_uuid, body)),
        |problems| {
            DatalibNode::builder()
                .uuid(m_uuid.clone())
                .provider(Provider::Garmin)
                .kind(crate::kinds::GARMIN_ACTIVITY)
                .source_label("Garmin")
                .is_document(true)
                .item_count(Some(1))
                .created_at(created_at.clone())
                .author(parsed.full_name.clone())
                .name(Some(name.clone()))
                .words(activities::row_text(a))
                .document_uuid(Some(m_uuid.clone()))
                .upstream_id(Some(a.id.clone()))
                .upstream_entity_kind(Some(KIND_ACTIVITY.to_string()))
                .build_or_record(source_id, &m_uuid, RENDER_VERSION, problems)
                .into_iter()
                .collect()
        },
    )
}

/// Personal records, badges, gear, workouts and goals on one page, a
/// section and a row each. Returns how many.
fn render_listings(out: &mut Out<'_>, parsed: &ParsedGarmin, who: &str) -> Result<usize> {
    let source_id = out.source_id;
    let title = format!("Records and badges — {who}");
    let m_uuid = listings_uuid(source_id);
    let names: HashMap<&str, String> = parsed
        .activities
        .iter()
        .map(|a| (a.id.as_str(), a.name()))
        .collect();
    let activity_name = |id: &str| names.get(id).cloned();
    let (front, title_line) = head(&m_uuid, &title, None);
    let mut opening = vec![title_line];
    if parsed.items.is_empty() {
        opening.push(note(
            "(no records, badges, gear, workouts or goals mirrored yet)",
        ));
    }
    let mut pieces = Pieces::new(
        source_id,
        crate::kinds::GARMIN_RECORDS,
        &m_uuid,
        (KIND_LISTINGS, source_id),
    );
    pieces.opening(opening);
    let mut lines = Vec::new();
    for (i, (kind, listing, row_kind)) in records::KINDS.iter().enumerate() {
        let items: Vec<_> = parsed.items.iter().filter(|i| i.kind == *kind).collect();
        if items.is_empty() {
            continue;
        }
        let sort_key = format!("{} {kind}", i + 1);
        let at = pieces.group(kind, listing, &sort_key, vec![heading(2, *listing)]);
        for item in items {
            let (name, said) = item.line(activity_name);
            let uuid = item_uuid(source_id, &item.id);
            let mut line = vec![strong(&name)];
            line.extend((!said.is_empty()).then(|| plain(format!(" · {said}"))));
            pieces.record(&uuid, Some(&at), vec![Block::Para(line)]);
            lines.push((item, *row_kind, name, said));
        }
    }
    let count = lines.len();
    let doc = (front, pieces);
    out.emit(crate::kinds::GARMIN_RECORDS, &m_uuid, doc, |problems| {
        let mut rows: Vec<DatalibNode> = DatalibNode::builder()
            .uuid(m_uuid.clone())
            .provider(Provider::Garmin)
            .kind(crate::kinds::GARMIN_RECORDS)
            .source_label("Garmin")
            .is_document(true)
            .item_count(Some(count as i64))
            .author(parsed.full_name.clone())
            .name(Some(title.clone()))
            .words(format!("{title}\n{count} entries"))
            .document_uuid(Some(m_uuid.clone()))
            .upstream_id(Some(source_id.to_string()))
            .upstream_entity_kind(Some(KIND_LISTINGS.to_string()))
            .build_or_record(source_id, &m_uuid, RENDER_VERSION, problems)
            .into_iter()
            .collect();
        for (idx, (item, row_kind, name, said)) in lines.iter().enumerate() {
            rows.extend(
                DatalibNode::builder()
                    .uuid(item_uuid(source_id, &item.id))
                    .provider(Provider::Garmin)
                    .kind(*row_kind)
                    .source_label("Garmin")
                    .created_at(item.created_at())
                    .author(parsed.full_name.clone())
                    .message_index(Some(idx as i64))
                    .words(format!("{name}\n{said}"))
                    .upstream_id(Some(item.id.clone()))
                    .upstream_entity_kind(Some(KIND_ITEM.to_string()))
                    .document_uuid(Some(m_uuid.clone()))
                    .build_or_record(source_id, &m_uuid, RENDER_VERSION, problems),
            );
        }
        rows
    })?;
    Ok(count)
}

fn render_markdown(parsed: &ParsedGarmin, source_id: &str, m_uuid: &str) -> (Front, Pieces) {
    let title = page_title(parsed, source_id);
    let created_at = parsed
        .latest_weigh_in()
        .and_then(|w| iso(w.timestamp_gmt_ms));
    let (front, title_line) = head(m_uuid, &title, created_at.as_deref());
    let mut pieces = Pieces::new(
        source_id,
        crate::kinds::GARMIN_WEIGHT,
        m_uuid,
        (KIND_PAGE, source_id),
    );
    let mut top = vec![title_line];
    top.extend(weight(parsed, source_id));
    pieces.opening(top);
    let mut devices = vec![heading(2, "Devices")];
    if parsed.devices.is_empty() {
        devices.push(note("(no devices registered)"));
    }
    let at = pieces.group("devices", "Devices", "1 devices", devices);
    for d in &parsed.devices {
        let synced = d.last_sync.as_deref();
        let synced = synced.map_or(String::new(), |s| format!(" · last synced {s}"));
        let says = vec![
            heading(3, &d.name),
            note(format!("device {}{synced}", d.id)),
        ];
        pieces.record(&device_uuid(source_id, &d.id), Some(&at), says);
    }
    pieces.group("store", "Store", "2 store", store(parsed));
    (front, pieces)
}

fn weight(parsed: &ParsedGarmin, source_id: &str) -> Vec<Block> {
    let mut out = vec![heading(2, "Weight")];
    let Some(latest) = parsed.latest_weigh_in() else {
        out.push(note("(no weigh-ins mirrored yet)"));
        return out;
    };
    let first = &parsed.weigh_ins[0];
    let fat = latest.body_fat_pct;
    let fat = fat.map_or(String::new(), |f| format!(" · {f:.1} % body fat"));
    out.push(Block::Para(vec![
        strong(format!("{:.1} kg", latest.weight_kg)),
        plain(" on "),
        stamp(latest.timestamp_gmt_ms),
        plain(format!(" · {} weigh-ins since ", parsed.weigh_ins.len())),
        stamp(first.timestamp_gmt_ms),
        plain(format!("{fat}.")),
    ]));
    out.push(time_series_chart(&time_series::weight_chart(source_id)));
    let shown = TABLE_ROWS.min(parsed.weigh_ins.len());
    out.push(heading(3, format!("Latest {shown} weigh-ins")));
    let header = ["When", "kg", "BMI", "Body fat", "Source"].map(|h| vec![plain(h)]);
    let mut rows = vec![header.to_vec()];
    for w in parsed.weigh_ins.iter().rev().take(TABLE_ROWS) {
        let cells = [
            Some(format!("{:.1}", w.weight_kg)),
            w.bmi.map(|b| format!("{b:.1}")),
            w.body_fat_pct.map(|f| format!("{f:.1} %")),
            w.source_type.clone(),
        ];
        let mut row = vec![vec![stamp(w.timestamp_gmt_ms)]];
        row.extend(cells.map(|c| c.map(plain).into_iter().collect()));
        rows.push(row);
    }
    out.push(Block::Table(rows));
    out
}

/// Counts only — nothing here should change when the store is merely
/// re-committed, so the page stays byte-identical across no-op runs.
fn store(parsed: &ParsedGarmin) -> Vec<Block> {
    let count = |n: usize| vec![plain(n.to_string())];
    let mut out = vec![
        heading(2, "Store"),
        facts([
            ("Weigh-ins", count(parsed.weigh_ins.len())),
            ("Activities", count(parsed.activities.len())),
            ("Activity FIT files", count(parsed.activity_files as usize)),
            (
                "Account listings (records, gear, badges, workouts, goals)",
                count(parsed.items.len()),
            ),
        ]),
    ];
    if !parsed.metrics.is_empty() {
        out.push(heading(3, "Per-day metrics"));
        let header = ["Metric", "Days walked", "Days with data"].map(|h| vec![plain(h)]);
        let each = parsed.metrics.iter().map(|m| {
            vec![
                vec![Inline::Code(m.metric.clone())],
                count(m.days as usize),
                count(m.days_with_data as usize),
            ]
        });
        out.push(Block::Table(
            std::iter::once(header.to_vec()).chain(each).collect(),
        ));
    }
    out
}

/// One row for the page plus one per device.
fn build_datalib_nodes(
    parsed: &ParsedGarmin,
    source_id: &str,
    m_uuid: &str,
    problems: &mut Vec<ProblemRow>,
) -> Vec<DatalibNode> {
    let title = page_title(parsed, source_id);
    let mut text = format!("{title}\n{} weigh-ins", parsed.weigh_ins.len());
    if let Some(w) = parsed.latest_weigh_in() {
        let _ = write!(
            text,
            "\nlatest {:.1} kg on {}",
            w.weight_kg,
            short_ts(w.timestamp_gmt_ms)
        );
    }
    let mut rows: Vec<DatalibNode> = DatalibNode::builder()
        .uuid(m_uuid.to_string())
        .provider(Provider::Garmin)
        .kind(crate::kinds::GARMIN_WEIGHT)
        .source_label("Garmin")
        .is_document(true)
        .item_count(Some(parsed.measurements()))
        .created_at(
            parsed
                .weigh_ins
                .first()
                .and_then(|w| iso(w.timestamp_gmt_ms)),
        )
        .modified_at(
            parsed
                .latest_weigh_in()
                .and_then(|w| iso(w.timestamp_gmt_ms)),
        )
        .author(parsed.full_name.clone())
        .name(Some(title.clone()))
        .words(text)
        .document_uuid(Some(m_uuid.to_string()))
        .upstream_id(Some(source_id.to_string()))
        .upstream_entity_kind(Some(KIND_PAGE.to_string()))
        .build_or_record(source_id, m_uuid, RENDER_VERSION, problems)
        .into_iter()
        .collect();
    for (idx, d) in parsed.devices.iter().enumerate() {
        rows.extend(
            DatalibNode::builder()
                .uuid(device_uuid(source_id, &d.id))
                .provider(Provider::Garmin)
                .kind(crate::kinds::GARMIN_DEVICE)
                .source_label("Garmin")
                .created_at(d.last_sync.as_deref().and_then(garmin_stamp_to_iso))
                .message_index(Some(idx as i64))
                .words(format!("{} (device {})", d.name, d.id))
                .upstream_id(Some(d.id.clone()))
                .upstream_entity_kind(Some(KIND_DEVICE.to_string()))
                .document_uuid(Some(m_uuid.to_string()))
                .build_or_record(source_id, m_uuid, RENDER_VERSION, problems),
        );
    }
    rows
}

fn page_title(parsed: &ParsedGarmin, source_id: &str) -> String {
    format!("Garmin — {}", who(parsed, source_id))
}

/// Garmin writes device stamps as `2026-09-14T05:12:44.0` with no
/// offset, and the field name says GMT — the one place assuming UTC is
/// backed by the source itself.
fn garmin_stamp_to_iso(s: &str) -> Option<String> {
    datalib_time::parse_with_assumed_utc(s)
        .ok()
        .map(|t| t.to_rfc3339())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device's name and a weigh-in's source come from Garmin's API;
    /// on the page they are text.
    #[test]
    fn a_device_and_a_weigh_in_in_markup_render_escaped() {
        let parsed = ParsedGarmin {
            head: None,
            display_name: None,
            full_name: None,
            weigh_ins: vec![super::super::parse::WeighIn {
                id: "w1".into(),
                calendar_date: "2364-04-11".into(),
                timestamp_gmt_ms: 12442118400000,
                weight_kg: 80.0,
                bmi: None,
                body_fat_pct: None,
                source_type: Some("<b>scale</b> | x".into()),
            }],
            devices: vec![super::super::parse::Device {
                id: "<i>1</i>".into(),
                name: "<script>x</script> & co".into(),
                last_sync: None,
            }],
            metrics: Vec::new(),
            activities: Vec::new(),
            activity_files: 0,
            items: Vec::new(),
            days: Default::default(),
            unparsed: Vec::new(),
        };
        let (_, Pieces { sections, .. }) = render_markdown(&parsed, "garmin", "page");
        let device = device_uuid("garmin", "<i>1</i>");
        assert!(sections.iter().any(|s| s.uuid.as_ref() == Some(&device)));
        let out = datalib_etl_render::section::join(&sections);
        assert!(!out.contains("<script>") && !out.contains("<b>"), "{out}");
        assert!(
            out.contains("### &lt;script&gt;x&lt;/script&gt; &amp; co\n"),
            "{out}"
        );
        assert!(out.contains("*device &lt;i&gt;1&lt;/i&gt;*"), "{out}");
        assert!(out.contains("| &lt;b&gt;scale&lt;/b&gt; \\| x |"), "{out}");
    }

    #[test]
    fn page_ids_are_source_scoped_and_device_ids_are_garmins() {
        assert_eq!(document_uuid("garmin"), document_uuid("garmin"));
        assert_ne!(document_uuid("garmin"), document_uuid("garmin-2"));
        assert_ne!(device_uuid("g", "1"), device_uuid("g", "2"));
        assert_ne!(document_uuid("1"), device_uuid("1", "1"));
    }

    /// A document is a container marked read together at the top of
    /// the source, and a device's row is a child of it.
    #[test]
    fn a_documents_other_rows_sit_in_it() {
        let row = |uuid: &str, doc: bool| {
            DatalibNode::builder()
                .uuid(uuid.to_string())
                .provider(Provider::Garmin)
                .kind(datalib_schema::kinds::Kind::new("k"))
                .source_label("Garmin")
                .is_document(doc)
                .words("b".to_string())
                .upstream_id(Some("g".to_string()))
                .upstream_entity_kind(Some(KIND_PAGE.to_string()))
                .document_uuid(Some("page".to_string()))
                .build()
                .unwrap()
        };
        let mut rows = vec![row("page", true), row("device", false)];
        place(
            "garmin",
            datalib_schema::kinds::Kind::new("k"),
            "page",
            &HashMap::new(),
            &mut rows,
        );
        assert!(rows[0].parent_uuid.is_none());
        assert_eq!(rows[0].upstream_id.as_deref(), Some("g"));
        assert_eq!(rows[1].parent_uuid.as_deref(), Some("page"));
    }

    /// Every piece of every document is one node's body, and a device
    /// sits under the overview's Devices group.
    #[test]
    fn every_piece_is_one_nodes_body() {
        let parsed = ParsedGarmin {
            head: None,
            display_name: None,
            full_name: Some("Worf".into()),
            weigh_ins: Vec::new(),
            devices: vec![super::super::parse::Device {
                id: "7".into(),
                name: "Forerunner".into(),
                last_sync: None,
            }],
            metrics: Vec::new(),
            activities: Vec::new(),
            activity_files: 0,
            items: Vec::new(),
            days: Default::default(),
            unparsed: Vec::new(),
        };
        let mut docs = Vec::new();
        render_all(&parsed, "garmin", &Progress::noop(), &mut |d| {
            docs.push(d);
            Ok(())
        })
        .unwrap();
        assert!(docs.len() >= 3, "{}", docs.len());
        for d in &docs {
            let nodes: Vec<&str> = d.rows.iter().map(|r| r.uuid.as_str()).collect();
            let strays =
                datalib_etl_render::section::not_node_bodies(&d.document_uuid, &d.sections, &nodes);
            assert!(strays.is_empty(), "{}: {strays:?}", d.document_uuid);
        }
        let rows: Vec<&DatalibNode> = docs.iter().flat_map(|d| &d.rows).collect();
        let devices = rows
            .iter()
            .find(|r| r.name.as_deref() == Some("Devices"))
            .expect("the Devices group");
        let device = rows
            .iter()
            .find(|r| r.uuid == device_uuid("garmin", "7"))
            .expect("the device");
        assert_eq!(device.parent_uuid.as_deref(), Some(devices.uuid.as_str()));
        assert_eq!(
            devices.parent_uuid.as_deref(),
            Some(document_uuid("garmin").as_str())
        );
    }

    #[test]
    fn a_garmin_device_stamp_is_read_as_utc() {
        assert_eq!(
            garmin_stamp_to_iso("2369-04-15T05:12:44.0").as_deref(),
            Some("2369-04-15T05:12:44+00:00")
        );
        assert_eq!(garmin_stamp_to_iso("yesterday"), None);
    }
}
