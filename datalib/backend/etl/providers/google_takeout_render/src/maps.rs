//! Google Maps as documents: one for each review, one for the starred
//! places and one for each saved list, each of its places a node with
//! where it is.

use std::collections::HashMap;

use datalib_etl::bulk::BulkUpsertable;
use datalib_etl_chat_common::findings::{shape_of, unread_keys};
use datalib_etl_doc_common::{drawn, Block, Inline, Marks};
use datalib_etl_google_takeout::ingest::schema_raw::{
    MapsReviewRow, MapsSavedListRow, MapsSavedPlaceRow,
};
use datalib_etl_render::blocks::{self, strong, text, typed};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{Inputs, RenderUnit};
use datalib_etl_render::parts;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Stage};
use datalib_schema::providers::Provider;
use datalib_time::record_stamp_from_unix_millis_at;
use serde_json::Value;

use crate::feeds::{self, str_at, FileRow, Row, ME};
use crate::ids;
use crate::kinds;
use crate::places::{Linked, Spot, NEAR_WITHIN_METRES};
use crate::render::RENDER_VERSION;

/// The folder of the export the reviews, the starred places and the lists
/// are from, and the node their documents are under.
pub const PRODUCT: &str = "Google Maps";

/// The render unit of one review: this, then its row's id.
pub const REVIEW: &str = "maps_review:";
/// The starred places' render unit, and the feed name their document's
/// uuid is made from.
pub const STARRED: &str = "feed:maps_starred";
/// One render unit per saved list: this, then the export file it is from.
pub const SAVED_LIST: &str = "feed:saved_list:";

/// The tables these documents are read from.
pub const TABLES: &[&str] = &[
    MapsReviewRow::TABLE,
    MapsSavedPlaceRow::TABLE,
    MapsSavedListRow::TABLE,
];

/// Every row of them.
#[derive(Clone, Copy)]
pub struct MapsRows<'a> {
    pub reviews: &'a [Row],
    pub starred: &'a [Row],
    pub list_entries: &'a [FileRow],
}

impl MapsRows<'_> {
    pub fn is_empty(&self) -> bool {
        self.reviews.is_empty() && self.starred.is_empty() && self.list_entries.is_empty()
    }
}

/// The documents `wanted` names by render unit, each with what it read.
pub fn documents(
    source_id: &str,
    rows: MapsRows<'_>,
    wanted: &dyn Fn(&RenderUnit) -> bool,
) -> Vec<(RenderUnit, RenderedDocument)> {
    let mut out = Vec::new();
    let mut add = |key: String, build: &dyn Fn(&Inputs) -> Document| {
        let inputs = Inputs::default();
        let document = build(&inputs);
        let inputs = inputs.declared();
        let unit = RenderUnit { key, inputs };
        if wanted(&unit) {
            let document = rendered(source_id, &unit.key, document);
            out.push((unit, document));
        }
    };
    for row in rows.reviews {
        add(format!("{REVIEW}{}", row.id), &|inputs| Document {
            itself: review(source_id, row, inputs),
            places: Vec::new(),
        });
    }
    if !rows.starred.is_empty() {
        add(STARRED.to_string(), &|inputs| {
            starred_places(source_id, rows.starred, inputs)
        });
    }
    let known = Known::of(rows.reviews, rows.starred);
    for (file, entries) in feeds::by_file(rows.list_entries) {
        let key = format!("{SAVED_LIST}{file}");
        let chat_id = key.clone();
        add(key, &|inputs| {
            saved_list(source_id, &chat_id, &entries, &known, inputs)
        });
    }
    out
}

/// A document as its node and, for a list, a node for each of its places.
struct Document {
    itself: Node,
    places: Vec<Node>,
}

struct Node {
    id: Identity,
    kind: Kind,
    name: Option<String>,
    /// What opens it on Maps.
    url: Option<String>,
    spot: Option<Spot>,
    created_at: Option<String>,
    modified_at: Option<String>,
    /// Where it comes among nodes that have no time of their own.
    position: Option<usize>,
    /// What it says under its name.
    says: Vec<Block>,
    problems: Vec<Problem>,
}

// ── Reviews ─────────────────────────────────────────────────────────

