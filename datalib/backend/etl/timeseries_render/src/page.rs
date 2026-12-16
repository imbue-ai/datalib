//! The one page a sensor source renders to: a summary, a chart per
//! physical quantity (two where its metrics sit on two axes), a section per device with its metric table,
//! and the store's counts. A provider's parse fills in a [`Page`]; what
//! differs between providers — names, wording, the unit table — is a
//! [`PageProfile`].

use std::fmt::Write as _;

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_render::blocks::{
    heading, joined, note, para, row_words, text as plain, Block, Inline,
};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::parts;
use datalib_etl_render::processor::RenderCtx;
use datalib_etl_render::section::{Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_id::{entity_id_str, IdNamespace, Identity};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;

use crate::series::{by_device, earliest_ts_ms, latest_ts_ms, Series};
use crate::text::{human_gap, iso, median_gap, stamp, thousands};
use crate::time_series::time_series_chart;
use crate::units::{series_label, spec_in, Axis, MetricSpec, Quantity};

const KIND_PAGE: &str = "timeseries";
const KIND_DEVICE: &str = "device";
const KIND_PART: &str = "part";

/// How one sensor provider names and words its page.
pub struct PageProfile {
    pub provider: Provider,
    /// The front matter's `provider:`, and the device sections' CSS class.
    pub tag: &'static str,
    pub source_label: &'static str,
    pub id_namespace: IdNamespace,
    /// The page is titled `<title_prefix> — <source id>`.
    pub title_prefix: &'static str,
    /// What one stored value is called, plural: `samples`, `readings`.
    pub noun: &'static str,
    /// The paragraph under the summary line.
    pub intro: &'static str,
    /// What the raw store calls a metric — `column`, `metric` — in the
    /// metric table's header and the unmapped-metric error.
    pub metric_word: &'static str,
    /// Decimal places in the metric table.
    pub decimals: usize,
    pub metrics: &'static [MetricSpec],
    pub quantities: &'static [Quantity],
    /// Shown when the store names no device.
    pub no_devices: &'static str,
    /// A paragraph above the devices, when the provider has one to say.
    pub devices_preamble: Option<&'static str>,
    /// For series whose device has no row: what a device key is called
    /// (`serial`), the device table, and the likely reason.
    pub orphan_key_word: &'static str,
    pub devices_table: &'static str,
    pub orphan_hint: &'static str,
    pub render_version: u32,
}

/// One device, as its section and node show it.
pub struct Device {
    /// What its series are keyed by. Its id and `upstream_id` are made
    /// from this.
    pub key: String,
    pub name: String,
    /// The line under the device's heading.
    pub facts: Vec<Inline>,
    /// The first line(s) of its node's text; one line per series
    /// follows.
    pub grid_text: String,
    pub last_ts_ms: Option<i64>,
}

/// Everything the page is built from.
pub struct Page<'a> {
    /// The commit everything was read at; `None` when nothing is
    /// committed yet.
    pub head: Option<&'a str>,
    pub devices: Vec<Device>,
    /// Sorted by (device, metric), so the document and the plot legends
    /// are stable run to run.
    pub series: &'a [Series],
    pub sample_count: i64,
    /// The `## Store` section: counts of what was read — nothing about
    /// the store's own history, which changes on every run and would
    /// make an unchanged page differ.
    pub store_section: Vec<Block>,
}

/// Counts for the step's one-line run summary.
#[derive(Debug, Default, Clone)]
pub struct RenderSummary {
    pub devices: usize,
    pub series: usize,
    pub points: usize,
    pub plots: usize,
}

impl PageProfile {
    /// The page's `document_uuid`. There is exactly one page per source
    /// and nothing upstream behind it, so its key is the source id. No
    /// stamp: the page's `created_at` is its earliest value, not the
    /// page's own.
    pub fn document_uuid(&self, source_id: &str) -> String {
        entity_id_str(
            self.id_namespace,
            source_id,
            None,
            KIND_PAGE,
            source_id,
            None,
        )
    }

    /// A device's row. No stamp: the row's `created_at` is its latest
    /// value, which moves every sync.
    pub fn device_uuid(&self, source_id: &str, device_key: &str) -> String {
        entity_id_str(
            self.id_namespace,
            source_id,
            None,
            KIND_DEVICE,
            device_key,
            None,
        )
    }

