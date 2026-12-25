//! The one page a sensor source renders to: a chart per physical quantity
//! (two where its metrics sit on two axes), and a part per device with its
//! metric table. What differs between providers (names, wording, the unit
//! table) is a [`PageProfile`].

use std::fmt::Write as _;

use anyhow::{Context, Result};
use datalib_etl_organize::{NodeParts, Row};
use datalib_etl_render::blocks::{heading, joined, note, para, row_words, text as plain};
use datalib_etl_render::blocks::{Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::parts;
use datalib_etl_render::section::{Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_id::{composite_key, entity_id_str, IdNamespace, Identity};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::providers::Provider;

use crate::kinds::{SENSOR_DEVICE, SENSOR_TIMESERIES};
use crate::sensors::SERIES;
use crate::series::Series;
use crate::text::{human_gap, iso, median_gap, stamp, thousands};
use crate::time_series::{time_series_chart, time_series_id};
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
    /// What the raw store calls a metric (`column`, `metric`), in the
    /// metric table's header and the unmapped-metric error.
    pub metric_word: &'static str,
    /// Decimal places in the metric table.
    pub decimals: usize,
    pub metrics: &'static [MetricSpec],
    pub quantities: &'static [Quantity],
    /// A paragraph above the devices, when the provider has one to say.
    pub devices_preamble: Option<&'static str>,
    pub render_version: u32,
}

/// One device, as its section and node show it.
pub struct Device {
    /// What its readings call it. Its id and `upstream_id` are made from
    /// this.
    pub id: String,
    pub name: String,
    /// Said under its heading, each its own fact.
    pub facts: Vec<Vec<Inline>>,
    /// What a search finds it by; a line per series follows.
    pub words: String,
}

impl Device {
    /// One the store holds readings of and no row for.
    pub fn unlisted(id: &str) -> Self {
        Device {
            id: id.to_string(),
            name: id.to_string(),
            facts: vec![vec![plain("no longer in the download's config")]],
            words: id.to_string(),
        }
    }
}

/// A row of [`SERIES`], as a chart needs it.
struct Drawn {
    spec: &'static MetricSpec,
    label: String,
    time_series_id: String,
    points: i64,
    span: (i64, i64),
}

fn both(a: (i64, i64), b: (i64, i64)) -> (i64, i64) {
    (a.0.min(b.0), a.1.max(b.1))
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

    /// The page and the Devices group in it.
    fn places(&self, source_id: &str) -> (DataNodeRow, DataNodeRow) {
        let uuid = self.document_uuid(source_id);
        let page = DataNodeRow::new(&uuid, source_id, SENSOR_TIMESERIES)
            .named(Some(self.page_title(source_id)))
            .upstream(KIND_PAGE, source_id, None);
        let in_page = Lineage::top().below(&page);
        let devices = self.part_id(source_id, "devices");
        let devices = parts::named(devices, source_id, &in_page, "Devices", "1 devices");
        (page, devices)
    }

    /// `node` on the page, saying `says`, at `order`.
    fn on_page(
        &self,
        node: DataNodeRow,
        words: String,
        span: (Option<i64>, Option<i64>),
        section: Section,
        order: OrderKey,
    ) -> Result<NodeParts> {
        let source_id = node.source_id.clone();
        let document = self.document_uuid(&source_id);
        let row = DatalibNode::builder()
            .node(&node)
            .provider(self.provider)
            .source_label(self.source_label)
            .created_at(span.0.and_then(iso))
            .modified_at(span.1.and_then(iso))
            .words(words)
            .document_uuid(Some(document))
            .build()?;
        let row = DatalibNode {
            source_id: Some(source_id),
            ..row
        };
        Ok(NodeParts {
            section: Some(section.at(order)),
            ..NodeParts::of(row)
        })
    }

    pub fn series_row(&self, source_id: &str, device: &Device, s: &Series) -> Result<Row> {
        let label = series_label(&device.name, self.metric_spec(&s.metric)?);
        let id = time_series_id(self, source_id, &device.id, &s.metric);
        let ends = [s.ts_ms.first(), s.ts_ms.last()].map(|t| t.map(i64::to_string));
        let [first, last] = ends;
        Ok(SERIES
            .row(composite_key(&[&device.id, &s.metric]))
            .set("metric", s.metric.clone())
            .set("label", label)
            .set("time_series_id", id)
            .set("points", s.len().to_string())
            .set("first_ms", first)
            .set("last_ms", last))
    }

    fn drawn(&self, row: &Row) -> Result<Drawn> {
        let text = |c| row.get(c).with_context(|| format!("a series has no {c}"));
        let number = |c| anyhow::Ok(text(c)?.parse::<i64>()?);
        Ok(Drawn {
            spec: self.metric_spec(text("metric")?)?,
            label: text("label")?.to_string(),
            time_series_id: text("time_series_id")?.to_string(),
            points: number("points")?,
            span: (number("first_ms")?, number("last_ms")?),
        })
    }

    /// The page's own node and its Devices group, from the rows of
    /// [`SERIES`].
    pub fn page(&self, source_id: &str, series: &[Row]) -> Result<Vec<NodeParts>> {
        let mut series: Vec<Drawn> = series
            .iter()
            .map(|r| self.drawn(r))
            .collect::<Result<_>>()?;
        series.sort_by(|a, b| (&a.label, &a.time_series_id).cmp(&(&b.label, &b.time_series_id)));
        let points: i64 = series.iter().map(|s| s.points).sum();
        let all = series.iter().map(|s| s.span).reduce(both);
        let title = self.page_title(source_id);
        let uuid = self.document_uuid(source_id);

        let count = format!("{} points in {} series", thousands(points), series.len());
        let mut summary = vec![plain(count)];
        if let Some(all) = all {
            summary.push(plain(", "));
            summary.extend(span(all));
        }
        summary.push(plain("."));
        let h1 = Title {
            suffix: None,
            text: &title,
            document_uuid: Some(&uuid),
            source_url: None,
        };
        let mut says = vec![h1.block(), Block::Para(summary), para(self.intro)];
        says.push(heading(2, "Plots"));
        let mut words = format!("{title}\n{points} points");
        for quantity in self.quantities {
            let of: Vec<&Drawn> = series
                .iter()
                .filter(|s| s.spec.quantity == *quantity)
                .collect();
            if !of.is_empty() {
                let _ = write!(words, "\n{}", quantity.title);
                says.extend(plots(quantity, &of));
            }
        }
        if series.is_empty() {
            says.push(note(format!("(no {} yet: nothing to plot)", self.noun)));
        }
        let (page, devices) = self.places(source_id);
        let ends = (all.map(|a| a.0), all.map(|a| a.1));
        let says = Section::says(Some(&uuid), says);
        let mut own = self.on_page(page, words, ends, says, OrderKey::position(0))?;
        own.row.is_document = true;
        own.row.item_count = Some(points);
        own.document = Some(DocumentFacts {
            front: Front::new()
                .plain("document_uuid", &uuid)
                .plain("provider", self.tag)
                .name("name", &title)
                .text_if("created_at", own.row.created_at.as_deref())
                .text_if("modified_at", own.row.modified_at.as_deref()),
            ..DocumentFacts::default()
        });

        let mut says = vec![heading(2, "Devices")];
        says.extend(self.devices_preamble.map(para));
        let (words, group) = (row_words(&says), devices.uuid.clone());
        let says = Section::says(Some(&group), says);
        let group = self.on_page(devices, words, (None, None), says, OrderKey::position(1))?;
        Ok(vec![own, group])
    }

    /// `device`'s node, with a table of what its readings come to.
    pub fn device(&self, source_id: &str, device: &Device, series: &[Series]) -> Result<NodeParts> {
        let (page, devices) = self.places(source_id);
        let latest = series.iter().filter_map(|s| s.ts_ms.last()).max().copied();
        let mut facts = device.facts.clone();
        facts.push(match latest {
            Some(t) => vec![plain("latest "), stamp(t)],
            None => vec![plain(format!("no {} yet", self.noun))],
        });
        let mut says = vec![
            heading(3, &device.name),
            Block::Para(vec![Inline::Em(joined(facts, plain(" · ")))]),
        ];
        let mut words = device.words.clone();
        for s in series {
            let unit = self.metric_spec(&s.metric)?.si_unit;
            let _ = write!(words, "\n{} — {} {} ({unit})", s.metric, s.len(), self.noun);
        }
        if !series.is_empty() {
            says.push(self.metric_table(series)?);
        }
        let uuid = self.device_uuid(source_id, &device.id);
        let node = DataNodeRow::new(&uuid, source_id, SENSOR_DEVICE)
            .upstream(KIND_DEVICE, device.id.clone(), None)
            .under(&Lineage::top().below(&page).below(&devices));
        let class = format!("msg msg--{} {PAGE_PART}", self.tag);
        let order = OrderKey::position(2).text(&device.name).text(&device.id);
        let says = Section::in_box(&uuid, class, says);
        self.on_page(node, words, (latest, None), says, order)
    }

    fn metric_table(&self, series: &[Series]) -> Result<Block> {
        let word = capitalize(self.metric_word);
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
        let p = self.decimals;
        for s in series {
            let spec = self.metric_spec(&s.metric)?;
            let vals: Vec<f64> = s.values.iter().map(|v| (spec.to_si)(*v)).collect();
            let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
            let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let mean = vals.iter().sum::<f64>() / vals.len() as f64;
            let last = vals.last().copied().unwrap_or(f64::NAN);
            let gap = median_gap(&s.ts_ms).map_or_else(|| "—".to_string(), human_gap);
            let mut row = vec![
                vec![Inline::Code(s.metric.clone())],
                vec![plain(spec.si_unit)],
                vec![plain(thousands(s.len() as i64))],
            ];
            row.extend([min, max, mean, last].map(|v| vec![plain(format!("{v:.p$}"))]));
            let ends = [s.ts_ms.first(), s.ts_ms.last()];
            row.extend(ends.map(|t| t.copied().map(stamp).into_iter().collect()));
            row.push(vec![plain(gap)]);
            rows.push(row);
        }
        Ok(Block::Table(rows))
    }
}

fn span((from, to): (i64, i64)) -> [Inline; 3] {
    [stamp(from), plain(" — "), stamp(to)]
}

/// A quantity's heading and its charts: one per axis the metric table puts
/// its metrics on, left first. The document view draws each from the
/// time-series store (docs/dev/time_series.md §"Charts in documents").
fn plots(quantity: &Quantity, series: &[&Drawn]) -> Vec<Block> {
    let points = series.iter().map(|s| s.points).sum();
    let mut held = vec![plain(format!(
        "{} series · {} points · ",
        series.len(),
        thousands(points)
    ))];
    held.extend(
        series
            .iter()
            .map(|s| s.span)
            .reduce(both)
            .into_iter()
            .flat_map(span),
    );
    let on = |axis: Axis| -> Vec<String> {
        let on_axis = series.iter().filter(|s| s.spec.axis == axis);
        on_axis.map(|s| s.time_series_id.clone()).collect()
    };
    let charts = [on(Axis::Left), on(Axis::Right)].into_iter();
    let charts = charts.filter(|ids| !ids.is_empty());
    let mut out = vec![
        heading(3, quantity.title),
        para(quantity.blurb),
        Block::Para(held),
    ];
    out.extend(charts.map(|ids| time_series_chart(&ids)));
    out
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
