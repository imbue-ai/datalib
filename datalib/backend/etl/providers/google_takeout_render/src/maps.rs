//! Google Maps: a review is a page of its own; the starred places are one
//! page and each saved list is another, each of its places a node with
//! where it is.

use datalib_etl_chat_common::findings::{shape_of, unread_keys};
use datalib_etl_doc_common::record_page::{linked, Node};
use datalib_etl_doc_common::{Block, Inline};
use datalib_etl_render::blocks::{self, strong, text};
use datalib_etl_render::order_key::OrderKey;
use datalib_id::Identity;
use datalib_schema::problems::{Problem, Reason};
use serde_json::Value;

use crate::places::{Linked, Spot, NEAR_WITHIN_METRES};
use crate::raw::Record;
use crate::render::{dated_node, own_node, para, str_at, typed};
use crate::{ids, kinds};

/// Google's number for the place a review or a starred place is of, the
/// same in every link to it.
pub fn number_of(feature: &Value) -> Option<u64> {
    Linked::read(str_at(feature, "/properties/google_maps_url")?).cid
}

pub fn review(source_id: &str, record: &Record) -> Node {
    let place = Place::of(&record.payload);
    let props = &record.payload["properties"];
    let mut node = reviewed(source_id, record);
    let findings = feature_findings(&record.payload, REVIEW_KEYS);
    node.problems.splice(0..0, findings);

    let mut line: Vec<Inline> = rating(props)
        .map(|s| Inline::plain(&s))
        .into_iter()
        .collect();
    if let Some(at) = &node.created_at {
        let before = if line.is_empty() { "" } else { " · " };
        line.push(Inline::plain(&format!("{before}Reviewed ")));
        line.push(Inline::Time(at.clone()));
    }
    let mut says = place.location();
    says.push(Block::Para(line));
    says.extend(typed(str_at(props, "/review_text_published")));
    says.extend(answers(props, &mut node.problems).map(Block::Page));
    says.extend(comment(props));
    Node {
        name: Some(place.name.unwrap_or_else(|| "Unnamed place".to_string())),
        url: place.url,
        spot: place.spot.map(|s| s.coordinates()),
        says,
        ..node
    }
}

fn reviewed(source_id: &str, record: &Record) -> Node {
    let (entity, kind) = (ids::KIND_MAPS_REVIEW, kinds::GOOGLE_MAPS_REVIEW);
    dated_node(source_id, entity, record, kind)
}

fn starred(source_id: &str, record: &Record) -> Node {
    let (entity, kind) = (ids::KIND_MAPS_SAVED_PLACE, kinds::GOOGLE_MAPS_SAVED_PLACE);
    dated_node(source_id, entity, record, kind)
}

fn rating(props: &Value) -> Option<String> {
    let published = props.get("five_star_rating_published")?;
    published.as_u64().map(stars)
}