    /// A part of the page Datalib composes, by what it is: there is one
    /// page per source. No stamp: a part has no time of its own.
    fn part_id(&self, source_id: &str, part: &str) -> Identity {
        Identity::mint(
            self.id_namespace,
            source_id,
            None,
            KIND_PART,
            part.to_string(),
            None,
        )
    }

    fn page_title(&self, source_id: &str) -> String {
        format!("{} — {source_id}", self.title_prefix)
    }

    /// The metric's row in the unit table. One with none is a hard
    /// error, not a dropped series: silently omitting it would mean a
    /// new sensor kind renders a page that looks complete and isn't.
    pub fn metric_spec(&self, metric: &str) -> Result<&'static MetricSpec> {
        spec_in(self.metrics, metric).with_context(|| {
            format!(
                "{} {} {metric:?} has no plot mapping — add it to \
                 `render/units.rs::METRICS` (which quantity it plots on, its \
                 axis, and its unit)",
                self.tag, self.metric_word,
            )
        })
    }
}

impl Page<'_> {
    fn device_name<'s>(&'s self, key: &'s str) -> &'s str {
        self.devices
            .iter()
            .find(|d| d.key == key)
            .map(|d| d.name.as_str())
            .unwrap_or(key)
    }
}

/// Whether a one-page source can skip this run: the driver pinned a
/// commit and found nothing the page reads changed since the last
/// render, which costs one `dolt_log()` query. When it can, the pin is
/// recorded as read and the run's summary line comes back.
pub fn skip_if_current(ctx: &RenderCtx<'_>, provider: &str, page_uuid: &str) -> Option<String> {
    let range = ctx.raw_range();
    let (Some(pin), false) = (range.pin, range.is_stale(page_uuid)) else {
        return None;
    };
    tracing::info!(
        event = "timeseries_render_skipped",
        provider,
        source = %ctx.name,
        head = %pin,
        "nothing the page reads changed since the last render",
    );
    ctx.consumed(pin);
    Some(format!("up to date at {pin}"))
}

