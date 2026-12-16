//! One document per child: the days in order, every entry logged for the
//! child under its day, with who logged it and the note typed with it. A
//! node for the child and for each entry. Months are a grouping a
//! search chooses, not a document.
//! TRANSLATE.md says what becomes what.

use std::collections::BTreeMap;

use datalib_etl_render::blocks::{
    em, joined, name, para, strong, text as plain, typed, words, Block, Inline,
};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::Inputs;
use datalib_etl_render::parts;
use datalib_etl_render::section::{msg_class, Section};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_time::{IsoOffsetTimestamp, NamedZone};
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use serde_json::Value;

use crate::categories;
use crate::ids;
use crate::store::{id_of, str_of, Store};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 4;

const SOURCE_LABEL: &str = "Baby Connect";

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
struct Person {
    name: String,
    handle: Option<Handle>,
}

fn person(store: &Store, inputs: &Inputs, by: Option<String>) -> Option<Person> {
    let by = by?;
    inputs.read("users", &by);
    let Some(u) = store.users.get(&by) else {
        return Some(Person {
            name: format!("Baby Connect user {by}"),
            handle: None,
        });
    };
    let handle = str_of(u, "Email").and_then(Handle::email);
    let name = str_of(u, "Name")
        .map(String::from)
        .or_else(|| handle.as_ref().map(|h| h.value().to_string()))
        .unwrap_or_else(|| format!("Baby Connect user {by}"));
    Some(Person { name, handle })
}

/// One child's document: what the store holds of them. `inputs` gets
/// every raw row it read.
pub fn build(
    source_id: &str,
    store: &Store,
    kid: &str,
    zone: Option<&NamedZone>,
    inputs: &Inputs,
) -> RenderedDocument {
    inputs.read("kids", kid);
    let kid_row = store.kids.get(kid);
    let kid_name = kid_row
        .and_then(|k| str_of(k, "Name"))
        .map(String::from)
        .unwrap_or_else(|| format!("Child {kid}"));
    let id = ids::kid(source_id, kid);
    let title = kid_name.clone();
    let front = front(&id, &title, kid);

    let mut entries: Vec<(&String, &Value)> = store
        .entries
        .iter()
        .filter(|(_, e)| id_of(e, "Kid").as_deref() == Some(kid))
        .collect();
    entries.sort_by_key(|(id, e)| (wall_clock(e), id.to_string()));

    // The child is both the place and what is read together, as a chat is.
    let kid_node = DataNodeRow::new(id.uuid.clone(), source_id, crate::kinds::CHILD)
        .named(Some(kid_name.clone()))
        .upstream(ids::KIND_KID, kid, None)
        .place()
        .under(&Lineage::top());
    let in_kid = Lineage::top().below(&kid_node);
    let opening = parts::opening(ids::part(source_id, kid, &["opening"]), source_id, &in_kid);
    let opening_says = head(&id, &title, zone);

    let mut out = Out {
        source_id,
        doc: &id,
        at: in_kid.clone(),
        sections: vec![Section::says(Some(&opening.uuid), opening_says.clone())],
        composed: vec![(opening, words(&opening_says).text)],
        rows: Vec::new(),
        problems: Vec::new(),
        stamps: Vec::new(),
    };
    if zone.is_none() {
        out.problems.push(assumed_utc(source_id, &id.uuid));
    }
    let mut by_day: BTreeMap<Option<Date>, Vec<(&String, &Value)>> = BTreeMap::new();
    for (eid, e) in entries {
        inputs.read("entries", eid);
        by_day
            .entry(wall_clock(e).map(|w| w.date()))
            .or_default()
            .push((eid, e));
    }
    for (day, list) in by_day {
        let (heading, key, name, sort_key) = match day {
            Some(d) => {
                let d = d.to_string();
                (Inline::Time(d.clone()), d.clone(), d.clone(), d)
            }
            None => (
                plain("Undated"),
                "undated".to_string(),
                "Undated".to_string(),
                "0 undated".to_string(),
            ),
        };
        let day_id = ids::part(source_id, kid, &["day", &key]);
        let node = parts::named(day_id, source_id, &in_kid, &name, &sort_key);
        out.at = in_kid.below(&node);
        out.sections.push(Section::says(
            Some(&node.uuid),
            vec![Block::Heading(2, vec![heading])],
        ));
        out.composed.push((node, name));
        for (eid, e) in list {
            let who = person(store, inputs, id_of(e, "By"));
            out.entry(eid, e, who, zone);
        }
    }

    let Out {
        sections,
        mut rows,
        composed,
        mut problems,
        stamps,
        ..
    } = out;
    let items = rows.len() as i64;
    for (node, words) in composed {
        rows.extend(
            DatalibNode::builder()
                .node(&node)
                .provider(Provider::BabyConnect)
                .source_label(SOURCE_LABEL)
                .words(words)
                .document_uuid(Some(id.uuid.clone()))
                .build_or_record(source_id, &id.natural_key, RENDER_VERSION, &mut problems),
        );
    }
    let created = stamps.iter().min().cloned();
    let modified = stamps.iter().max().cloned();
    let doc_row = DatalibNode::builder()
        .node(&kid_node)
        .provider(Provider::BabyConnect)
        .source_label(SOURCE_LABEL)
        .is_document(true)
        .item_count(Some(items))
        .created_at(created)
        .modified_at(modified)
        .words(title.clone())
        .document_uuid(Some(id.uuid.clone()))
        .build_or_record(source_id, &id.natural_key, RENDER_VERSION, &mut problems);
    rows.splice(0..0, doc_row);
    RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: id.uuid.clone(),
        source_id: source_id.to_string(),
        render_unit_key: Some(kid.to_string()),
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
    }
}