fn review(source_id: &str, row: &Row, inputs: &Inputs) -> Node {
    inputs.read(MapsReviewRow::TABLE, &row.id);
    let place = Place::of(&row.payload);
    let props = &row.payload["properties"];
    let mut problems = feature_findings(&row.payload, REVIEW_KEYS);
    let (id, reviewed) = dated(source_id, ids::KIND_MAPS_REVIEW, row, &mut problems);
    let comment = comment(props);

    let mut line: Vec<Inline> = rating(props)
        .map(|s| Inline::plain(&s))
        .into_iter()
        .collect();
    if let Some(at) = &reviewed {
        let before = if line.is_empty() { "" } else { " · " };
        line.push(Inline::plain(&format!("{before}Reviewed ")));
        line.push(Inline::Time(at.clone()));
    }
    let mut says = place.location();
    says.push(Block::Para(line));
    says.extend(words(str_at(props, "/review_text_published")));
    says.extend(answers(props, &mut problems).map(Block::Page));
    says.extend(comment);
    Node {
        id,
        kind: kinds::GOOGLE_MAPS_REVIEW,
        name: Some(place.name.unwrap_or_else(|| "Unnamed place".to_string())),
        url: place.url,
        spot: place.spot,
        created_at: reviewed,
        modified_at: None,
        position: None,
        says,
        problems,
    }
}

fn rating(props: &Value) -> Option<String> {
    let published = props.get("five_star_rating_published")?;
    published.as_u64().map(stars)
}

// ── Starred places ──────────────────────────────────────────────────

fn starred_places(source_id: &str, rows: &[Row], inputs: &Inputs) -> Document {
    let mut places: Vec<Node> = rows
        .iter()
        .map(|row| starred_place(source_id, row, inputs))
        .collect();
    places.sort_by(|a, b| {
        let undated_last = |n: &Node| (n.created_at.is_none(), n.created_at.clone());
        undated_last(a).cmp(&undated_last(b))
    });
    let starred = || places.iter().filter_map(|p| p.created_at.clone());
    let itself = Node {
        created_at: starred().next(),
        modified_at: starred().next_back(),
        ..list_node(
            ids::feed(source_id, STARRED),
            "Starred places".to_string(),
            Vec::new(),
        )
    };
    Document { itself, places }
}

fn starred_place(source_id: &str, row: &Row, inputs: &Inputs) -> Node {
    inputs.read(MapsSavedPlaceRow::TABLE, &row.id);
    let place = Place::of(&row.payload);
    let mut problems = feature_findings(&row.payload, SAVED_KEYS);
    let (id, starred) = dated(source_id, ids::KIND_MAPS_SAVED_PLACE, row, &mut problems);
    let comment = comment(&row.payload["properties"]);
    let mut says = place.location();
    says.extend(starred.as_deref().map(starred_line));
    says.extend(comment);
    Node {
        id,
        kind: kinds::GOOGLE_MAPS_SAVED_PLACE,
        name: place.name,
        url: place.url,
        spot: place.spot,
        created_at: starred,
        modified_at: None,
        position: None,
        says,
        problems,
    }
}

fn starred_line(at: &str) -> Block {
    Block::Para(vec![
        Inline::plain("Starred "),
        Inline::Time(at.to_string()),
    ])
}

// ── Saved lists ─────────────────────────────────────────────────────

const LIST_KEYS: &[&str] = &["list", "description", "position", "row"];
const LIST_ROW_KEYS: &[&str] = &["Title", "Note", "URL", "Tags", "Comment"];

fn saved_list(
    source_id: &str,
    key: &str,
    entries: &[&FileRow],
    known: &Known<'_>,
    inputs: &Inputs,
) -> Document {
    let first = &entries[0].row.payload;
    let name = str_at(first, "/list").unwrap_or("Saved list").to_string();
    let itself = list_node(
        ids::feed(source_id, key),
        name,
        words(str_at(first, "/description")),
    );
    let places = entries
        .iter()
        .enumerate()
        .map(|(nth, entry)| list_entry(source_id, nth, &entry.row, known, inputs))
        .collect();
    Document { itself, places }
}

