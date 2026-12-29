//! An export record as facts, each field beside its name in words. The
//! walk knows Facebook's wrappers (`label_values`, `data[]`, `…_v2`) and
//! no file's own fields, so what Facebook adds to a record shows as soon
//! as it is exported.

use datalib_etl_doc_common::record_page::linked;
use datalib_etl_doc_common::{Block, Inline, Marks, Table};
use datalib_etl_render::blocks;
use datalib_time::IsoOffsetTimestamp;
use serde_json::{Map, Value};

use crate::common::{str_field, strip_mentions};

/// A list or a table longer than this is folded away under its name.
const LISTED_INLINE: usize = 12;
/// A section with more fields than this is a table under its own name,
/// rather than the name before each.
const SECTION_FIELDS: usize = 6;
/// A list of records with no more fields than this is a table.
const TABLE_COLUMNS: usize = 8;

/// What a record says, in the order it says it.
#[derive(Default)]
pub struct Facts<'a> {
    pub facts: Vec<Fact>,
    /// Its long lists and its tables, each under its name.
    blocks: Vec<Block>,
    /// The `media` objects in it, whose files the caller draws.
    pub media: Vec<&'a Value>,
    /// The export names a field it gives no value.
    pub leaves_out: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    pub name: String,
    pub said: Vec<Inline>,
}

/// Fields that only wrap others: their name says nothing of what is in
/// them.
const WRAPPERS: &[&str] = &[
    "attachments",
    "data",
    "exif_data",
    "label_values",
    "media_metadata",
    "photo_metadata",
    "video_metadata",
];

/// Facebook's number for a record, which names nothing a reader can look
/// up.
const FBID: &str = "fbid";

/// What a field whose name says it is a browser's cookie is drawn as: it
/// signs in to the account, and a page is searched, exported and embedded.
const COOKIE_SAID: &str = "kept in the raw store, not shown here";

impl<'a> Facts<'a> {
    /// Of `record`, but its fields in `drawn`, which are drawn elsewhere.
    pub fn of(record: &'a Value, drawn: &[&str]) -> Self {
        let mut out = Facts::default();
        out.object("", record, drawn);
        let mut once: Vec<Fact> = Vec::new();
        for fact in std::mem::take(&mut out.facts) {
            if !once.contains(&fact) {
                once.push(fact);
            }
        }
        out.facts = once;
        out
    }

    /// The facts as a table, then the lists and the tables.
    pub fn drawn(self) -> Vec<Block> {
        let rows: Vec<_> = self
            .facts
            .into_iter()
            .map(|f| vec![cell(vec![Inline::plain(&f.name)]), cell(f.said)])
            .collect();
        let facts = (!rows.is_empty()).then_some(Block::Table(Table { header: None, rows }));
        facts.into_iter().chain(self.blocks).collect()
    }

    fn fact(&mut self, name: &str, said: Inline) {
        self.facts.push(Fact {
            name: name.to_string(),
            said: vec![said],
        });
    }

    /// `value`, the field `key`, under `name`.
    fn value(&mut self, name: &str, key: &str, value: &'a Value) {
        if is_cookie(name) && !value.is_null() {
            return self.fact(name, Inline::plain(COOKIE_SAID));
        }
        match value {
            Value::Null => self.leaves_out = true,
            Value::Bool(b) => self.fact(name, Inline::plain(if *b { "yes" } else { "no" })),
            Value::Number(n) if is_time(key) => {
                if let Some(at) = n.as_i64().and_then(time) {
                    self.fact(name, Inline::Time(at));
                }
            }
            Value::Number(n) => self.fact(name, Inline::plain(&n.to_string())),
            Value::String(s) if s.trim().is_empty() => {}
            Value::String(s) => self.fact(name, words(s)),
            Value::Array(items) => self.list(name, items),
            Value::Object(_) if is_entry(value) => self.entry(name, value),
            Value::Object(_) => self.object(name, value, &[]),
        }
    }

