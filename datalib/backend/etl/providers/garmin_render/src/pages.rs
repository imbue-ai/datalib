//! Garmin's nodes, each made alone: the overview with its weight chart and
//! its devices, a page per family of daily metrics, the daily log and its
//! days, a page per activity, and the records and badges.

use std::fmt::Write as _;

use anyhow::Result;
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{
    bullets, heading, note, row_words, strong, text as plain, Block, Inline,
};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::kinds::PART;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::parts;
use datalib_etl_render::section::{Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_etl_timeseries_render::text::{iso, short_ts, stamp};
use datalib_etl_timeseries_render::time_series::time_series_chart;
use datalib_id::{composite_key, entity_id_str, IdNamespace, Identity};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::providers::Provider;
use datalib_time_series_schema::day_number;

use crate::activities::{self, Activity};
use crate::daily::{self, Day, Days, Family};
use crate::kinds;
use crate::records::{self, Item};
use crate::stamps::day_start_iso;
use crate::tables::{Device, WeighIn, Who};
use crate::time_series;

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

/// How many of the newest weigh-ins the table shows. The chart has all
/// of them; the table is for reading the recent ones off.
const TABLE_ROWS: usize = 30;

fn uuid(source_id: &str, kind: &'static str, id: &str) -> String {
    entity_id_str(ID_NAMESPACE, source_id, None, kind, id, None)
}

/// The overview's: one page per source and no Garmin-side object behind
/// it, so its key is the source id. No stamp: the page's `created_at` is
/// its first weigh-in, not the page's own.
pub fn document_uuid(source_id: &str) -> String {
    uuid(source_id, KIND_PAGE, source_id)
}

/// A device's, keyed on the id Garmin issues it. No stamp: its
/// `created_at` is its last sync, which moves.
pub fn device_uuid(source_id: &str, device_id: &str) -> String {
    uuid(source_id, KIND_DEVICE, device_id)
}

pub fn metric_page_uuid(source_id: &str, family: Family) -> String {
    uuid(source_id, KIND_METRIC_PAGE, family.slug())
}

pub fn daily_log_uuid(source_id: &str) -> String {
    uuid(source_id, KIND_DAILY_LOG, source_id)
}

/// A day's, keyed on its calendar date. No stamp: the offset its
/// `created_at` needs can arrive after the day does.
pub fn day_uuid(source_id: &str, date: &str) -> String {
    uuid(source_id, KIND_DAY, date)
}

/// An activity's page, keyed on Garmin's `activityId` and stamped with
/// its start.
pub fn activity_uuid(source_id: &str, activity_id: &str, start_ms: Option<i64>) -> String {
    let kind = KIND_ACTIVITY;
    entity_id_str(ID_NAMESPACE, source_id, None, kind, activity_id, start_ms)
}

pub fn listings_uuid(source_id: &str) -> String {
    uuid(source_id, KIND_LISTINGS, source_id)
}

/// A listing's entry, keyed on its `garmin_items` id (`<kind>#<id>`).
pub fn item_uuid(source_id: &str, item_id: &str) -> String {
    uuid(source_id, KIND_ITEM, item_id)
}

/// Garmin writes device stamps as `2026-09-14T05:12:44.0` with no
/// offset, and the field name says GMT — the one place assuming UTC is
/// backed by the source itself.
fn garmin_stamp_to_iso(s: &str) -> Option<String> {
    let at = datalib_time::parse_with_assumed_utc(s).ok()?;
    Some(at.to_rfc3339())
}

fn day_iso(date: &str, day: &Day) -> Option<String> {
    day_start_iso(date, day.offset_secs?)
}

/// First and last.
type Span = (Option<String>, Option<String>);

/// The pages of one account.
pub struct Pages<'a> {
    pub source_id: &'a str,
    pub who: Who,
}