/// Google's export says nothing of when a place was put on a list, so an
/// entry has no time. What else the export knows of the place (when it
/// was starred, its review) is said and dated as that.
fn list_entry(source_id: &str, nth: usize, row: &Row, known: &Known<'_>, inputs: &Inputs) -> Node {
    inputs.read(MapsSavedListRow::TABLE, &row.id);
    let mut problems = unread_keys(&row.payload, LIST_KEYS, "");
    let cells = &row.payload["row"];
    problems.extend(unread_keys(cells, LIST_ROW_KEYS, "/row"));
    let url = str_at(cells, "/URL");
    let linked = url.map(Linked::read).unwrap_or_default();
    let same_place = known.get(linked.cid, inputs);

    let place = Place {
        name: str_at(cells, "/Title").or(url).map(str::to_string),
        url: url.map(str::to_string),
        address: same_place.iter().find_map(|p| p.address.clone()),
        spot: same_place
            .iter()
            .filter_map(|p| p.spot)
            .chain(linked.spot())
            .min_by_key(|s| s.approximate),
    };
    let mut says = place.location();
    for said in ["/Note", "/Comment"] {
        says.extend(words(str_at(cells, said)));
    }
    if let Some(tags) = str_at(cells, "/Tags") {
        says.push(para(format!("Tags: {tags}")));
    }
    says.extend(same_place.iter().filter_map(|p| p.line(source_id)));
    Node {
        id: ids::feed_item(source_id, ids::KIND_SAVED_LIST_ITEM, &row.id, None),
        kind: kinds::GOOGLE_MAPS_SAVED_ITEM,
        name: place.name,
        url: place.url,
        spot: place.spot,
        created_at: None,
        modified_at: None,
        position: Some(nth),
        says,
        problems,
    }
}

/// What the export's starred places and reviews say of a place, by
/// Google's number for it.
struct Known<'a> {
    by_cid: HashMap<u64, Vec<(Said, &'a Row)>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Said {
    Starred,
    Reviewed,
}

struct KnownPlace<'a> {
    said: Said,
    row: &'a Row,
    address: Option<String>,
    spot: Option<Spot>,
}

impl<'a> Known<'a> {
    fn of(reviews: &'a [Row], starred: &'a [Row]) -> Self {
        let mut by_cid: HashMap<u64, Vec<(Said, &Row)>> = HashMap::new();
        for (said, rows) in [(Said::Starred, starred), (Said::Reviewed, reviews)] {
            for row in rows {
                let url = str_at(&row.payload, "/properties/google_maps_url");
                if let Some(cid) = url.and_then(|u| Linked::read(u).cid) {
                    by_cid.entry(cid).or_default().push((said, row));
                }
            }
        }
        Known { by_cid }
    }

    fn get(&self, cid: Option<u64>, inputs: &Inputs) -> Vec<KnownPlace<'a>> {
        let rows = cid.and_then(|cid| self.by_cid.get(&cid));
        rows.into_iter()
            .flatten()
            .map(|(said, row)| {
                let table = match said {
                    Said::Starred => MapsSavedPlaceRow::TABLE,
                    Said::Reviewed => MapsReviewRow::TABLE,
                };
                inputs.read(table, &row.id);
                let place = Place::of(&row.payload);
                KnownPlace {
                    said: *said,
                    row,
                    address: place.address,
                    spot: place.spot,
                }
            })
            .collect()
    }
}

impl KnownPlace<'_> {
    fn line(&self, source_id: &str) -> Option<Block> {
        // A date that will not read is said on the row's own document.
        let mut said_there = Vec::new();
        match self.said {
            Said::Starred => {
                let kind = ids::KIND_MAPS_SAVED_PLACE;
                let (_, at) = dated(source_id, kind, self.row, &mut said_there);
                at.as_deref().map(starred_line)
            }
            Said::Reviewed => {
                let kind = ids::KIND_MAPS_REVIEW;
                let (id, at) = dated(source_id, kind, self.row, &mut said_there);
                let review = datalib_uri::Name::node(&id.uuid).write();
                let mut line = vec![linked_text("Reviewed", &review)];
                let rating = rating(&self.row.payload["properties"]);
                line.extend(rating.map(|s| Inline::plain(&format!(" {s}"))));
                line.extend(
                    at.map(|at| [Inline::plain(" "), Inline::Time(at)])
                        .into_iter()
                        .flatten(),
                );
                Some(Block::Para(line))
            }
        }
    }
}

// ── A place ─────────────────────────────────────────────────────────

struct Place {
    name: Option<String>,
    url: Option<String>,
    address: Option<String>,
    spot: Option<Spot>,
}