    fn object(&mut self, name: &str, object: &'a Value, drawn: &[&str]) {
        let Some(fields) = object.as_object() else {
            return self.value(name, "", object);
        };
        if let Some(day) = day(fields) {
            return self.fact(name, Inline::Time(day));
        }
        if let Some(place) = coordinates(fields) {
            return self.fact(name, Inline::Page(place));
        }
        let is_media = media_uri(object).is_some();
        if is_media {
            self.media.push(object);
        }
        for (key, value) in fields {
            let apart = drawn.contains(&key.as_str()) || key == FBID || (is_media && key == "uri");
            if apart {
                continue;
            }
            // `{"profile_v2": {…}}`: the record itself, in its wrapper.
            let wraps_all = fields.len() == 1 && value.is_object() && unversioned(key) != key;
            if wraps_all || WRAPPERS.contains(&key.as_str()) {
                self.value(name, key, value);
            } else {
                self.value(&under(name, &in_words(key)), key, value);
            }
        }
    }

    /// One of `label_values`: a `label`, or a section's `title`, and what
    /// it holds.
    fn entry(&mut self, name: &str, entry: &'a Value) {
        let label = ["label", "title"]
            .iter()
            .find_map(|key| str_field(entry, key))
            .unwrap_or_default();
        let name = &under(name, label);
        let held = self.held();
        for (key, value) in entry.as_object().into_iter().flatten() {
            match (key.as_str(), value) {
                ("label" | "title", _) => {}
                ("href", _) if str_field(entry, "value").is_some() => {}
                ("value", Value::String(s)) if !s.trim().is_empty() => {
                    match str_field(entry, "href") {
                        Some(href) if !is_cookie(name) => self.fact(name, linked(s, href)),
                        _ => self.value(name, label, value),
                    }
                }
                ("value" | "timestamp_value" | "dict" | "vec" | "media" | "href", _) => {
                    self.value(name, key, value);
                }
                _ => self.value(&under(name, &in_words(key)), key, value),
            }
        }
        self.leaves_out |= self.held() == held;
    }

    fn held(&self) -> usize {
        self.facts.len() + self.blocks.len() + self.media.len()
    }

    fn list(&mut self, name: &str, items: &'a [Value]) {
        let each_named = items.iter().all(|i| {
            is_entry(i) && (str_field(i, "label").or_else(|| str_field(i, "title"))).is_some()
        });
        if name.is_empty() {
            return self.each(name, items);
        }
        if items.len() == 1 || each_named {
            let mut section = Facts::default();
            section.each("", items);
            if section.facts.len() <= SECTION_FIELDS {
                return self.each(name, items);
            }
            self.media.append(&mut section.media);
            self.leaves_out |= section.leaves_out;
            self.blocks.push(under_name(name));
            return self.blocks.extend(section.drawn());
        }
        let rows: Vec<Facts<'a>> = items
            .iter()
            .map(|item| {
                let mut row = Facts::default();
                row.value("", "", item);
                row
            })
            .collect();
        if rows
            .iter()
            .any(|r| !r.blocks.is_empty() || !r.media.is_empty())
        {
            return self.each(name, items);
        }
        let mut columns: Vec<&str> = Vec::new();
        for fact in rows.iter().flat_map(|r| &r.facts) {
            if !columns.contains(&fact.name.as_str()) {
                columns.push(&fact.name);
            }
        }
        let said = |row: &Facts<'a>, column: &str| {
            let facts = row.facts.iter().filter(|f| f.name == column);
            joined(facts.map(|f| f.said.clone()))
        };
        match columns.len() {
            0 => {}
            1 => self.values(name, rows.iter().map(|r| said(r, columns[0])).collect()),
            n if n <= TABLE_COLUMNS => {
                let table = Block::Table(Table {
                    header: Some(
                        columns
                            .iter()
                            .map(|c| cell(vec![Inline::plain(c)]))
                            .collect(),
                    ),
                    rows: rows
                        .iter()
                        .map(|r| columns.iter().map(|c| cell(said(r, c))).collect())
                        .collect(),
                });
                if rows.len() > LISTED_INLINE {
                    return self.blocks.push(folded(name, rows.len(), table));
                }
                self.blocks.push(under_name(name));
                self.blocks.push(table);
            }
            _ => self.each(name, items),
        }
    }

    fn each(&mut self, name: &str, items: &'a [Value]) {
        for item in items {
            self.value(name, "", item);
        }
    }

    /// A list of plain values: on one line, or folded where it is long.
    fn values(&mut self, name: &str, mut said: Vec<Vec<Inline>>) {
        said.retain(|s| !s.is_empty());
        if said.len() <= LISTED_INLINE {
            return self.facts.push(Fact {
                name: name.to_string(),
                said: joined(said),
            });
        }
        let count = said.len();
        let list = Block::List {
            ordered: false,
            items: said.into_iter().map(cell).collect(),
        };
        self.blocks.push(folded(name, count, list));
    }
}