pub fn render_all(
    profile: &PageProfile,
    page: &Page<'_>,
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    let mut summary = RenderSummary {
        devices: page.devices.len(),
        series: page.series.len(),
        points: page.series.iter().map(Series::len).sum(),
        ..Default::default()
    };
    progress.set_length(Some((profile.quantities.len() + 1) as u64));

    // A quantity with no data gets no chart.
    let mut rendered_plots: Vec<(&Quantity, PlotFacts)> = Vec::new();
    for quantity in profile.quantities {
        progress.set_message(&format!("chart {}", quantity.key));
        if let Some(facts) = plot_facts(profile, page, quantity, source_id)? {
            summary.plots += 1;
            rendered_plots.push((quantity, facts));
        }
        progress.inc(1);
    }

    let m_uuid = profile.document_uuid(source_id);
    let parts = Parts::of(profile, source_id, &m_uuid);
    let (front, sections, composed) =
        render_markdown(profile, page, source_id, &m_uuid, &parts, &rendered_plots);
    let node = page_node(profile, source_id, &m_uuid);

    write_page(
        source_id,
        &m_uuid,
        front,
        sections,
        profile.render_version,
        node,
        |problems| {
            let mut rows = build_datalib_nodes(profile, page, source_id, &m_uuid, &parts, problems);
            for (node, words) in composed {
                rows.extend(
                    DatalibNode::builder()
                        .node(&node)
                        .provider(profile.provider)
                        .source_label(profile.source_label)
                        .words(words)
                        .document_uuid(Some(m_uuid.clone()))
                        .build_or_record(source_id, &m_uuid, profile.render_version, problems),
                );
            }
            rows
        },
        on_doc_complete,
    )?;
    progress.inc(1);
    if page.head.is_none() {
        tracing::warn!(
            event = "timeseries_render_no_head",
            provider = profile.tag,
            source = source_id,
            "dolt_log() returned no HEAD; the render cursor stays put and the next run re-renders"
        );
    }

    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
pub fn write_page(
    source_id: &str,
    m_uuid: &str,
    front: Front,
    sections: Vec<Section>,
    render_version: u32,
    own: DataNodeRow,
    build_rows: impl FnOnce(&mut Vec<ProblemRow>) -> Vec<DatalibNode>,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<()> {
    let mut problems: Vec<ProblemRow> = Vec::new();
    let mut rows = build_rows(&mut problems);
    if let Some(row) = rows.iter_mut().find(|r| r.uuid == m_uuid) {
        row.set_node(&own);
    }

    on_doc_complete(RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: m_uuid.to_string(),
        source_id: source_id.to_string(),
        // Not the raw HEAD: it moves on every ingest, and a row whose
        // content did not change may carry nothing per-run.
        render_unit_key: Some(m_uuid.to_string()),
        render_version,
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

/// What the markdown needs to know about one quantity's chart.
struct PlotFacts {
    /// The time series ids each chart draws: one chart per axis the
    /// metric table puts the quantity's metrics on, left first.
    charts: Vec<Vec<String>>,
    series: usize,
    points: usize,
    span: Option<(i64, i64)>,
}

fn plot_facts(
    profile: &PageProfile,
    page: &Page<'_>,
    quantity: &Quantity,
    source_id: &str,
) -> Result<Option<PlotFacts>> {
    let mut left: Vec<(String, String)> = Vec::new();
    let mut right: Vec<(String, String)> = Vec::new();
    let mut points = 0usize;
    let mut span: Option<(i64, i64)> = None;

    for s in page.series {
        let spec = profile.metric_spec(&s.metric)?;
        if spec.quantity.key != quantity.key || s.is_empty() {
            continue;
        }
        points += s.len();
        let (lo, hi) = (s.ts_ms[0], s.ts_ms[s.len() - 1]);
        span = Some(match span {
            Some((a, b)) => (a.min(lo), b.max(hi)),
            None => (lo, hi),
        });
        let entry = (
            series_label(page.device_name(&s.device), spec),
            crate::time_series::time_series_id(profile, source_id, &s.device, &s.metric),
        );
        match spec.axis {
            Axis::Left => left.push(entry),
            Axis::Right => right.push(entry),
        }
    }

    let series = left.len() + right.len();
    if series == 0 {
        return Ok(None);
    }
    // Stable order regardless of how the rows came back.
    let charts = [left, right]
        .into_iter()
        .filter(|ids| !ids.is_empty())
        .map(|mut ids| {
            ids.sort();
            ids.into_iter().map(|(_, id)| id).collect()
        })
        .collect();
    Ok(Some(PlotFacts {
        charts,
        series,
        points,
        span,
    }))
}

/// The nodes Datalib composes on the page, so that every piece of it is
/// one node's body: the opening, the Devices group the devices sit in,
/// and the Store.
struct Parts {
    in_page: Lineage,
    opening: DataNodeRow,
    devices: DataNodeRow,
    store: DataNodeRow,
}

impl Parts {
    fn of(profile: &PageProfile, source_id: &str, m_uuid: &str) -> Self {
        let in_page = Lineage::top().below(&page_node(profile, source_id, m_uuid));
        let id = |part: &str| profile.part_id(source_id, part);
        Parts {
            opening: parts::opening(id("opening"), source_id, &in_page),
            devices: parts::named(id("devices"), source_id, &in_page, "Devices", "1 devices"),
            store: parts::named(id("store"), source_id, &in_page, "Store", "2 store"),
            in_page,
        }
    }

    fn in_devices(&self) -> Lineage {
        self.in_page.below(&self.devices)
    }
}

// ---------------------------------------------------------------- markdown

/// The front matter, the pieces, and each composed node with its search
/// words.
type Drawn = (Front, Vec<Section>, Vec<(DataNodeRow, String)>);

fn render_markdown(
    profile: &PageProfile,
    page: &Page<'_>,
    source_id: &str,
    m_uuid: &str,
    parts: &Parts,
    plots: &[(&Quantity, PlotFacts)],
) -> Drawn {
    let earliest = earliest_ts_ms(page.series);
    let latest = latest_ts_ms(page.series);
    let title = profile.page_title(source_id);

    let front = Front::new()
        .plain("document_uuid", m_uuid)
        .plain("provider", profile.tag)
        .name("name", &title)
        .text_if("created_at", earliest.and_then(iso).as_deref())
        .text_if("modified_at", latest.and_then(iso).as_deref());
    let title = Title {
        suffix: None,
        text: &title,
        document_uuid: Some(m_uuid),
        source_url: None,
    };
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let (devices, series) = (page.devices.len(), page.series.len());
    let mut summary = vec![plain(format!(
        "{devices} device{} · {} {} across {series} series",
        s(devices),
        thousands(page.sample_count),
        profile.noun,
    ))];
    if let (Some(a), Some(b)) = (earliest, latest) {
        summary.push(plain(", "));
        summary.extend(span(a, b));
    }
    summary.push(plain("."));

    let mut top = vec![title.block(), Block::Para(summary), para(profile.intro)];
    top.extend(plot_blocks(profile, plots));
    let (devices_top, devices) = device_sections(profile, page, source_id);
    let store = page.store_section.clone();
    let composed = vec![
        (parts.opening.clone(), row_words(&top)),
        (parts.devices.clone(), row_words(&devices_top)),
        (parts.store.clone(), row_words(&store)),
    ];
    let mut sections = vec![
        Section::says(Some(&parts.opening.uuid), top),
        Section::says(Some(&parts.devices.uuid), devices_top),
    ];
    sections.extend(devices);
    sections.push(Section::says(Some(&parts.store.uuid), store));
    (front, sections, composed)
}

fn span(from: i64, to: i64) -> [Inline; 3] {
    [stamp(from), plain(" — "), stamp(to)]
}

fn plot_blocks(profile: &PageProfile, plots: &[(&Quantity, PlotFacts)]) -> Vec<Block> {
    let mut out = vec![heading(2, "Plots")];
    if plots.is_empty() {
        let noun = profile.noun;
        out.push(note(format!("(no {noun} yet — nothing to plot)")));
    }
    for (quantity, facts) in plots {
        let mut held = vec![plain(format!(
            "{} series · {} points",
            facts.series,
            thousands(facts.points as i64)
        ))];
        if let Some((a, b)) = facts.span {
            held.push(plain(" · "));
            held.extend(span(a, b));
        }
        out.push(heading(3, quantity.title));
        out.push(para(quantity.blurb));
        out.push(Block::Para(held));
        // The document view draws each from the time-series store
        // (docs/dev/time_series.md §"Charts in documents").
        out.extend(facts.charts.iter().map(|ids| time_series_chart(ids)));
    }
    out
}

/// The Devices group's body, and a piece per device.
fn device_sections(
    profile: &PageProfile,
    page: &Page<'_>,
    source_id: &str,
) -> (Vec<Block>, Vec<Section>) {
    let mut top = vec![heading(2, "Devices")];
    if page.devices.is_empty() {
        top.push(note(profile.no_devices));
        return (top, Vec::new());
    }
    top.extend(profile.devices_preamble.map(para));
    let mut out = Vec::new();

    let by_device = by_device(page.series);
    for dev in &page.devices {
        let uuid = profile.device_uuid(source_id, &dev.key);
        let series = by_device.get(dev.key.as_str()).map(Vec::as_slice);
        out.push(Section::in_box(
            &uuid,
            format!("msg msg--{} {PAGE_PART}", profile.tag),
            device_blocks(profile, dev, series),
        ));
    }

    // Values can exist for a device the store no longer names. Say so
    // rather than dropping them — those series still plot.
    let orphans: Vec<&str> = by_device
        .keys()
        .copied()
        .filter(|d| !page.devices.iter().any(|dev| dev.key == *d))
        .collect();
    if !orphans.is_empty() {
        let keys = orphans.iter().map(|d| vec![Inline::Code(d.to_string())]);
        let mut line = vec![Inline::Strong(vec![
            plain(format!(
                "{} {}{} with {} but no ",
                orphans.len(),
                profile.orphan_key_word,
                if orphans.len() == 1 { "" } else { "s" },
                profile.noun,
            )),
            Inline::Code(profile.devices_table.to_string()),
            plain(" row:"),
        ])];
        line.push(plain(" "));
        line.extend(joined(keys, plain(", ")));
        let hint = profile.orphan_hint;
        line.push(plain(format!(". Their series still plot; {hint}")));
        top.push(Block::Quote(vec![Block::Para(line)]));
    }
    (top, out)
}

fn device_blocks(profile: &PageProfile, dev: &Device, series: Option<&[&Series]>) -> Vec<Block> {
    vec![
        heading(3, &dev.name),
        Block::Para(vec![Inline::Em(dev.facts.clone())]),
        match series {
            Some(list) if !list.is_empty() => metric_table(profile, list),
            _ => note(format!("(no {})", profile.noun)),
        },
    ]
}

fn metric_table(profile: &PageProfile, series: &[&Series]) -> Block {
    let word = capitalize(profile.metric_word);
    let header = [
        word.as_str(),
        "Unit",
        "Samples",
        "Min",
        "Max",
        "Mean",
        "Latest",
        "First",
        "Last",
        "Median gap",
    ];
    let mut rows = vec![header.iter().map(|h| vec![plain(*h)]).collect::<Vec<_>>()];
    let p = profile.decimals;
    for s in series {
        // A metric with no unit mapping already failed the render in
        // `render_plot`; if that ever changes, show the raw name rather
        // than panicking here.
        let (unit, si): (&str, Box<dyn Fn(f64) -> f64>) = match spec_in(profile.metrics, &s.metric)
        {
            Some(spec) => (spec.si_unit, Box::new(|v| (spec.to_si)(v))),
            None => ("?", Box::new(|v| v)),
        };
        let vals: Vec<f64> = s.values.iter().map(|v| si(*v)).collect();
        let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
        let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let mean = vals.iter().sum::<f64>() / vals.len() as f64;
        let last = vals.last().copied().unwrap_or(f64::NAN);
        let gap = median_gap(&s.ts_ms).map_or_else(|| "—".to_string(), human_gap);
        let mut row = vec![
            vec![Inline::Code(s.metric.clone())],
            vec![plain(unit)],
            vec![plain(thousands(s.len() as i64))],
        ];
        row.extend([min, max, mean, last].map(|v| vec![plain(format!("{v:.p$}"))]));
        row.extend(
            [s.ts_ms.first(), s.ts_ms.last()].map(|t| t.copied().map(stamp).into_iter().collect()),
        );
        row.push(vec![plain(gap)]);
        rows.push(row);
    }
    Block::Table(rows)
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

// ------------------------------------------------------------- nodes

/// One row for the page plus one per device. The device rows are what
/// make a sensor findable in the grid at all — searching a device's
/// name should land on something, and the page row's text is a
/// summary, not an index of every device. A row that will not validate
/// is dropped and recorded on `problems` rather than failing the
/// source's render.
/// The page, at the top of its source: its devices are
/// rows in it, and it is the source's one document.
fn page_node(profile: &PageProfile, source_id: &str, m_uuid: &str) -> DataNodeRow {
    DataNodeRow::new(m_uuid, source_id, crate::kinds::SENSOR_TIMESERIES)
        .named(Some(profile.page_title(source_id)))
        .upstream(KIND_PAGE, source_id, None)
}

fn build_datalib_nodes(
    profile: &PageProfile,
    page: &Page<'_>,
    source_id: &str,
    m_uuid: &str,
    parts: &Parts,
    problems: &mut Vec<ProblemRow>,
) -> Vec<DatalibNode> {
    let title = profile.page_title(source_id);
    let by_device = by_device(page.series);
    let version = profile.render_version;
    let in_devices = parts.in_devices();

    let mut doc_text = format!(
        "{title}\n{} devices, {} {}",
        page.devices.len(),
        page.sample_count,
        profile.noun,
    );
    for q in profile.quantities {
        doc_text.push('\n');
        doc_text.push_str(q.title);
    }

    let mut rows: Vec<DatalibNode> = DatalibNode::builder()
        .uuid(m_uuid.to_string())
        .provider(profile.provider)
        .kind(crate::kinds::SENSOR_TIMESERIES)
        .source_label(profile.source_label)
        .is_document(true)
        .item_count(Some(page.sample_count))
        .created_at(earliest_ts_ms(page.series).and_then(iso))
        .modified_at(latest_ts_ms(page.series).and_then(iso))
        .name(Some(title.clone()))
        .words(doc_text)
        .document_uuid(Some(m_uuid.to_string()))
        .upstream_id(Some(source_id.to_string()))
        .upstream_entity_kind(Some(KIND_PAGE.to_string()))
        .build_or_record(source_id, m_uuid, version, problems)
        .into_iter()
        .collect();

    for (idx, dev) in page.devices.iter().enumerate() {
        let series = by_device.get(dev.key.as_str());
        let mut text = dev.grid_text.clone();
        if let Some(list) = series {
            for s in list {
                let unit = spec_in(profile.metrics, &s.metric)
                    .map(|x| x.si_unit)
                    .unwrap_or("?");
                let _ = write!(text, "\n{} — {} samples ({unit})", s.metric, s.len());
            }
        }
        let when = series
            .and_then(|l| l.iter().filter_map(|s| s.ts_ms.last()).max().copied())
            .or(dev.last_ts_ms)
            .and_then(iso);
        rows.extend(
            DatalibNode::builder()
                .uuid(profile.device_uuid(source_id, &dev.key))
                .provider(profile.provider)
                .kind(crate::kinds::SENSOR_DEVICE)
                .source_label(profile.source_label)
                .created_at(when)
                .message_index(Some(idx as i64))
                .words(text)
                .upstream_id(Some(dev.key.clone()))
                .upstream_entity_kind(Some(KIND_DEVICE.to_string()))
                .document_uuid(Some(m_uuid.to_string()))
                .lineage(&in_devices)
                .build_or_record(source_id, m_uuid, version, problems),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::series::Series;

    const PROFILE: PageProfile = PageProfile {
        provider: Provider::Test,
        tag: "test",
        source_label: "Test",
        id_namespace: IdNamespace::Yolink,
        title_prefix: "Test sensors",
        noun: "readings",
        intro: "",
        metric_word: "metric",
        decimals: 1,
        metrics: &[],
        quantities: &[],
        no_devices: "*(no devices)*",
        devices_preamble: None,
        orphan_key_word: "device",
        devices_table: "devices",
        orphan_hint: "",
        render_version: 1,
    };

    /// A device's name and the key of a series nobody names are the
    /// source's words; on the page they are text.
    #[test]
    fn a_device_in_markup_renders_escaped() {
        let series = [Series::new("a`b".into(), "m".into())];
        let page = Page {
            head: None,
            devices: vec![Device {
                key: "k1".into(),
                name: "<script>x</script> & co".into(),
                facts: vec![plain("facts")],
                grid_text: String::new(),
                last_ts_ms: None,
            }],
            series: &series,
            sample_count: 0,
            store_section: Vec::new(),
        };
        let (top, sections) = device_sections(&PROFILE, &page, "s");
        assert_eq!(
            sections[0].uuid.as_deref(),
            Some(PROFILE.device_uuid("s", "k1").as_str())
        );
        let mut out = datalib_etl_render::blocks::draw(&top);
        out.push_str(&datalib_etl_render::section::join(&sections));
        assert!(
            out.contains("### &lt;script&gt;x&lt;/script&gt; &amp; co\n"),
            "{out}"
        );
        assert!(!out.contains("<script>"), "{out}");
        assert!(out.contains("row:** `` a`b ``."), "{out}");
    }

    /// The page is read together, and each device's row sits in its
    /// Devices group.
    #[test]
    fn a_device_sits_in_its_page() {
        let page = Page {
            head: None,
            devices: vec![Device {
                key: "k1".into(),
                name: "Engineering".into(),
                facts: Vec::new(),
                grid_text: "Engineering".into(),
                last_ts_ms: None,
            }],
            series: &[],
            sample_count: 0,
            store_section: Vec::new(),
        };
        let m_uuid = PROFILE.document_uuid("s");
        let node = page_node(&PROFILE, "s", &m_uuid);
        assert!(node.parent_uuid.is_none());
        let parts = Parts::of(&PROFILE, "s", &m_uuid);
        let rows = build_datalib_nodes(&PROFILE, &page, "s", &m_uuid, &parts, &mut Vec::new());
        assert_eq!(rows[0].parent_uuid, None);
        assert_eq!(parts.devices.parent_uuid.as_deref(), Some(m_uuid.as_str()));
        assert_eq!(
            rows[1].parent_uuid.as_deref(),
            Some(parts.devices.uuid.as_str())
        );
        assert_eq!(rows[1].document_uuid.as_deref(), Some(m_uuid.as_str()));
    }
}