fn front(id: &Identity, title: &str, kid: &str) -> Front {
    Front::new()
        .name("name", title)
        .plain("provider", Provider::BabyConnect)
        .text("source_label", SOURCE_LABEL)
        .plain("document_uuid", &id.uuid)
        .text("kid_id", kid)
}

fn head(id: &Identity, title: &str, zone: Option<&NamedZone>) -> Vec<Block> {
    let title = Title {
        text: title,
        suffix: None,
        document_uuid: Some(&id.uuid),
        source_url: None,
    };
    let mut says = vec![title.block()];
    if zone.is_none() {
        says.push(Block::Para(vec![em(
            "Baby Connect keeps no time zone and this source names none (time_zone), so \
             these times are read as UTC.",
        )]));
    }
    says
}

fn assumed_utc(source_id: &str, uuid: &str) -> ProblemRow {
    ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Markdown(uuid),
        Some(uuid),
        Outcome::Nulled,
        Problem::lossy_explained(
            "entry_time_assumed_utc",
            Some("created_at".to_string()),
            "Baby Connect keeps an entry's time with no zone and the source names none \
             (`time_zone`), so its times are read as UTC",
        )
        .severity(Severity::Warning),
        Some(RENDER_VERSION),
    )
}

struct Out<'a> {
    source_id: &'a str,
    doc: &'a Identity,
    /// Where the next entry sits: in its day.
    at: Lineage,
    sections: Vec<Section>,
    /// The nodes Datalib composes, the opening and each day, with their
    /// search words.
    composed: Vec<(DataNodeRow, String)>,
    /// The entries'.
    rows: Vec<DatalibNode>,
    problems: Vec<ProblemRow>,
    /// Every entry's stamp, for the document row's span.
    stamps: Vec<String>,
}