fn folded(name: &str, count: usize, block: Block) -> Block {
    Block::Details {
        summary: vec![Inline::plain(&format!("{name} ({count})"))],
        blocks: vec![block],
    }
}

fn cell(said: Vec<Inline>) -> Vec<Block> {
    vec![Block::Para(said)]
}

fn under_name(name: &str) -> Block {
    let marks = Marks {
        bold: true,
        ..Marks::default()
    };
    Block::Para(vec![Inline::Text(name.to_string(), marks)])
}

/// On one line, apart by a comma, or by a semicolon where one of them has
/// a comma in it (`Labarre, France`).
fn joined(said: impl IntoIterator<Item = Vec<Inline>>) -> Vec<Inline> {
    let said: Vec<Vec<Inline>> = said.into_iter().collect();
    let has_comma = |i: &Inline| matches!(i, Inline::Text(t, _) if t.contains(','));
    let between = match said.iter().flatten().any(has_comma) {
        true => "; ",
        false => ", ",
    };
    let mut out: Vec<Inline> = Vec::new();
    for one in said {
        if !out.is_empty() {
            out.push(Inline::plain(between));
        }
        out.extend(one);
    }
    out
}

/// Whether `v` is one of `label_values` or nested in one, rather than an
/// object with fields of its own.
fn is_entry(v: &Value) -> bool {
    ["label", "value", "timestamp_value", "dict", "vec"]
        .iter()
        .any(|key| v.get(key).is_some())
}

/// `outer: inner`; the name of a thing is the thing (`Owner: Name`), and
/// a section may only say its field again (`Emails: Emails`).
fn under(outer: &str, inner: &str) -> String {
    match (outer, inner) {
        ("", inner) => inner.to_string(),
        (outer, "" | "Name") => outer.to_string(),
        (outer, inner) if outer == inner => outer.to_string(),
        (outer, inner) => format!("{outer}: {inner}"),
    }
}

/// The export's file a `media` object names, by its path there.
pub fn media_uri(v: &Value) -> Option<&str> {
    str_field(v, "uri").filter(|uri| !uri.contains("://"))
}

/// Text, a web address linked and a tagged person by name.
fn words(s: &str) -> Inline {
    match s.starts_with("https://") || s.starts_with("http://") {
        true => linked(s, s),
        false => Inline::plain(&strip_mentions(s)),
    }
}

fn is_cookie(name: &str) -> bool {
    name.to_lowercase().contains("cookie")
}

fn is_time(key: &str) -> bool {
    let ends = ["timestamp", "_time", "_since"];
    key == "timestamp_value" || ends.iter().any(|end| key.ends_with(end))
}