impl Pages<'_> {
    /// What every title after a dash says: the account holder's name, else
    /// the source's id.
    fn whose(&self) -> &str {
        let name = self.who.full_name.as_ref();
        let name = name.or(self.who.display_name.as_ref());
        name.map_or(self.source_id, String::as_str)
    }

    fn title(&self, what: &str) -> String {
        format!("{what} — {}", self.whose())
    }

    /// `node`, in `document`, whose words are `words`.
    fn node(
        &self,
        node: DataNodeRow,
        document: &str,
        words: String,
        (created_at, modified_at): Span,
        section: Section,
        order: OrderKey,
    ) -> Result<NodeParts> {
        // A device or a group is not something the account holder wrote.
        let theirs = node.kind != kinds::GARMIN_DEVICE && node.kind != PART;
        let row = DatalibNode::builder()
            .node(&node)
            .provider(Provider::Garmin)
            .source_label("Garmin")
            .created_at(created_at)
            .modified_at(modified_at)
            .author(self.who.full_name.clone().filter(|_| theirs))
            .words(words)
            .document_uuid(Some(document.to_string()));
        Ok(NodeParts {
            section: Some(section.at(order)),
            ..NodeParts::built(row, self.source_id, document)?
        })
    }

    /// The page `node`, of `items` things, that says `says` under its name.
    fn page(
        &self,
        node: DataNodeRow,
        items: i64,
        words: String,
        span: Span,
        says: Vec<Block>,
    ) -> Result<NodeParts> {
        let (uuid, title) = (node.uuid.clone(), node.name.clone().unwrap_or_default());
        let front = Front::new()
            .plain("document_uuid", &uuid)
            .plain("provider", Provider::Garmin)
            .name("name", &title)
            .text_if("created_at", span.0.as_deref());
        let h1 = Title {
            suffix: None,
            text: &title,
            document_uuid: Some(&uuid),
            source_url: None,
        };
        let says = std::iter::once(h1.block()).chain(says).collect();
        let (says, first) = (Section::says(Some(&uuid), says), OrderKey::position(0));
        let own = self.node(node, &uuid, words, span, says, first)?;
        Ok(NodeParts {
            document: Some(DocumentFacts {
                front,
                ..DocumentFacts::default()
            }),
            row: DatalibNode {
                is_document: true,
                item_count: Some(items),
                ..own.row
            },
            ..own
        })
    }

    /// The group `name` of `page`, which holds what has an order after its.
    fn group(&self, page: &DataNodeRow, key: &str, name: &str, nth: usize) -> Result<NodeParts> {
        let node = self.group_node(page, key, name, nth);
        let says = vec![heading(2, name)];
        let (words, section) = (row_words(&says), Section::says(Some(&node.uuid), says));
        let order = OrderKey::position(nth);
        self.node(node, &page.uuid, words, Span::default(), section, order)
    }

    fn group_node(&self, page: &DataNodeRow, key: &str, name: &str, nth: usize) -> DataNodeRow {
        let (kind, id) = (&page.upstream_entity_kind, &page.upstream_id);
        let of = [kind, id].map(|part| part.as_deref().unwrap_or_default());
        let id = Identity::mint(
            ID_NAMESPACE,
            self.source_id,
            None,
            KIND_PART,
            composite_key(&[of[0], of[1], key]),
            None,
        );
        let inside = Lineage::top().below(page);
        let sort_key = format!("{nth} {key}");
        parts::named(id, self.source_id, &inside, name, &sort_key)
    }

    /// A part of a page that is a record of the source's own.
    fn boxed(uuid: &str, says: Vec<Block>) -> Section {
        Section::in_box(uuid, format!("msg msg--garmin {PAGE_PART}"), says)
    }

    fn overview_node(&self) -> DataNodeRow {
        let uuid = document_uuid(self.source_id);
        DataNodeRow::new(&uuid, self.source_id, kinds::GARMIN_WEIGHT)
            .named(Some(self.title("Weight and devices")))
            .upstream(KIND_PAGE, self.source_id, None)
    }

    /// The overview, and its Devices group where there are any. `weighed` is
    /// oldest first.
    pub fn overview(&self, weighed: &[WeighIn], has_devices: bool) -> Result<Vec<NodeParts>> {
        let page = self.overview_node();
        let title = page.name.clone().unwrap_or_default();
        let mut words = format!("{title}\n{} weigh-ins", weighed.len());
        if let Some(w) = weighed.last() {
            let on = short_ts(w.timestamp_gmt_ms);
            let _ = write!(words, "\nlatest {:.1} kg on {on}", w.weight_kg);
        }
        let when = |w: Option<&WeighIn>| w.and_then(|w| iso(w.timestamp_gmt_ms));
        let span = (when(weighed.first()), when(weighed.last()));
        let devices = has_devices.then(|| self.group(&page, "devices", "Devices", 1));
        let says = weight(self.source_id, weighed);
        let own = self.page(page, weighed.len() as i64, words, span, says)?;
        Ok(devices.transpose()?.into_iter().chain([own]).collect())
    }

    pub fn device(&self, d: &Device) -> Result<NodeParts> {
        let page = self.overview_node();
        let devices = self.group_node(&page, "devices", "Devices", 1);
        let uuid = device_uuid(self.source_id, &d.id);
        let node = DataNodeRow::new(&uuid, self.source_id, kinds::GARMIN_DEVICE)
            .upstream(KIND_DEVICE, d.id.clone(), None)
            .under(&Lineage::top().below(&page).below(&devices));
        let synced = d.last_sync.as_deref();
        let said = synced.map_or(String::new(), |s| format!(" · last synced {s}"));
        let says = vec![heading(3, &d.name), note(format!("device {}{said}", d.id))];
        let words = format!("{} (device {})", d.name, d.id);
        let span = (synced.and_then(garmin_stamp_to_iso), None);
        let order = OrderKey::position(1).text(&d.id);
        let section = Self::boxed(&uuid, says);
        self.node(node, &page.uuid, words, span, section, order)
    }

    /// The page of each family that has a value on one of `days`, and the
    /// daily log's own node.
    pub fn of_days(&self, days: &Days) -> Result<Vec<NodeParts>> {
        let families = Family::ALL.into_iter();
        let pages = families.filter_map(|family| self.family(family, days).transpose());
        let mut out = pages.collect::<Result<Vec<_>>>()?;

        let page = self.daily_log_node();
        let title = page.name.clone().unwrap_or_default();
        let words = format!("{title}\n{} days", days.len());
        let end = |d: Option<(&String, &Day)>| d.and_then(|(date, day)| day_iso(date, day));
        let span = (end(days.first_key_value()), end(days.last_key_value()));
        let none = days.is_empty();
        let none = none.then(|| note("(no per-day metrics mirrored yet)"));
        let says = none.into_iter().collect();
        out.push(self.page(page, days.len() as i64, words, span, says)?);
        Ok(out)
    }

    fn family(&self, family: Family, days: &Days) -> Result<Option<NodeParts>> {
        let lines = days.iter();
        let mut lines = lines.filter_map(|(date, day)| {
            daily::family_line(family, day).map(|line| (date, day, line))
        });
        let Some(first) = lines.next() else {
            return Ok(None);
        };
        let first = (first.0, first.1, first.2);
        let mut count = 1;
        let last = lines.inspect(|_| count += 1).last();
        let (first, last) = ((first.0, first.1), last.unwrap_or(first));
        let (date, latest) = (last.0, &last.2);

        let uuid = metric_page_uuid(self.source_id, family);
        let title = self.title(family.title());
        let words = format!("{title}\n{date}: {latest}\n{count} days since {}", first.0);
        let node = DataNodeRow::new(&uuid, self.source_id, kinds::GARMIN_METRICS)
            .named(Some(title))
            .upstream(KIND_METRIC_PAGE, family.slug(), None);
        let on = Inline::Strong(vec![Inline::Time(date.to_string()), plain(":")]);
        let mut says = vec![Block::Para(vec![on, plain(format!(" {latest}"))])];
        let charts = time_series::family_charts(self.source_id, family, days);
        says.extend(charts.iter().map(|ids| time_series_chart(ids)));
        let shown = daily::TABLE_DAYS.min(count);
        says.push(heading(3, format!("Latest {shown} days")));
        says.push(daily::family_table(family, days));
        let span = (day_iso(first.0, first.1), day_iso(date, last.1));
        self.page(node, count as i64, words, span, says).map(Some)
    }

    fn daily_log_node(&self) -> DataNodeRow {
        let uuid = daily_log_uuid(self.source_id);
        DataNodeRow::new(&uuid, self.source_id, kinds::GARMIN_DAILY_LOG)
            .named(Some(self.title("Daily log")))
            .upstream(KIND_DAILY_LOG, self.source_id, None)
    }

    /// A day in the log, which has the newest first.
    pub fn day(&self, date: &str, day: &Day) -> Result<NodeParts> {
        let page = self.daily_log_node();
        let uuid = day_uuid(self.source_id, date);
        let node = DataNodeRow::new(&uuid, self.source_id, kinds::GARMIN_DAY)
            .upstream(KIND_DAY, date, None)
            .under(&Lineage::top().below(&page));
        let lines = Family::ALL.into_iter();
        let lines = lines.filter_map(|f| daily::family_line(f, day).map(|line| (f, line)));
        let lines: Vec<(Family, String)> = lines.collect();
        let mut words = vec![date.to_string()];
        words.extend(daily::headline(day));
        words.extend(lines.iter().map(|(_, line)| line.clone()));
        let each = lines.iter().map(|(family, line)| {
            let title = strong(format!("{}:", family.title()));
            vec![title, plain(format!(" {line}"))]
        });
        let on = Block::Heading(3, vec![Inline::Time(date.to_string())]);
        let section = Self::boxed(&uuid, vec![on, bullets(each.collect())]);
        let newest_first = -day_number(date).unwrap_or(0);
        let order = OrderKey::position(1).number(newest_first).text(date);
        let span = (day_iso(date, day), None);
        self.node(node, &page.uuid, words.join("\n"), span, section, order)
    }

    /// `device` is what the one it was recorded on is called.
    pub fn activity(&self, a: &Activity, device: Option<&str>) -> Result<NodeParts> {
        let uuid = activity_uuid(self.source_id, &a.id, a.start_gmt_ms());
        let node = DataNodeRow::new(&uuid, self.source_id, kinds::GARMIN_ACTIVITY)
            .named(Some(a.name()))
            .upstream(KIND_ACTIVITY, a.id.clone(), None);
        let chart = || time_series_chart(&time_series::activity_chart(self.source_id, &a.id));
        let mut says: Vec<Block> = a.fit_blake3.iter().map(|_| chart()).collect();
        says.push(activities::body(a, device));
        let span = (a.start_iso(), None);
        self.page(node, 1, activities::row_text(a), span, says)
    }

    fn records_node(&self) -> DataNodeRow {
        let uuid = listings_uuid(self.source_id);
        DataNodeRow::new(&uuid, self.source_id, kinds::GARMIN_RECORDS)
            .named(Some(self.title("Records and badges")))
            .upstream(KIND_LISTINGS, self.source_id, None)
    }

    /// The page of records and badges, and a group for each listing that
    /// one of its entries, whose kinds are `held`, is in.
    pub fn records(&self, held: &[&str]) -> Result<Vec<NodeParts>> {
        let page = self.records_node();
        let mut groups = Vec::new();
        for (nth, (kind, name, _)) in records::KINDS.iter().enumerate() {
            if held.contains(kind) {
                groups.push(self.group(&page, kind, name, nth + 1)?);
            }
        }
        let title = page.name.clone().unwrap_or_default();
        let words = format!("{title}\n{} entries", held.len());
        let none = "(no records, badges, gear, workouts or goals mirrored yet)";
        let says = held.is_empty().then(|| note(none)).into_iter().collect();
        let own = self.page(page, held.len() as i64, words, Span::default(), says)?;
        groups.insert(0, own);
        Ok(groups)
    }

    /// An entry on it; none of a listing that has no name here. `set_in` is
    /// what the activity a record was set in is called.
    pub fn record(&self, item: &Item, set_in: Option<&str>) -> Result<Option<NodeParts>> {
        let mut listings = records::KINDS.iter().enumerate();
        let Some((nth, (key, listing, kind))) = listings.find(|(_, l)| l.0 == item.kind) else {
            return Ok(None);
        };
        let page = self.records_node();
        let group = self.group_node(&page, key, listing, nth + 1);
        let uuid = item_uuid(self.source_id, &item.id);
        let node = DataNodeRow::new(&uuid, self.source_id, *kind)
            .upstream(KIND_ITEM, item.id.clone(), None)
            .under(&Lineage::top().below(&page).below(&group));
        let (name, said) = item.line(set_in);
        let mut line = vec![strong(&name)];
        line.extend((!said.is_empty()).then(|| plain(format!(" · {said}"))));
        let section = Self::boxed(&uuid, vec![Block::Para(line)]);
        let order = OrderKey::position(nth + 1).text(&item.id);
        let (words, span) = (format!("{name}\n{said}"), (item.created_at(), None));
        let node = self.node(node, &page.uuid, words, span, section, order)?;
        Ok(Some(node))
    }
}