impl Out<'_> {
    fn entry(&mut self, entry_id: &str, e: &Value, who: Option<Person>, zone: Option<&NamedZone>) {
        let at = entry_time(e, zone);
        let id = ids::entry(self.source_id, entry_id, at.as_deref());
        if let Some(at) = &at {
            self.stamps.push(at.clone());
        }
        let cat = e.get("Cat").and_then(Value::as_i64);
        let category = categories::name(cat);
        let text = str_of(e, "Txt");
        let note = str_of(e, "n");

        let line = at
            .iter()
            .map(|at| Inline::Time(at.clone()))
            .chain([strong(category)])
            .chain(who.iter().map(|p| name(&p.name)));
        let line = joined(line.map(|run| vec![run]), plain(" · "));
        let mut says = vec![Block::Para(line)];
        says.extend(text.map(para));
        says.extend(note.map(|n| Block::Quote(typed(n))));
        self.sections.push(Section::in_box(
            &id.uuid,
            msg_class(Provider::BabyConnect, &["baby-connect-entry"]),
            says,
        ));

        let body = [text, note]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n");
        let index = self.rows.len() as i64;
        let built = DatalibNode::builder()
            .uuid(id.uuid.clone())
            .provider(Provider::BabyConnect)
            .kind(crate::kinds::of_category(cat))
            .source_label(SOURCE_LABEL)
            .item_count(Some(1))
            .created_at(at)
            .author(who.as_ref().map(|p| p.name.clone()))
            .author_handle(who.and_then(|p| p.handle).map(|h| h.as_str().to_string()))
            .message_index(Some(index))
            .words(body)
            .upstream_id(Some(id.natural_key.clone()))
            .upstream_entity_kind(Some(id.entity_kind.to_string()))
            .document_uuid(Some(self.doc.uuid.clone()))
            .lineage(&self.at)
            .build_or_record(self.source_id, entry_id, RENDER_VERSION, &mut self.problems);
        self.rows.extend(built);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::section::join;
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

    fn store() -> Store {
        let mut s = Store::default();
        s.kids.insert(
            "11".into(),
            json!({"Id": 11, "Name": "Wesley", "BDay": "10/12/2048"}),
        );
        s.users.insert(
            "7".into(),
            json!({"Id": 7, "Name": "Beverly Crusher", "Email": "beverly@enterprise.test"}),
        );
        s.entries.insert(
            "2".into(),
            json!({"Id": 2, "Kid": 11, "Pdt": 481013, "Utm": 905, "Cat": 2600, "By": 7,
                   "Txt": "Diary", "n": "He grabbed Jack's finger.\nJack says he has an engineer's grip."}),
        );
        s.entries.insert(
            "1".into(),
            json!({"Id": 1, "Kid": 11, "Pdt": 481012, "Utm": 210, "Cat": 352, "By": 7,
                   "Txt": "Wesley nursed (left) for 15 min"}),
        );
        s.entries.insert(
            "3".into(),
            json!({"Id": 3, "Kid": 12, "Pdt": 481012, "Utm": 300, "Cat": 402, "By": 7,
                   "Txt": "Another child's diaper"}),
        );
        s
    }

    /// A child is one document holding all their entries, across months,
    /// in time order; the child is its one place, read together, and each
    /// day is a node in it holding that day's entries.
    #[test]
    fn a_child_holds_their_entries_in_time_order_with_their_notes() {
        let mut s = store();
        s.entries.insert(
            "4".into(),
            json!({"Id": 4, "Kid": 11, "Pdt": 481104, "Utm": 800, "Cat": 2600, "By": 7,
                   "Txt": "Diary", "n": "First word: warp."}),
        );
        let doc = build("bc", &s, "11", Some(&la()), &Inputs::default());
        let md = join(&doc.sections);
        assert!(md.contains("Wesley"), "{md}");
        assert!(
            md.find("grabbed").unwrap() < md.find("First word").unwrap(),
            "{md}"
        );
        let node = doc.rows.iter().find(|r| r.is_document).unwrap();
        assert!(node.is_place, "{node:?}");
        assert_eq!(node.uuid, doc.document_uuid);
        assert_eq!(doc.render_unit_key.as_deref(), Some("11"));
        let composed = |r: &&DatalibNode| ["Opening", "Part"].contains(&r.kind.as_str());
        let days: Vec<&DatalibNode> = doc.rows.iter().filter(|r| r.kind == "Part").collect();
        let days_named: Vec<Option<&str>> = days.iter().map(|d| d.name.as_deref()).collect();
        assert_eq!(
            days_named,
            [Some("2048-10-12"), Some("2048-10-13"), Some("2048-11-04")]
        );
        assert!(days
            .iter()
            .all(|d| d.parent_uuid.as_deref() == Some(doc.document_uuid.as_str())));
        let in_day = |r: &DatalibNode| days.iter().any(|d| r.parent_uuid.as_ref() == Some(&d.uuid));
        assert!(doc
            .rows
            .iter()
            .filter(|r| !r.is_document && !composed(r))
            .all(in_day));
        let nursed = md.find("nursed").unwrap();
        let diary = md.find("grabbed").unwrap();
        assert!(nursed < diary, "{md}");
        assert!(
            md.contains("> Jack says he has an engineer's grip."),
            "{md}"
        );
        assert!(!md.contains("Another child"), "{md}");
        assert!(md.contains("2048-10-12T02:10:00-07:00"), "{md}");

        assert_eq!(doc.rows.iter().filter(|r| r.is_document).count(), 1);
        let entry_rows: Vec<&DatalibNode> = doc
            .rows
            .iter()
            .filter(|r| !r.is_document && !composed(r))
            .collect();
        assert_eq!(entry_rows.len(), 3);
        assert_eq!(entry_rows[0].kind, "Nursing");
        assert_eq!(entry_rows[1].kind, "Diary");
        assert!(
            entry_rows[1].preview.contains("engineer's grip"),
            "{}",
            entry_rows[1].preview
        );
        assert_eq!(entry_rows[1].author.as_deref(), Some("Beverly Crusher"));
        assert_eq!(
            entry_rows[1].author_handle.as_deref(),
            Some("email:beverly@enterprise.test")
        );
        assert!(doc.problems.is_empty(), "{:?}", doc.problems);
    }

    #[test]
    fn a_child_with_no_zone_says_their_times_are_read_as_utc() {
        let doc = build("bc", &store(), "11", None, &Inputs::default());
        assert_eq!(doc.problems.len(), 1);
        assert!(join(&doc.sections).contains("read as UTC"));
    }
}