/// The export counts seconds, and milliseconds in a `…_ms` field; a time
/// never set is zero, or the first second of the year 1.
fn time(at: i64) -> Option<String> {
    const YEAR_ONE: i64 = -62_135_596_800;
    const ONLY_MILLIS_REACH: i64 = 1_000_000_000_000;
    if at == 0 || at <= YEAR_ONE {
        return None;
    }
    let ms = if at >= ONLY_MILLIS_REACH {
        at
    } else {
        at * 1000
    };
    IsoOffsetTimestamp::from_unix_millis(ms).map(|t| t.to_rfc9557_secs())
}

/// A date the export writes as its parts (a birthday, a life event's).
fn day(fields: &Map<String, Value>) -> Option<String> {
    let part = |key: &str| fields.get(key).and_then(Value::as_i64);
    let (y, m, d) = (part("year")?, part("month")?, part("day")?);
    let is_day = fields.len() == 3 && y > 0 && (1..=12).contains(&m) && (1..=31).contains(&d);
    is_day.then(|| format!("{y:04}-{m:02}-{d:02}"))
}

fn coordinates(fields: &Map<String, Value>) -> Option<blocks::Inline> {
    let part = |key: &str| fields.get(key).and_then(Value::as_f64);
    let at = (part("latitude")?, part("longitude")?);
    (fields.len() == 2).then(|| blocks::place(None, at.0, at.1))
}