impl Place {
    /// Of a review's or a starred place's GeoJSON feature. A pin dropped
    /// on an address has no name; its `q=` query is the address it was
    /// dropped on.
    fn of(feature: &Value) -> Self {
        let props = &feature["properties"];
        let url = str_at(props, "/google_maps_url");
        let owned = |at: &str| str_at(props, at).map(str::to_string);
        Place {
            name: owned("/location/name").or_else(|| url.and_then(address_query)),
            url: url.map(str::to_string),
            address: owned("/location/address"),
            spot: Spot::of_feature(feature).or_else(|| url.and_then(|u| Linked::read(u).spot())),
        }
    }

    /// The line saying where it is: its address, as a chip on its spot.
    fn location(&self) -> Vec<Block> {
        let address = self.address.as_deref();
        let Some(spot) = self.spot else {
            return address.map(para).into_iter().collect();
        };
        let (lat, lon) = spot.coordinates();
        let (label, chip) = match spot.approximate {
            false => ("Location: ", blocks::place(address, lat, lon)),
            true => (
                "Approximate location: ",
                blocks::place_within(address, lat, lon, NEAR_WITHIN_METRES),
            ),
        };
        vec![Block::Para(vec![Inline::plain(label), Inline::Page(chip)])]
    }
}

// ── Drawing ─────────────────────────────────────────────────────────

fn para(s: impl AsRef<str>) -> Block {
    Block::Para(vec![Inline::plain(s.as_ref())])
}

fn linked_text(s: &str, href: &str) -> Inline {
    let marks = Marks {
        link: Some(href.to_string()),
        ..Marks::default()
    };
    Inline::Text(s.to_string(), marks)
}

/// Text as a person typed it, or nothing.
fn words(value: Option<&str>) -> Vec<Block> {
    let said = value.map(typed).unwrap_or_default();
    said.into_iter().map(Block::Page).collect()
}

fn list_node(id: Identity, name: String, says: Vec<Block>) -> Node {
    Node {
        id,
        kind: kinds::GOOGLE_MAPS_LIST,
        name: Some(name),
        url: None,
        spot: None,
        created_at: None,
        modified_at: None,
        position: None,
        says,
        problems: Vec::new(),
    }
}

/// The node of `row`, whose uuid carries its date, and that date.
fn dated(
    source_id: &str,
    kind: &'static str,
    row: &Row,
    problems: &mut Vec<Problem>,
) -> (Identity, Option<String>) {
    let ms = feeds::stamp_ms(row, problems);
    let at = record_stamp_from_unix_millis_at(ms, None, ids::STAMP_PRECISION);
    (ids::feed_item(source_id, kind, &row.id, ms), at)
}

impl Node {
    fn node(&self, source_id: &str, under: &Lineage) -> DataNodeRow {
        DataNodeRow::new(&self.id.uuid, source_id, self.kind)
            .named(self.name.clone())
            .upstream(self.id.entity_kind, self.id.natural_key.clone(), None)
            .sort_key(self.position.map(|n| format!("{n:08}")))
            .under(under)
    }

    /// A list's entry: its name, opening it on Maps, over what it says.
    fn drawn_in_list(&self) -> Vec<blocks::Block> {
        let heading = self.name.as_deref().map(|name| Block::Heading {
            level: 2,
            content: vec![match &self.url {
                Some(url) => linked_text(name, url),
                None => Inline::plain(name),
            }],
            id: None,
        });
        let all: Vec<Block> = heading
            .into_iter()
            .chain(self.says.iter().cloned())
            .collect();
        drawn(&all)
    }
}

