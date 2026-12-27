//! What the account keeps in a file of its own: a My Maps map, and a Play
//! Books book with its highlights, notes, bookmarks and listening
//! positions. Every row repeats what its file says of the whole, which is
//! the page's. Every key this does not read is a warning, by shape.

use datalib_etl_chat_common::findings::{shape_of, unread_keys};
use datalib_etl_chat_common::types::{ItemKind, NormalizedChat, NormalizedChatItem, SharedPlace};
use datalib_etl_render::blocks::{em, strong, text, typed, Block};
use datalib_etl_render::order_key::OrderKey;
use datalib_id::Identity;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::{Problem, Reason};
use serde_json::Value;

use crate::places::Spot;
use crate::raw::Record;
use crate::render::{feed_chat, html, marked_link, own_item, stamp_ms, str_at, words};
use crate::{ids, kinds};

/// What a map or a book says of itself, `about` being what its rows say of
/// it: the first thing on its page, before every placemark and entry.
pub fn note(source_id: &str, page: &str, about: &Value) -> Option<(OrderKey, NormalizedChatItem)> {
    let id = ids::feed_item(source_id, ids::KIND_FEED_NOTE, page, None);
    let mut problems = Vec::new();
    let description = str_at(about, "/map/description").map(|d| html(d, &mut problems));
    let by = [("/book/author", "By"), ("/book/narrator", "Narrated by")];
    let by: Vec<String> = by
        .iter()
        .filter_map(|(at, label)| Some(format!("{label} {}", str_at(about, at)?)))
        .collect();
    let item = match description {
        Some(text) => NormalizedChatItem {
            text,
            problems,
            ..own_item(id, None, kinds::DESCRIPTION)
        },
        None if by.is_empty() => return None,
        None => NormalizedChatItem {
            kind: ItemKind::System,
            system_note: Some(by.join(" · ")),
            ..crate::render::item(id, crate::render::ME, None, kinds::NOTE)
        },
    };
    Some((OrderKey::default().number(0), item))
}

/// Where a file has a row of its own.
fn position(record: &Record) -> i64 {
    record.payload["position"].as_i64().unwrap_or(0)
}

// ── My Maps ─────────────────────────────────────────────────────────

const PLACEMARK_PAYLOAD_KEYS: &[&str] = &["map", "folder", "placemark", "position"];
const MAP_KEYS: &[&str] = &["name", "description"];
const FOLDER_KEYS: &[&str] = &["name", "description"];
/// `styleUrl` names the icon or line style: how it looks.
const PLACEMARK_KEYS: &[&str] = &[
    "name",
    "description",
    "styleUrl",
    "Point",
    "LineString",
    "Polygon",
    "ExtendedData",
];
/// `tessellate` says how a line follows the ground: how it is drawn.
const GEOMETRY_KEYS: &[&str] = &["coordinates", "tessellate", "outerBoundaryIs"];

/// The map its rows say is `about`, and what of that nothing shows.
pub fn map(id: Identity, about: &Value) -> (NormalizedChat, Vec<Problem>) {
    let name = str_at(about, "/map/name").unwrap_or("My Maps map");
    let findings = unread_keys(&about["map"], MAP_KEYS, "/map");
    (feed_chat(id, name), findings)
}

/// In the file's order.
pub fn placemark(source_id: &str, record: &Record) -> (OrderKey, NormalizedChatItem) {
    let p = &record.payload;
    let mut problems = unread_keys(p, PLACEMARK_PAYLOAD_KEYS, "");
    let folder = p.get("folder").filter(|f| !f.is_null());
    if let Some(f) = folder {
        problems.extend(unread_keys(f, FOLDER_KEYS, "/folder"));
    }
    let pm = &p["placemark"];
    problems.extend(unread_keys(pm, PLACEMARK_KEYS, "/placemark"));

    let mut parts: Vec<Block> = Vec::new();
    if let Some(name) = str_at(pm, "/name") {
        parts.push(Block::Para(vec![strong(name)]));
    }
    if let Some(d) = str_at(pm, "/description") {
        parts.extend(html(d, &mut problems));
    }
    let (kind, drawn) = geometry(pm, &mut problems);
    let place = match drawn {
        Some(Drawn::Pin(spot)) => Some(SharedPlace {
            name: None,
            lat: spot.lat,
            lon: spot.lon,
            live: false,
        }),
        Some(Drawn::Points(n)) => {
            parts.push(Block::Para(vec![text(format!("〰 {n} points"))]));
            None
        }
        None => None,
    };
    for url in media_links(pm, &mut problems) {
        parts.push(marked_link("🖼", &url, &url));
    }
    let id = ids::feed_item(source_id, ids::KIND_MY_MAPS_PLACEMARK, record.id(), None);
    let layer = folder.and_then(|f| str_at(f, "/name"));
    let item = NormalizedChatItem {
        text: parts,
        place,
        labels: layer.map(str::to_string).into_iter().collect(),
        problems,
        ..own_item(id, None, kind)
    };
    let order = OrderKey::default().number(1).number(position(record));
    (order.text(record.id()), item)
}