/// A field's name without the `_v2` Facebook versions some with.
fn unversioned(key: &str) -> &str {
    match key.rsplit_once("_v") {
        Some((name, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => key,
    }
}

/// `profile_uri`, `apps_and_websites_off_of_facebook` as words.
pub fn in_words(key: &str) -> String {
    let words = unversioned(key).split('_').filter(|w| !w.is_empty());
    let words = words.map(|w| match w {
        "facebook" => "Facebook".to_string(),
        "messenger" => "Messenger".to_string(),
        "meta" => "Meta".to_string(),
        "id" | "ip" | "os" | "uri" | "url" => w.to_uppercase(),
        w => w.to_string(),
    });
    let said = words.collect::<Vec<_>>().join(" ");
    let mut chars = said.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => said,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_doc_common::drawn;
    use serde_json::json;

    fn md(record: &Value) -> String {
        let md = blocks::draw(&drawn(&Facts::of(record, &["timestamp"]).drawn()));
        md.trim_end().to_string()
    }

    fn row(name: &str, said: &str) -> String {
        format!("| {name} | {said} |")
    }

    #[test]
    fn both_record_shapes_come_out_as_a_field_beside_its_name() {
        let labelled = md(
            &json!({"timestamp": 7, "fbid": "9", "media": [], "label_values": [
                {"label": "Mood", "value": "curious"},
                {"label": "Page", "value": "Risa", "href": "https://example.test/risa"},
                {"label": "Never set"},
                {"label": "Last seen", "timestamp_value": 0},
                {"title": "Owner", "dict": [{"title": "", "dict": [{"label": "Name", "value": "Guinan"}]}]},
            ]}),
        );
        assert_eq!(
            labelled.lines().skip(2).collect::<Vec<_>>(),
            [
                row("Mood", "curious"),
                row("Page", "[Risa](https://example.test/risa)"),
                row("Owner", "Guinan"),
            ]
        );
        let plain = md(&json!({"profile_v2": {
            "intro_bio": {"name": "Tea"},
            "born": {"year": 2305, "month": 7, "day": 13},
            "is_captain": true,
            "tags": [{"name": "Data"}, {"name": "Worf"}],
        }}));
        for said in [
            row("Intro bio", "Tea"),
            row("Is captain", "yes"),
            row("Tags", "Data, Worf"),
        ] {
            assert!(plain.contains(&said), "{plain}");
        }
        assert!(plain.contains("2305-07-13"), "{plain}");
    }

    #[test]
    fn a_list_of_records_is_a_table_and_a_long_list_is_folded() {
        let events = md(&json!({"label_values": [{"label": "Events", "vec": [
            {"dict": [{"label": "Event", "value": "VIEW"}, {"label": "ID", "value": "1"}]},
            {"dict": [{"label": "Event", "value": "BUY"}, {"label": "ID", "value": "2"}]},
        ]}]}));
        assert_eq!(
            events,
            "**Events**\n\n| Event | ID |\n| --- | ---: |\n| VIEW | 1 |\n| BUY | 2 |"
        );
        let names: Vec<Value> = (0..13)
            .map(|n| json!({"value": format!("Ferengi {n}")}))
            .collect();
        let sellers = md(&json!({"label_values": [{"label": "Sellers", "vec": names}]}));
        assert!(
            sellers.contains("<summary>Sellers (13)</summary>"),
            "{sellers}"
        );
        assert!(sellers.contains("- Ferengi 12"), "{sellers}");
        let towns = md(&json!({"towns": ["Labarre, France", "Risa"]}));
        assert!(towns.contains("Labarre, France; Risa"), "{towns}");
    }

    #[test]
    fn a_field_with_no_value_is_said_to_be_left_out() {
        let leaves_out = |record: Value| Facts::of(&record, &[]).leaves_out;
        assert!(leaves_out(
            json!({"label_values": [{"label": "Last seen"}]})
        ));
        assert!(leaves_out(json!({"label_values": [
            {"label": "Rank", "value": "Ensign"}, {"title": "Ships", "dict": []},
        ]})));
        assert!(!leaves_out(json!({"media": [], "label_values": [
            {"label": "Rank", "value": "Ensign"},
        ]})));
    }

    #[test]
    fn a_long_section_is_a_table_under_its_name() {
        let settings = |n: usize| {
            let dict: Vec<Value> = (0..n)
                .map(|i| json!({"label": format!("Who sees {i}?"), "value": "Friends"}))
                .collect();
            md(&json!({"label_values": [{"title": "Settings", "dict": dict}]}))
        };
        let short = settings(SECTION_FIELDS);
        assert!(
            short.contains(&row("Settings: Who sees 0?", "Friends")),
            "{short}"
        );
        let long = settings(SECTION_FIELDS + 1);
        assert!(long.starts_with("**Settings**\n"), "{long}");
        assert!(long.contains(&row("Who sees 6?", "Friends")), "{long}");
    }

    #[test]
    fn a_cookie_is_never_written_on_a_page() {
        let said = md(&json!({"datr_cookie": "SECRET-A", "label_values": [
            {"label": "Browser cookie", "value": "SECRET-B"},
            {"label": "Cookies", "vec": [{"value": "SECRET-C"}, {"value": "SECRET-D"}]},
        ]}));
        assert!(!said.contains("SECRET"), "{said}");
        assert!(said.contains(COOKIE_SAID), "{said}");
    }

    #[test]
    fn a_media_object_is_the_callers_to_draw_and_its_other_fields_are_facts() {
        let record = json!({"uri": "a/b.jpg", "media_metadata": {"photo_metadata": {
            "exif_data": [{"camera_make": "Tricorder"}]}}});
        let facts = Facts::of(&record, &[]);
        assert_eq!(facts.media, [&record]);
        assert_eq!(facts.facts.len(), 1);
        assert_eq!(facts.facts[0].name, "Camera make");
    }

    #[test]
    fn a_key_in_words() {
        assert_eq!(in_words("payments_v2"), "Payments");
        assert_eq!(in_words("used_ip_address_v2"), "Used IP address");
        assert_eq!(
            in_words("apps_and_websites_off_of_facebook"),
            "Apps and websites off of Facebook"
        );
    }

    /// `online_since`, of a device in a secret conversation, was a number.
    #[test]
    fn a_field_named_for_a_time_is_drawn_as_one() {
        for key in ["creation_timestamp", "last_seen_time", "online_since"] {
            let page = md(&json!({ key: 12_598_000_000_i64 }));
            assert!(page.contains("2369-03-20"), "{key}: {page}");
        }
    }
}