fn rendered(source_id: &str, key: &str, document: Document) -> RenderedDocument {
    let Document { itself, places } = document;
    let uuid = itself.id.uuid.clone();
    let name = itself.name.clone().unwrap_or_default();
    let product = crate::render::product_node(source_id, PRODUCT);
    let node = itself.node(source_id, &Lineage::top().below(&product));
    let inside = Lineage::top().below(&product).below(&node);

    let says = drawn(&itself.says);
    let title = Title {
        text: &name,
        suffix: None,
        document_uuid: Some(&uuid),
        source_url: itself.url.as_deref(),
    };
    let head: Vec<blocks::Block> = std::iter::once(title.block())
        .chain(says.iter().cloned())
        .collect();
    let opening = (!places.is_empty()).then(|| {
        let id = ids::opening(source_id, itself.id.entity_kind, &itself.id.natural_key);
        parts::opening(id, source_id, &inside)
    });
    let mut sections = vec![Section::says(
        Some(opening.as_ref().map_or(&uuid, |o| &o.uuid)),
        head,
    )];
    let mut problems: Vec<ProblemRow> = Vec::new();
    let row = |n: &Node, node: &DataNodeRow, words: String| {
        DatalibNode::builder()
            .node(node)
            .provider(Provider::GoogleTakeout)
            .source_label(PRODUCT)
            .created_at(n.created_at.clone())
            .modified_at(n.modified_at.clone())
            .author(Some(ME.to_string()))
            .author_handle(Some(Handle::me().as_str().to_string()))
            .source_url(n.url.clone())
            .geo(n.spot.map(|s| s.coordinates()))
            .words(words)
            .document_uuid(Some(uuid.clone()))
    };
    let mut rows: Vec<DatalibNode> = Vec::new();
    rows.extend(
        row(
            &itself,
            &node,
            format!("{name}\n{}", blocks::row_words(&says)),
        )
        .is_document(true)
        .item_count(Some(places.len().max(1) as i64))
        .build_or_record(source_id, &uuid, RENDER_VERSION, &mut problems),
    );
    if let Some(opening) = &opening {
        rows.extend(
            DatalibNode::builder()
                .node(opening)
                .provider(Provider::GoogleTakeout)
                .source_label(PRODUCT)
                .words(name.clone())
                .document_uuid(Some(uuid.clone()))
                .build_or_record(source_id, &uuid, RENDER_VERSION, &mut problems),
        );
    }
    for (nth, place) in places.iter().enumerate() {
        let says = place.drawn_in_list();
        rows.extend(
            row(
                place,
                &place.node(source_id, &inside),
                blocks::row_words(&says),
            )
            .item_count(Some(1))
            .message_index(Some(nth as i64))
            .build_or_record(source_id, &uuid, RENDER_VERSION, &mut problems),
        );
        sections.push(Section::in_box(
            &place.id.uuid,
            msg_class(Provider::GoogleTakeout, &[PAGE_PART]),
            says,
        ));
    }
    for n in std::iter::once(&itself).chain(&places) {
        problems.extend(n.problems.iter().map(|p| {
            ProblemRow::new(
                source_id,
                Stage::Parse,
                Scope::Markdown(&uuid),
                Some(&n.id.uuid),
                Outcome::Nulled,
                p.clone(),
                Some(RENDER_VERSION),
            )
        }));
    }

    RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: uuid.clone(),
        source_id: source_id.to_string(),
        render_unit_key: Some(key.to_string()),
        render_version: RENDER_VERSION,
        rows,
        front: Front::new()
            .name("name", &name)
            .plain("provider", Provider::GoogleTakeout)
            .text("source_label", PRODUCT)
            .plain("document_uuid", &uuid)
            .text_if("created_at", itself.created_at.as_deref())
            .text_if("modified_at", itself.modified_at.as_deref())
            .text_if("source_url", itself.url.as_deref()),
        sections,
        edges: Vec::new(),
        contact: None,
        filings: Vec::new(),
        photos: Vec::new(),
        images: Vec::new(),
        problems,
    }
}

// ── What the export's GeoJSON says ──────────────────────────────────

/// A GeoJSON feature's keys.
const FEATURE_KEYS: &[&str] = &["type", "geometry", "properties"];
const LOCATION_KEYS: &[&str] = &["name", "address", "country_code"];
/// `Comment` is Google's, not the account's: see [`comment`].
const REVIEW_KEYS: &[&str] = &[
    "date",
    "five_star_rating_published",
    "google_maps_url",
    "location",
    "review_text_published",
    "questions",
    "Comment",
];
const SAVED_KEYS: &[&str] = &["date", "google_maps_url", "location", "Comment"];
const QUESTION_KEYS: &[&str] = &[
    "question",
    "rating",
    "selected_option",
    "selected_options",
    "text_answer",
];

/// Google writes this in `Comment` for a place it has no location for.
const NO_LOCATION: &[&str] = &[
    "No location information is available for this saved place",
    "No location information is available for this review",
];

fn feature_findings(feature: &Value, read: &[&str]) -> Vec<Problem> {
    let mut out = unread_keys(feature, FEATURE_KEYS, "");
    let props = &feature["properties"];
    out.extend(unread_keys(props, read, "/properties"));
    if let Some(location) = props.get("location") {
        out.extend(unread_keys(location, LOCATION_KEYS, "/properties/location"));
    }
    out
}

/// `Comment` is the sentence Google writes where it has no location for
/// the place: a note on the record, not text. Anything else there would
/// be something written about the place, and is drawn.
fn comment(props: &Value) -> Vec<Block> {
    words(str_at(props, "/Comment").filter(|c| !NO_LOCATION.contains(c)))
}