/// What a placemark draws on its map.
enum Drawn {
    Pin(Spot),
    /// A line or a shape, through so many points.
    Points(usize),
}

fn geometry(pm: &Value, problems: &mut Vec<Problem>) -> (Kind, Option<Drawn>) {
    for (key, label) in [
        ("Point", kinds::MY_MAPS_PIN),
        ("LineString", kinds::MY_MAPS_LINE),
        ("Polygon", kinds::MY_MAPS_SHAPE),
    ] {
        let Some(g) = pm.get(key) else { continue };
        problems.extend(unread_keys(g, GEOMETRY_KEYS, &format!("/placemark/{key}")));
        let coordinates = g
            .pointer("/outerBoundaryIs/LinearRing/coordinates")
            .or_else(|| g.get("coordinates"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let points: Vec<&str> = coordinates.split_whitespace().collect();
        let drawn = match key {
            "Point" => points.first().and_then(|p| pin(p)).map(Drawn::Pin),
            _ => Some(Drawn::Points(points.len())),
        };
        return (label, drawn);
    }
    (kinds::MY_MAPS_PLACEMARK, None)
}

/// KML writes a point as `longitude,latitude,altitude`.
fn pin(point: &str) -> Option<Spot> {
    let mut numbers = point.split(',').map(str::parse);
    let (lon, lat) = (numbers.next()?.ok()?, numbers.next()?.ok()?);
    Spot::exact(lat, lon)
}

/// `ExtendedData`'s `gx_media_links`: the pictures attached to a pin, as
/// URLs separated by spaces.
fn media_links(pm: &Value, problems: &mut Vec<Problem>) -> Vec<String> {
    let Some(data) = pm.pointer("/ExtendedData/Data") else {
        return Vec::new();
    };
    let entries: Vec<&Value> = match data {
        Value::Array(a) => a.iter().collect(),
        v => vec![v],
    };
    let mut out = Vec::new();
    for (i, d) in entries.into_iter().enumerate() {
        let path = format!("/placemark/ExtendedData/Data/{i}");
        problems.extend(unread_keys(d, &["@name", "value"], &path));
        let value = d.get("value").and_then(Value::as_str).unwrap_or("");
        match d.get("@name").and_then(Value::as_str) {
            Some("gx_media_links") => out.extend(value.split_whitespace().map(str::to_string)),
            _ => {
                problems.push(Problem::field("Data", Reason::UncoveredType, &shape_of(d)).at(path))
            }
        }
    }
    out
}

// ── Play Books ──────────────────────────────────────────────────────

const ENTRY_PAYLOAD_KEYS: &[&str] = &["book", "section", "kind", "fields", "position"];
/// `meta-entry` is the book's links and publisher lines.
const BOOK_KEYS: &[&str] = &["title", "author", "narrator", "meta-entry", "links"];
/// `collection` is an empty box on every entry seen.
const ENTRY_KEYS: &[&str] = &[
    "book-text",
    "annotation-text",
    "last-modified-date",
    "document-position-text",
    "collection",
    "link",
];

/// The book its rows say is `about`, and what of that nothing shows.
pub fn book(id: Identity, about: &Value) -> (NormalizedChat, Vec<Problem>) {
    let title = str_at(about, "/book/title").unwrap_or("A book");
    let chat = NormalizedChat {
        source_url: str_at(about, "/book/links/0/href").map(str::to_string),
        ..feed_chat(id, title)
    };
    (chat, unread_keys(&about["book"], BOOK_KEYS, "/book"))
}

/// By date, those with none first.
pub fn book_entry(source_id: &str, record: &Record) -> (OrderKey, NormalizedChatItem) {
    let p = &record.payload;
    let mut problems = unread_keys(p, ENTRY_PAYLOAD_KEYS, "");
    problems.extend(unread_keys(&p["fields"], ENTRY_KEYS, "/fields"));
    let field = |key: &str| str_at(p, &format!("/fields/{key}"));
    let note = field("annotation-text");
    let kind = match (str_at(p, "/section"), note) {
        (Some("My notes"), Some(_)) => kinds::PLAY_BOOKS_NOTE,
        (Some("My notes"), None) => kinds::PLAY_BOOKS_HIGHLIGHT,
        (Some("My bookmarks"), _) => kinds::PLAY_BOOKS_BOOKMARK,
        (Some("Listening History"), _) => kinds::PLAY_BOOKS_LISTENING_POSITION,
        (section, _) => {
            let shape = section.map_or("none".to_string(), |s| shape_of(&Value::from(s)));
            problems.push(Problem::explained(
                Reason::UncoveredType,
                Some("section".to_string()),
                &format!("a section this render does not know: {shape}"),
            ));
            kinds::PLAY_BOOKS_ENTRY
        }
    };
    let mut parts: Vec<Block> = Vec::new();
    parts.extend(field("book-text").map(|q| Block::Quote(typed(q))));
    parts.extend(words(note));
    let place = field("document-position-text");
    parts.extend(place.map(|at| Block::Para(vec![em(at)])));
    let written = field("last-modified-date").map(|s| s.replace('\n', " "));
    let date_ms = stamp_ms(record.when().or(written.as_deref()), &mut problems);
    let id = ids::feed_item(source_id, ids::KIND_PLAY_BOOKS_ENTRY, record.id(), date_ms);
    let item = NormalizedChatItem {
        text: parts,
        source_url: field("link").map(str::to_string),
        problems,
        ..own_item(id, date_ms, kind)
    };
    let order = OrderKey::default().number(1);
    let order = order.number(date_ms.unwrap_or(i64::MIN));
    (order.number(position(record)).text(record.id()), item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{BOOK_ENTRIES, PLACEMARKS};
    use datalib_etl_render::blocks::draw;
    use serde_json::json;

    fn drawn(payload: Value) -> (OrderKey, NormalizedChatItem) {
        placemark("gt", &Record::holding(PLACEMARKS.row("p"), payload))
    }

    #[test]
    fn a_placemark_is_under_its_layer_where_it_is() {
        let (first, pin) = drawn(json!({"folder": {"name": "Shore leave"}, "position": 0,
            "placemark": {"name": "Risa", "description": "Horga'hn optional.<br>Bring sunscreen.", "styleUrl": "#icon-1",
                "Point": {"coordinates": "-122.4,37.8,0"},
                "ExtendedData": {"Data": {"@name": "gx_media_links", "value": "https://memory-alpha.example/risa.jpg"}}}}));
        assert_eq!(pin.labels, ["Shore leave"]);
        assert_eq!(pin.kind_label, Some(kinds::MY_MAPS_PIN));
        let text = draw(&pin.text);
        assert!(text.starts_with("**Risa**\n\nHorga'hn optional."), "{text}");
        let place = pin.place.as_ref().expect("a pin is somewhere");
        assert_eq!((place.lat, place.lon), (37.8, -122.4));
        assert!(
            text.trim_end().ends_with(
                "🖼 [https://memory-alpha.example/risa.jpg](https://memory-alpha.example/risa.jpg)"
            ),
            "{text}"
        );
        assert!(pin.problems.is_empty(), "{:?}", pin.problems);

        let (second, line) = drawn(json!({"folder": {"name": "Patrol"}, "position": 1,
            "placemark": {"name": "Neutral Zone", "visibility": "0",
                "LineString": {"tessellate": "1", "coordinates": "1,2,0 3,4,0"}}}));
        assert!(first < second);
        assert!(draw(&line.text).ends_with("〰 2 points\n\n"));
        let unread: Vec<&str> = line
            .problems
            .iter()
            .filter_map(|p| p.field.as_deref())
            .collect();
        assert_eq!(unread, ["visibility"]);
    }

    #[test]
    fn a_book_has_its_entries_in_date_order_under_who_wrote_it() {
        let entry = |at: &str, fields: Value| {
            let row = BOOK_ENTRIES.row("n").set("occurred_at", at.to_string());
            let payload = json!({"section": "My notes", "kind": "annotation", "fields": fields});
            book_entry("gt", &Record::holding(row, payload))
        };
        let (late, highlight) = entry(
            "2364-02-04T18:00:00-08:00",
            json!({"book-text": "Tea, Earl Grey, hot."}),
        );
        let (early, noted) = entry(
            "2364-01-12T09:41:00-08:00",
            json!({"book-text": "Make it so.", "annotation-text": "The captain's motto."}),
        );
        assert_eq!(highlight.kind_label, Some(kinds::PLAY_BOOKS_HIGHLIGHT));
        assert_eq!(noted.kind_label, Some(kinds::PLAY_BOOKS_NOTE));
        let text = draw(&noted.text);
        assert_eq!(text.trim_end(), "> Make it so.\n\nThe captain's motto.");
        let about = json!({"book": {"title": "The Art of Diplomacy", "author": "Jean-Luc Picard"}});
        let (first, by) = note("gt", "feed:play_book:D", &about).unwrap();
        assert_eq!(by.system_note.as_deref(), Some("By Jean-Luc Picard"));
        assert!(first < early && early < late);
    }
}
