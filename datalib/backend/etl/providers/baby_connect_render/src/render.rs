//! A child, the days that have an entry of theirs, and the entries, each a
//! node made alone: a child is one document, with every entry logged for
//! them under its day, who logged it and the note typed with it.
//! TRANSLATE.md says what becomes what.

use anyhow::Result;
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{
    em, joined, name, para, strong, text as plain, typed, Block, Inline,
};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::indexed_markdown::DocumentSum;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::parts;
use datalib_etl_render::section::{msg_class, Section};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::problems::{Problem, ProblemRow, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_time::{IsoOffsetTimestamp, NamedZone};
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use serde_json::Value;

use crate::categories;
use crate::ids;
use crate::kinds::{of_category, CHILD};

const SOURCE_LABEL: &str = "Baby Connect";

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// An id Baby Connect sends as a number, or as a string.
pub fn id_of(v: &Value, k: &str) -> Option<String> {
    match v.get(k)? {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// When an entry was logged for: its day (`Pdt`) and its clock time
/// (`Utm`, `HHMM`), a reading with no zone.
pub fn wall_clock(entry: &Value) -> Option<DateTime> {
    let pdt = entry.get("Pdt")?.as_u64()?;
    let utm = entry.get("Utm").and_then(Value::as_u64).unwrap_or(0);
    let day = Date::new(
        i16::try_from(2000 + pdt / 10000).ok()?,
        (pdt / 100 % 100) as i8,
        (pdt % 100) as i8,
    )
    .ok()?;
    let time = Time::new(i8::try_from(utm / 100).ok()?, (utm % 100) as i8, 0, 0).ok()?;
    Some(day.to_datetime(time))
}

/// The moment a clock reading names in `zone`. In the hour the clocks
/// go back it is the first of the two; in a span they skip, the reading
/// as far past it as the clocks jumped, which is what the clock on the
/// wall showed.
pub fn in_zone(wall: &DateTime, zone: &NamedZone) -> Option<IsoOffsetTimestamp> {
    zone.from_local(*wall)
        .compatible()
        .ok()
        .map(|at| zone.at(at))
}

/// An entry's time. With no zone the reading is taken as UTC and written
/// `Z`, the clock unknown.
fn entry_time(entry: &Value, zone: Option<&NamedZone>) -> Option<String> {
    let wall = wall_clock(entry)?;
    match zone {
        Some(zone) => Some(in_zone(&wall, zone)?.to_rfc3339_secs()),
        None => {
            let at = Offset::UTC.to_timestamp(wall).ok()?;
            Some(IsoOffsetTimestamp::from_timestamp(at).to_rfc9557_secs())
        }
    }
}

/// Whoever logged an entry, as the day's answers named them.
pub struct Person {
    name: String,
    handle: Option<Handle>,
}

impl Person {
    /// The one with this id, whose row, where there is one, is `user`.
    pub fn of(id: &str, user: Option<&Value>) -> Self {
        let handle = user.and_then(|u| str_of(u, "Email"));
        let handle = handle.and_then(Handle::email);
        let named = user.and_then(|u| str_of(u, "Name")).map(String::from);
        let named = named.or_else(|| handle.as_ref().map(|h| h.value().to_string()));
        Person {
            name: named.unwrap_or_else(|| format!("Baby Connect user {id}")),
            handle,
        }
    }
}

/// The entries of one account, and the zone their clocks are in.
pub struct Account {
    pub source_id: String,
    pub zone: Option<NamedZone>,
}

impl Account {
    pub fn kid_uuid(&self, kid: &str) -> String {
        ids::kid(&self.source_id, kid).uuid
    }

    /// A child: both a place and what is read together, as a chat is.
    fn kid_node(&self, kid: &str) -> DataNodeRow {
        DataNodeRow::new(self.kid_uuid(kid), &self.source_id, CHILD)
            .upstream(ids::KIND_KID, kid, None)
            .place()
            .under(&Lineage::top())
    }

    /// One of a child's days; `day` is empty for what has no date.
    fn day_node(&self, kid: &str, day: &str) -> DataNodeRow {
        let (key, name, sort_key) = match day {
            "" => ("undated", "Undated", "0 undated"),
            day => (day, day, day),
        };
        let id = ids::part(&self.source_id, kid, &["day", key]);
        let in_kid = Lineage::top().below(&self.kid_node(kid));
        parts::named(id, &self.source_id, &in_kid, name, sort_key)
    }

    /// `node`, which says `says`, on the page of `kid`.
    fn on_page(
        &self,
        kid: &str,
        node: &DataNodeRow,
        (says, order): (Section, OrderKey),
        rest: impl FnOnce(DatalibNodeBuilder) -> DatalibNodeBuilder,
    ) -> Result<NodeParts> {
        let row = DatalibNode::builder()
            .node(node)
            .provider(Provider::BabyConnect)
            .source_label(SOURCE_LABEL)
            .document_uuid(Some(self.kid_uuid(kid)));
        Ok(NodeParts {
            section: Some(says.at(order)),
            ..NodeParts::of(DatalibNode {
                source_id: Some(self.source_id.clone()),
                ..rest(row).build()?
            })
        })
    }

    /// The document of the child `kid`, whose row, where there is one, is
    /// `known`, and whose entries add up to `held`.
    pub fn kid(&self, kid: &str, known: Option<&Value>, held: &DocumentSum) -> Result<NodeParts> {
        let title = known.and_then(|k| str_of(k, "Name")).map(String::from);
        let title = title.unwrap_or_else(|| format!("Child {kid}"));
        let node = self.kid_node(kid).named(Some(title.clone()));
        let uuid = node.uuid.clone();
        let h1 = Title {
            text: &title,
            suffix: None,
            document_uuid: Some(&uuid),
            source_url: None,
        };
        let mut says = vec![h1.block()];
        if self.zone.is_none() {
            says.push(Block::Para(vec![em(
                "Baby Connect keeps no time zone and this source names none (time_zone), so \
                 these times are read as UTC.",
            )]));
        }
        let says = Section::says(Some(&uuid), says);
        let own = self.on_page(kid, &node, (says, OrderKey::position(0)), |row| {
            row.is_document(true)
                .item_count(Some(held.item_count))
                .created_at(held.first.clone())
                .modified_at(held.last.clone())
                .words(title.clone())
        })?;
        let front = Front::new()
            .name("name", &title)
            .plain("provider", Provider::BabyConnect)
            .text("source_label", SOURCE_LABEL)
            .plain("document_uuid", &uuid)
            .text("kid_id", kid);
        let assumed = self.zone.is_none().then(|| self.assumed_utc(&uuid));
        Ok(NodeParts {
            document: Some(DocumentFacts {
                front,
                ..DocumentFacts::default()
            }),
            problems: assumed.into_iter().collect(),
            ..own
        })
    }

    fn assumed_utc(&self, uuid: &str) -> ProblemRow {
        ProblemRow::new(
            &self.source_id,
            Stage::Render,
            Scope::Markdown(uuid),
            Some(uuid),
            Severity::Warning,
            Problem::lossy_explained(
                "entry_time_assumed_utc",
                Some("created_at".to_string()),
                "Baby Connect keeps an entry's time with no zone and the source names none \
                 (`time_zone`), so its times are read as UTC",
            ),
        )
    }

    pub fn day(&self, kid: &str, day: &str) -> Result<NodeParts> {
        let node = self.day_node(kid, day);
        let words = node.name.clone().unwrap_or_default();
        let heading = match day {
            "" => plain(&words),
            day => Inline::Time(day.to_string()),
        };
        let says = vec![Block::Heading(2, vec![heading])];
        let says = Section::says(Some(&node.uuid), says);
        let order = OrderKey::position(1).text(day);
        self.on_page(kid, &node, (says, order), |row| row.words(words))
    }

    /// The entry `id`, that `by` logged for `kid` on `day`.
    pub fn entry(
        &self,
        id: &str,
        e: &Value,
        by: Option<Person>,
        kid: &str,
        day: &str,
    ) -> Result<NodeParts> {
        let at = entry_time(e, self.zone.as_ref());
        let known = ids::entry(&self.source_id, id, at.as_deref());
        let cat = e.get("Cat").and_then(Value::as_i64);
        let (text, note) = (str_of(e, "Txt"), str_of(e, "n"));

        let line = at.iter().map(|at| Inline::Time(at.clone()));
        let line = line.chain([strong(categories::name(cat))]);
        let line = line.chain(by.iter().map(|p| name(&p.name)));
        let line = joined(line.map(|run| vec![run]), plain(" · "));
        let mut says = vec![Block::Para(line)];
        says.extend(text.map(para));
        says.extend(note.map(|n| Block::Quote(typed(n))));
        let class = msg_class(Provider::BabyConnect, &["baby-connect-entry"]);
        let says = Section::in_box(&known.uuid, class, says);

        let in_day = Lineage::top().below(&self.kid_node(kid));
        let node = DataNodeRow::new(known.uuid, &self.source_id, of_category(cat))
            .upstream(known.entity_kind, known.natural_key, None)
            .under(&in_day.below(&self.day_node(kid, day)));
        let time = wall_clock(e).map(|w| w.time().to_string());
        let order = OrderKey::position(1).text(day);
        let order = order.text(&time.unwrap_or_default()).text(id);
        let (by, handle) = by.map(|p| (p.name, p.handle)).unzip();
        self.on_page(kid, &node, (says, order), |row| {
            row.item_count(Some(1))
                .created_at(at)
                .author(by)
                .author_handle(handle.flatten().map(|h| h.as_str().to_string()))
                .words(text.into_iter().chain(note).collect::<Vec<_>>().join("\n"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn la() -> NamedZone {
        NamedZone::get("America/Los_Angeles").unwrap()
    }

    #[test]
    fn a_clock_reading_takes_the_zones_offset_on_its_date() {
        let winter = wall_clock(&json!({"Pdt": 140119, "Utm": 210})).unwrap();
        assert_eq!(
            in_zone(&winter, &la()).unwrap().to_rfc3339_secs(),
            "2014-01-19T02:10:00-08:00"
        );
        let summer = wall_clock(&json!({"Pdt": 140719, "Utm": 1430})).unwrap();
        assert_eq!(
            in_zone(&summer, &la()).unwrap().to_rfc3339_secs(),
            "2014-07-19T14:30:00-07:00"
        );
    }

    /// 2:30 on the night the clocks spring forward never happened; a
    /// parent logging then read 3:30 on the wall.
    #[test]
    fn a_reading_in_the_skipped_hour_moves_past_it() {
        let skipped = wall_clock(&json!({"Pdt": 140309, "Utm": 230})).unwrap();
        assert_eq!(
            in_zone(&skipped, &la()).unwrap().to_rfc3339_secs(),
            "2014-03-09T03:30:00-07:00"
        );
    }

    /// Lord Howe Island's clocks skip half an hour, 02:00 to 02:30: a
    /// reading of 2:15 that night is 2:45 on the wall, not 3:15.
    #[test]
    fn a_reading_in_a_skipped_half_hour_moves_past_it_by_half_an_hour() {
        let skipped = wall_clock(&json!({"Pdt": 141005, "Utm": 215})).unwrap();
        let lord_howe = NamedZone::get("Australia/Lord_Howe").unwrap();
        assert_eq!(
            in_zone(&skipped, &lord_howe).unwrap().to_rfc3339_secs(),
            "2014-10-05T02:45:00+11:00"
        );
    }

    #[test]
    fn with_no_zone_a_time_says_its_clock_is_unknown() {
        let at = entry_time(&json!({"Pdt": 140119, "Utm": 210}), None).unwrap();
        assert_eq!(at, "2014-01-19T02:10:00Z");
        assert_eq!(wall_clock(&json!({"Pdt": 141319})), None);
    }
}