pub fn starred_place(source_id: &str, record: &Record) -> Node {
    let place = Place::of(&record.payload);
    let mut node = starred(source_id, record);
    let findings = feature_findings(&record.payload, SAVED_KEYS);
    node.problems.splice(0..0, findings);
    let mut says = place.location();
    says.extend(node.created_at.as_deref().map(starred_line));
    says.extend(comment(&record.payload["properties"]));
    Node {
        name: place.name,
        url: place.url,
        spot: place.spot.map(|s| s.coordinates()),
        says,
        ..node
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

/// The page of a list called `name`.
pub fn list_page(id: Identity, name: &str, description: Option<&str>) -> Node {
    Node {
        name: Some(name.to_string()),
        says: typed(description),
        ..own_node(id, kinds::GOOGLE_MAPS_LIST)
    }
}

/// Google's number for the place a list's entry is.
pub fn number_listed(entry: &Value) -> Option<u64> {
    Linked::read(str_at(entry, "/row/URL")?).cid
}

/// What the starred places and the reviews say of the place on a list.
#[derive(Default)]
pub struct SamePlace {
    pub starred: Vec<Record>,
    pub reviewed: Vec<Record>,
}

/// Google's export says nothing of when a place was put on a list, so an
/// entry has no time. What else the export knows of the place (when it
/// was starred, its review) is said and dated as that. In the list's order.
pub fn list_entry(source_id: &str, record: &Record, same: &SamePlace) -> (OrderKey, Node) {
    let entry = &record.payload;
    let mut problems = unread_keys(entry, LIST_KEYS, "");
    let cells = &entry["row"];
    problems.extend(unread_keys(cells, LIST_ROW_KEYS, "/row"));
    let url = str_at(cells, "/URL");
    let known = same.starred.iter().chain(&same.reviewed);
    let known: Vec<Place> = known.map(|r| Place::of(&r.payload)).collect();
    let place = Place {
        name: str_at(cells, "/Title").or(url).map(str::to_string),
        url: url.map(str::to_string),
        address: known.iter().find_map(|p| p.address.clone()),
        spot: known
            .iter()
            .filter_map(|p| p.spot)
            .chain(url.and_then(|url| Linked::read(url).spot()))
            .min_by_key(|s| s.approximate),
    };
    let mut says = place.location();
    for said in ["/Note", "/Comment"] {
        says.extend(typed(str_at(cells, said)));
    }
    if let Some(tags) = str_at(cells, "/Tags") {
        says.push(para(format!("Tags: {tags}")));
    }
    // A date that will not read is said on the record's own node.
    let stars = same
        .starred
        .iter()
        .filter_map(|r| starred(source_id, r).created_at);
    says.extend(stars.map(|at| starred_line(&at)));
    let reviews = same.reviewed.iter();
    says.extend(reviews.map(|r| review_line(&reviewed(source_id, r), r)));
    let id = ids::feed_item(source_id, ids::KIND_SAVED_LIST_ITEM, record.id(), None);
    let node = Node {
        name: place.name,
        url: place.url,
        spot: place.spot.map(|s| s.coordinates()),
        says,
        problems,
        ..own_node(id, kinds::GOOGLE_MAPS_SAVED_ITEM)
    };
    let position = entry["position"].as_i64().unwrap_or(0);
    (OrderKey::default().number(position).text(record.id()), node)
}

fn review_line(review: &Node, record: &Record) -> Block {
    let address = datalib_uri::Name::node(&review.id.uuid).write();
    let mut line = vec![linked("Reviewed", &address)];
    let rating = rating(&record.payload["properties"]);
    line.extend(rating.map(|s| Inline::plain(&format!(" {s}"))));
    if let Some(at) = &review.created_at {
        line.extend([Inline::plain(" "), Inline::Time(at.clone())]);
    }
    Block::Para(line)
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
    typed(str_at(props, "/Comment").filter(|c| !NO_LOCATION.contains(c)))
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
    use crate::raw::{REVIEWS, SAVED_LISTS, STARRED_PLACES};
    use datalib_etl_doc_common::drawn;
    use datalib_etl_organize::Table;
    use serde_json::json;

    const TEN_FORWARD: &str = "http://maps.google.com/?cid=8675309";

    fn feature(
        table: &'static Table,
        when: Option<&str>,
        at: [f64; 2],
        properties: Value,
    ) -> Record {
        let row = table.row("r1").set("occurred_at", when.map(String::from));
        let point = json!({"type": "Point", "coordinates": at});
        let feature = json!({"type": "Feature", "geometry": point, "properties": properties});
        Record::holding(row, feature)
    }

    fn body(node: &Node) -> String {
        blocks::draw(&drawn(&node.says)).trim().to_string()
    }

    fn unread(node: &Node) -> Vec<(Option<&str>, &str)> {
        node.problems
            .iter()
            .map(|p| (p.field.as_deref(), p.sample.as_str()))
            .collect()
    }

    #[test]
    fn a_review_says_where_and_when_it_was_made() {
        let node = review(
            "gt",
            &feature(
                &REVIEWS,
                Some("2364-06-03T19:30:00.123456Z"),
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
        );
        assert_eq!(node.name.as_deref(), Some("Ten Forward"));
        assert_eq!(node.created_at.as_deref(), Some("2364-06-03T19:30:00Z"));
        assert_eq!(node.spot, Some((51.5, -0.1)));
        let said = body(&node);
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
        assert_eq!(unread(&node), [(Some("visited_with"), "string(4 chars)")]);
    }

    /// Google gives some reviews no location, as 0, 0 and a sentence
    /// saying so.
    #[test]
    fn a_review_of_nowhere_is_not_on_the_map() {
        let node = review(
            "gt",
            &feature(
                &REVIEWS,
                Some("2364-06-03T19:30:00Z"),
                [0.0, 0.0],
                json!({"google_maps_url": "https://www.google.com/maps/place//data=!4m2!3m1!1s0x0:0x1",
                       "Comment": "No location information is available for this review",
                       "five_star_rating_published": 2}),
            ),
        );
        assert_eq!(node.name.as_deref(), Some("Unnamed place"));
        assert_eq!(node.spot, None);
        let said = body(&node);
        assert!(said.starts_with("★★☆☆☆ · Reviewed"), "{said}");
        assert!(!said.contains("No location"), "{said}");
        assert!(node.problems.is_empty(), "{:?}", node.problems);
    }

    /// Google's list export has neither coordinates nor dates: a place
    /// that is also starred or reviewed has them from there.
    #[test]
    fn a_lists_place_says_what_the_starred_and_the_reviewed_do() {
        let at = [-0.1, 51.5];
        let same = SamePlace {
            starred: vec![feature(
                &STARRED_PLACES,
                Some("2364-03-01T08:00:00Z"),
                at,
                json!({"google_maps_url": TEN_FORWARD}),
            )],
            reviewed: vec![feature(
                &REVIEWS,
                Some("2364-06-03T19:30:00Z"),
                at,
                json!({"google_maps_url": TEN_FORWARD, "five_star_rating_published": 5,
                       "location": {"address": "Deck 10"}}),
            )],
        };
        let entry = |position: usize, cells: Value| {
            let entry = json!({"list": "Shore leave", "position": position, "row": cells});
            Record::holding(SAVED_LISTS.row("e"), entry)
        };
        let ten_forward = entry(
            0,
            json!({"Title": "Ten Forward", "Note": "Ask Guinan", "Tags": "", "Comment": "",
                   "URL": "https://www.google.com/maps/place/Ten+Forward/data=!4m2!3m1!1s0x47a1cbd595522b39:0x845fed"}),
        );
        assert_eq!(number_listed(&ten_forward.payload), Some(8675309));
        assert_eq!(number_of(&same.starred[0].payload), Some(8675309));
        let (first, node) = list_entry("gt", &ten_forward, &same);
        assert_eq!(node.created_at, None, "no one says when it was listed");
        assert_eq!(node.spot, Some((51.5, -0.1)));
        let said = body(&node);
        let review = reviewed("gt", &same.reviewed[0]).id.uuid;
        for part in [
            "Location: [Deck 10](geo:51.5,-0.1 ",
            "Ask Guinan",
            "Starred <time",
            &format!("[Reviewed](datalib:node/{review}) ★★★★★ <time"),
        ] {
            assert!(said.contains(part), "no {part:?} in {said}");
        }

        let risa = entry(
            1,
            json!({"Title": "Risa", "Note": "", "Tags": "beach", "Comment": "Sunscreen",
                   "URL": "https://www.google.com/maps/place/Risa/data=!4m2!3m1!1s0x47a1cbd595522b39:0x2",
                   "Rating": "5"}),
        );
        let (second, node) = list_entry("gt", &risa, &SamePlace::default());
        assert!(first < second);
        let said = body(&node);
        for part in [
            "Approximate location: [49.7, 11.77](geo:49.7,11.77;u=5000 ",
            "Sunscreen",
            "Tags: beach",
        ] {
            assert!(said.contains(part), "no {part:?} in {said}");
        }
        assert_eq!(unread(&node), [(Some("Rating"), "string(1 chars)")]);
    }
}