/// The questions Maps asked after the review, each with what was
/// answered: stars, a choice, choices, or words.
fn answers(props: &Value, problems: &mut Vec<Problem>) -> Option<blocks::Block> {
    let questions = props.get("questions")?.as_array()?;
    let mut lines = Vec::new();
    for (i, q) in questions.iter().enumerate() {
        let path = format!("/properties/questions/{i}");
        problems.extend(unread_keys(q, QUESTION_KEYS, &path));
        let Some(question) = str_at(q, "/question") else {
            problems.push(Problem::field("question", Reason::UncoveredType, &shape_of(q)).at(path));
            continue;
        };
        let mut said: Vec<String> = Vec::new();
        if let Some(n) = q.get("rating").and_then(Value::as_u64) {
            said.push(stars(n));
        }
        if let Some(choice) = str_at(q, "/selected_option") {
            said.push(choice.to_string());
        }
        if let Some(choices) = q.get("selected_options").and_then(Value::as_array) {
            let picked: Vec<&str> = choices.iter().filter_map(Value::as_str).collect();
            if !picked.is_empty() {
                said.push(picked.join("; "));
            }
        }
        if let Some(words) = str_at(q, "/text_answer") {
            said.push(words.to_string());
        }
        if said.is_empty() {
            continue;
        }
        let question = strong(format!("{question}:"));
        lines.push(vec![question, text(format!(" {}", said.join(" · ")))]);
    }
    (!lines.is_empty()).then(|| blocks::bullets(lines))
}

fn stars(n: u64) -> String {
    let n = n.min(5) as usize;
    "★".repeat(n) + &"☆".repeat(5 - n)
}