fn weight(source_id: &str, weighed: &[WeighIn]) -> Vec<Block> {
    let mut out = vec![heading(2, "Weight")];
    let (Some(first), Some(latest)) = (weighed.first(), weighed.last()) else {
        out.push(note("(no weigh-ins mirrored yet)"));
        return out;
    };
    let fat = latest.body_fat_pct;
    let fat = fat.map_or(String::new(), |f| format!(" · {f:.1} % body fat"));
    out.push(Block::Para(vec![
        strong(format!("{:.1} kg", latest.weight_kg)),
        plain(" on "),
        stamp(latest.timestamp_gmt_ms),
        plain(format!(" · {} weigh-ins since ", weighed.len())),
        stamp(first.timestamp_gmt_ms),
        plain(format!("{fat}.")),
    ]));
    out.push(time_series_chart(&time_series::weight_chart(source_id)));
    let shown = TABLE_ROWS.min(weighed.len());
    out.push(heading(3, format!("Latest {shown} weigh-ins")));
    let header = ["When", "kg", "BMI", "Body fat", "Source"].map(|h| vec![plain(h)]);
    let mut rows = vec![header.to_vec()];
    for w in weighed.iter().rev().take(TABLE_ROWS) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::section::join;

    /// A device's name and a weigh-in's source come from Garmin's API;
    /// on the page they are text.
    #[test]
    fn a_device_and_a_weigh_in_in_markup_render_escaped() {
        let pages = Pages {
            source_id: "garmin",
            who: Who::default(),
        };
        let weighed = WeighIn {
            timestamp_gmt_ms: 12442118400000,
            weight_kg: 80.0,
            bmi: None,
            body_fat_pct: None,
            source_type: Some("<b>scale</b> | x".into()),
        };
        let device = pages.device(&Device {
            id: "<i>1</i>".into(),
            name: "<script>x</script> & co".into(),
            last_sync: None,
        });
        let device = join(&[device.unwrap().section.unwrap()]);
        assert!(
            device.contains("### &lt;script&gt;x&lt;/script&gt; &amp; co\n"),
            "{device}"
        );
        assert!(device.contains("*device &lt;i&gt;1&lt;/i&gt;*"), "{device}");
        let page = pages.overview(&[weighed], false).unwrap().remove(0);
        let page = join(&[page.section.unwrap()]);
        assert!(
            page.contains("| &lt;b&gt;scale&lt;/b&gt; \\| x |"),
            "{page}"
        );
    }

    #[test]
    fn page_ids_are_source_scoped_and_device_ids_are_garmins() {
        assert_ne!(document_uuid("garmin"), document_uuid("garmin-2"));
        assert_ne!(device_uuid("g", "1"), device_uuid("g", "2"));
        assert_ne!(document_uuid("1"), device_uuid("1", "1"));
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