fn address_query(url: &str) -> Option<String> {
    let query = url::Url::parse(url).ok()?;
    let (_, q) = query.query_pairs().find(|(k, _)| k == "q")?;
    Some(q.into_owned()).filter(|q| !q.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::section::join;
    use serde_json::json;

    const TEN_FORWARD: &str = "http://maps.google.com/?cid=8675309";

    fn row(id: &str, when: Option<&str>, payload: Value) -> Row {
        Row {
            id: id.to_string(),
            payload,
            when: when.map(str::to_string),
        }
    }

    fn feature(at: [f64; 2], properties: Value) -> Value {
        json!({"type": "Feature", "geometry": {"type": "Point", "coordinates": at},
               "properties": properties})
    }

    fn entry(id: &str, position: usize, cells: Value) -> FileRow {
        FileRow {
            row: row(
                id,
                None,
                json!({"list": "Shore leave", "description": "Where the crew unwinds",
                       "position": position, "row": cells}),
            ),
            file: "Saved/Shore leave.csv".to_string(),
        }
    }

    fn all(rows: MapsRows<'_>) -> Vec<(RenderUnit, RenderedDocument)> {
        documents("gt", rows, &|_| true)
    }

    fn reviews(rows: &[Row]) -> Vec<(RenderUnit, RenderedDocument)> {
        all(MapsRows {
            reviews: rows,
            starred: &[],
            list_entries: &[],
        })
    }

    /// The document's body, less its title.
    /// What the document says under its title.
    fn body(document: &RenderedDocument) -> String {
        let all = join(&document.sections);
        let (title, said) = all.split_once("\n\n").expect("a title");
        assert!(title.starts_with("<h1"), "{title}");
        said.trim().to_string()
    }

    fn unread(document: &RenderedDocument) -> Vec<(Option<&str>, &str)> {
        document
            .problems
            .iter()
            .map(|p| (p.field.as_deref(), p.sample.as_str()))
            .collect()
    }

    #[test]
    fn a_review_is_a_document_where_and_when_it_was_made() {
        let rows = [row(
            "r1",
            Some("2364-06-03T19:30:00.123456Z"),
            feature(
                [-0.1, 51.5],
                json!({
                    "date": "2364-06-03T19:30:00.123456Z",
                    "five_star_rating_published": 4,
                    "google_maps_url": TEN_FORWARD,
                    "location": {"name": "Ten Forward", "address": "Deck 10, USS Enterprise-D",
                                 "country_code": "UFP"},
                    "review_text_published": "Synthehol is *acceptable*.",
                    "questions": [
                        {"question": "Food", "rating": 4},
                        {"question": "Price per person", "selected_option": "Replicated, free"},
                        {"question": "Recommended dishes", "selected_options": ["Gagh", "Tea"]},
                        {"question": "Anything else?", "text_answer": "Ask Guinan."},
                        {"question": "Wait time"},
                    ],
                    "visited_with": "Data",
                }),
            ),
        )];
        let built = reviews(&rows);
        let [(unit, document)] = built.as_slice() else {
            panic!("one document")
        };
        assert_eq!(unit.key, "maps_review:r1");
        let [node] = document.rows.as_slice() else {
            panic!("{:?}", document.rows)
        };
        assert!(node.is_document);
        assert_eq!(node.uuid, document.document_uuid);
        assert_eq!(node.name.as_deref(), Some("Ten Forward"));
        assert_eq!(node.author.as_deref(), Some("Me"));
        assert_eq!(node.author_handle.as_deref(), Some("me:self"));
        assert_eq!(
            node.parent_uuid.as_deref(),
            Some(ids::product("gt", PRODUCT).uuid.as_str())
        );
        assert_eq!(node.created_at.as_deref(), Some("2364-06-03T19:30:00Z"));
        assert!(node.h3.is_some(), "it is on the map");
        let said = body(document);
        assert!(
            said.starts_with(
                "Location: [Deck 10, USS Enterprise-D](geo:51.5,-0.1 \"51.5, -0.1\")\n\n\
                 ★★★★☆ · Reviewed <time"
            ),
            "{said}"
        );
        assert!(
            said.ends_with(
                "Synthehol is *acceptable*.\n\n\
                 - **Food:** ★★★★☆\n\
                 - **Price per person:** Replicated, free\n\
                 - **Recommended dishes:** Gagh; Tea\n\
                 - **Anything else?:** Ask Guinan."
            ),
            "{said}"
        );
        assert_eq!(
            unread(document),
            [(Some("visited_with"), "string(4 chars)")]
        );
    }

    /// Google gives some reviews no location, as 0, 0 and a sentence
    /// saying so.
    #[test]
    fn a_review_of_nowhere_is_not_on_the_map() {
        let rows = [row(
            "r1",
            Some("2364-06-03T19:30:00Z"),
            feature(
                [0.0, 0.0],
                json!({"google_maps_url": "https://www.google.com/maps/place//data=!4m2!3m1!1s0x0:0x1",
                       "Comment": "No location information is available for this review",
                       "five_star_rating_published": 2}),
            ),
        )];
        let (_, document) = &reviews(&rows)[0];
        assert_eq!(document.rows[0].name.as_deref(), Some("Unnamed place"));
        assert_eq!(document.rows[0].h3, None);
        let said = body(document);
        assert!(said.starts_with("★★☆☆☆ · Reviewed"), "{said}");
        assert!(!said.contains("No location"), "{said}");
        assert!(document.problems.is_empty(), "{:?}", document.problems);
    }

    #[test]
    fn starred_places_are_one_document_each_dated_where_it_is() {
        let starred = [
            row(
                "undated",
                None,
                feature([0.0, 0.0], json!({"location": {"name": "Starbase 74"}})),
            ),
            row(
                "late",
                Some("2365-03-01T08:00:00Z"),
                feature(
                    [0.0, 0.0],
                    json!({"google_maps_url": "http://maps.google.com/?q=Quark%27s+Bar,+Deep+Space+Nine"}),
                ),
            ),
            row(
                "early",
                Some("2364-03-01T08:00:00Z"),
                feature([-0.1, 51.5], json!({"location": {"name": "Ten Forward"}})),
            ),
        ];
        let built = all(MapsRows {
            reviews: &[],
            starred: &starred,
            list_entries: &[],
        });
        let [(unit, document)] = built.as_slice() else {
            panic!("one document")
        };
        assert_eq!(unit.inputs.len(), 3);
        let named: Vec<&str> = document
            .rows
            .iter()
            .filter_map(|r| r.name.as_deref())
            .collect();
        assert_eq!(
            named,
            [
                "Starred places",
                "Opening",
                "Ten Forward",
                "Quark's Bar, Deep Space Nine",
                "Starbase 74"
            ]
        );
        let list = &document.rows[0];
        assert_eq!(list.created_at.as_deref(), Some("2364-03-01T08:00:00Z"));
        assert_eq!(list.modified_at.as_deref(), Some("2365-03-01T08:00:00Z"));
        assert_eq!(list.item_count, Some(3));
        let place = &document.rows[2];
        assert_eq!(place.parent_uuid.as_deref(), Some(list.uuid.as_str()));
        assert_eq!(place.created_at.as_deref(), Some("2364-03-01T08:00:00Z"));
        assert!(place.h3.is_some());
    }

    /// Google's list export has neither coordinates nor dates: a place
    /// that is also starred or reviewed has them from there.
    #[test]
    fn a_lists_place_is_found_among_the_starred_and_the_reviewed() {
        let starred = [row(
            "s1",
            Some("2364-03-01T08:00:00Z"),
            feature([-0.1, 51.5], json!({"google_maps_url": TEN_FORWARD})),
        )];
        let reviewed = [row(
            "r1",
            Some("2364-06-03T19:30:00Z"),
            feature(
                [-0.1, 51.5],
                json!({"google_maps_url": TEN_FORWARD, "five_star_rating_published": 5,
                       "location": {"address": "Deck 10"}}),
            ),
        )];
        let entries = [
            entry(
                "b",
                1,
                json!({"Title": "Risa", "Note": "", "Tags": "beach", "Comment": "Sunscreen",
                       "URL": "https://www.google.com/maps/place/Risa/data=!4m2!3m1!1s0x47a1cbd595522b39:0x2",
                       "Rating": "5"}),
            ),
            entry(
                "a",
                0,
                json!({"Title": "Ten Forward", "Note": "Ask Guinan", "Tags": "", "Comment": "",
                       "URL": "https://www.google.com/maps/place/Ten+Forward/data=!4m2!3m1!1s0x47a1cbd595522b39:0x845fed"}),
            ),
        ];
        let rows = MapsRows {
            reviews: &reviewed,
            starred: &starred,
            list_entries: &entries,
        };
        let built = documents("gt", rows, &|unit| unit.key.starts_with(SAVED_LIST));
        let [(unit, document)] = built.as_slice() else {
            panic!("one list")
        };
        assert_eq!(
            unit.inputs.len(),
            4,
            "its two entries and what it looked up"
        );

        let [list, opening, ten_forward, risa] = document.rows.as_slice() else {
            panic!("{:?}", document.rows)
        };
        assert_eq!(list.name.as_deref(), Some("Shore leave"));
        assert_eq!(opening.kind, "Opening");
        let nodes: Vec<&str> = document.rows.iter().map(|r| r.uuid.as_str()).collect();
        let strays = datalib_etl_render::section::not_node_bodies(
            &document.document_uuid,
            &document.sections,
            &nodes,
        );
        assert!(
            strays.is_empty(),
            "every piece is one node's body: {strays:?}"
        );
        assert_eq!(ten_forward.name.as_deref(), Some("Ten Forward"));
        assert!(ten_forward.sort_key < risa.sort_key);
        assert_eq!(
            ten_forward.created_at, None,
            "no one says when it was listed"
        );
        assert!(ten_forward.h3.is_some() && risa.h3.is_some());
        assert_ne!(ten_forward.h3, risa.h3);

        let said = body(document);
        let reviewed_at = datalib_time::parse_strict("2364-06-03T19:30:00Z").expect("a stamp");
        let review = ids::feed_item(
            "gt",
            ids::KIND_MAPS_REVIEW,
            "r1",
            Some(reviewed_at.to_unix_millis()),
        );
        for part in [
            "Where the crew unwinds",
            "Location: [Deck 10](geo:51.5,-0.1 ",
            "Ask Guinan",
            "Starred <time",
            &format!("[Reviewed](datalib:node/{}) ★★★★★ <time", review.uuid),
            "Approximate location: [49.7, 11.77](geo:49.7,11.77;u=5000 ",
            "Sunscreen",
            "Tags: beach",
        ] {
            assert!(said.contains(part), "no {part:?} in {said}");
        }
        assert_eq!(unread(document), [(Some("Rating"), "string(1 chars)")]);
    }

    #[test]
    fn only_the_documents_asked_for_are_built() {
        let rows = [row("r1", None, json!({})), row("r2", None, json!({}))];
        let some = documents(
            "gt",
            MapsRows {
                reviews: &rows,
                starred: &rows,
                list_entries: &[],
            },
            &|unit| unit.key == "maps_review:r2",
        );
        let keys: Vec<&str> = some.iter().map(|(unit, _)| unit.key.as_str()).collect();
        assert_eq!(keys, ["maps_review:r2"]);
    }
}
