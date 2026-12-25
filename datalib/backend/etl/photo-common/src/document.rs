//! A photo as a node: its row and search terms, its front matter, the text
//! a diff of two renders compares, and what it is filed under. Pure; a
//! source builds the [`PhotoDoc`].

use anyhow::{Context as _, Result};
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{self, name, text, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::Section;
use datalib_photo_schema::{MediaKind, NormalizedPhoto, OffsetFrom, Person};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::ProblemRow;
use datalib_schema::row_people::{PersonRole, RowPerson};
use datalib_schema::search_terms::{SearchTerm, SearchTermKind};

use crate::places::inside;
use crate::problems::UNKNOWN_TIME_ZONE;
use crate::PhotoSource;

/// How a nested album's path is shown.
pub const PATH_SEPARATOR: &str = " › ";

/// One photo as its source describes it.
pub struct PhotoDoc {
    /// Its `albums` are written from [`Self::albums`].
    pub photo: NormalizedPhoto,
    /// Each album or collection it is in, as its path from the top: the
    /// folders or sets above it, then its own name.
    pub albums: Vec<Vec<String>>,
    /// The source's own id for it, which it answers to in search.
    pub upstream_id: String,
    /// The place it sits in, by uuid.
    pub within: String,
    /// Each album, keyword and person it is filed under besides, by uuid.
    pub filed: Vec<String>,
}

impl PhotoSource {
    /// The photo's node: a document that is one thing.
    pub fn photo(&self, mut doc: PhotoDoc) -> Result<NodeParts> {
        doc.photo.albums = doc.albums.iter().map(|a| a.join(PATH_SEPARATOR)).collect();
        let photo = &doc.photo;
        let mut problems = Vec::new();
        let row = datalib_node(self, &doc, &mut problems).context("a photo makes no row")?;
        if photo.offset_from == Some(OffsetFrom::AssumedUtc) {
            problems.push(crate::problems::assumed_utc(
                &photo.source_id,
                &photo.uuid,
                self.no_time_zone,
            ));
        }
        let section = Section::says(Some(&photo.uuid), summary(photo));
        let filed = doc.filed.iter();
        let filings = filed.map(|under| FilingRow::new(&photo.uuid, &photo.uuid, under));
        Ok(NodeParts {
            section: Some(section.at(OrderKey::position(0))),
            filings: filings.collect(),
            problems,
            document: Some(DocumentFacts {
                front: front(self, &doc),
                photos: vec![doc.photo],
                ..DocumentFacts::default()
            }),
            ..NodeParts::of(row)
        })
    }
}

fn front(source: &PhotoSource, doc: &PhotoDoc) -> Front {
    let photo = &doc.photo;
    Front::new()
        .plain("document_uuid", &photo.uuid)
        .plain("provider", source.provider)
        .plain("kind", photo.kind.as_str())
        .name("name", subject(photo))
        .text("upstream_id", &doc.upstream_id)
        .text_if("captured_at", photo.captured_at.as_deref())
}

/// Its title, else its headline, else its file's name.
fn subject(photo: &NormalizedPhoto) -> String {
    photo
        .title
        .clone()
        .or_else(|| photo.headline.clone())
        .unwrap_or_else(|| photo.file_name.clone())
}

fn datalib_node(
    source: &PhotoSource,
    doc: &PhotoDoc,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    let photo = &doc.photo;
    let kind = match photo.kind {
        MediaKind::Photo => crate::kinds::PHOTO,
        MediaKind::Video => crate::kinds::VIDEO,
    };
    let node = DataNodeRow::new(&photo.uuid, &photo.source_id, kind)
        .named(subject(photo))
        .upstream(source.photo, &doc.upstream_id, None)
        .under(&inside(&doc.within));
    let mut row = DatalibNode::builder()
        .node(&node)
        .provider(source.provider)
        .source_label(source.label)
        .is_document(true)
        .item_count(Some(1))
        .created_at(photo.captured_at.clone())
        .modified_at(photo.edited_at_utc.clone())
        // A grid of photos newest first means newest taken, not edited.
        .touched_at(photo.captured_at.clone().or(photo.edited_at_utc.clone()))
        .author(photo.creator.clone())
        .words(photo.caption.clone().unwrap_or_default())
        .document_uuid(Some(photo.uuid.clone()))
        .image(Some(datalib_uri::Name::photo(&photo.uuid).write()))
        .geo(photo.geo.map(|g| (g.latitude, g.longitude)))
        .build_or_record(&photo.source_id, &photo.uuid, problems)?;
    row.source_id = Some(photo.source_id.clone());
    row.set_supplied_terms(terms(doc));
    row.set_people(photo.people.iter().filter_map(pictured));
    Some(row)
}

/// Someone in a photo as its row names them, who `pictured:` and `with:`
/// find it by.
fn pictured(person: &Person) -> Option<RowPerson> {
    RowPerson::new(
        PersonRole::Pictured,
        person.handle.as_ref().map(|h| h.as_str().to_string()),
        Some(&person.name),
    )
}

/// What a photo answers to in search, beside the people its row names:
/// its keywords and every keyword above them; its rating and its pick flag; its albums,
/// each by its name, the folders or sets above it and its whole path; its
/// title and its source's own id; its camera and lens, which
/// `source_photos` keeps typed too; `time_zone:unknown` when its time was
/// read as UTC. Its caption and its place names are in its document, for
/// free text to find. Its location is the row's own column, which `h3:`,
/// `near:` and `bbox:` read.
/// Keywords, people and albums are labels too, so `label:` finds them.
pub fn terms(doc: &PhotoDoc) -> Vec<SearchTerm> {
    let photo = &doc.photo;
    let term = |kind, value: &str| SearchTerm::new(kind, value);
    let label = |v: &str| term(SearchTermKind::Label, v);
    let mut out: Vec<SearchTerm> = Vec::new();
    for keyword in photo.keywords.iter().flatten() {
        out.push(label(keyword));
        out.push(term(SearchTermKind::Keyword, keyword));
    }
    for person in &photo.people {
        out.push(label(&person.name));
    }
    for path in &doc.albums {
        out.push(label(&path.join(PATH_SEPARATOR)));
    }
    for path in &doc.albums {
        out.extend(path.iter().map(|a| term(SearchTermKind::Collection, a)));
        if path.len() > 1 {
            out.push(term(SearchTermKind::Collection, &path.join(PATH_SEPARATOR)));
        }
    }
    out.extend(
        photo
            .rating
            .filter(|r| (1..=5).contains(r))
            .map(|r| term(SearchTermKind::Rating, &r.to_string())),
    );
    out.extend(
        photo
            .pick
            .and_then(pick_word)
            .map(|w| term(SearchTermKind::Pick, w)),
    );
    out.extend(
        [&photo.title, &photo.headline]
            .into_iter()
            .flatten()
            .map(|t| term(SearchTermKind::Title, t)),
    );
    out.extend(photo.camera.iter().map(|c| term(SearchTermKind::Camera, c)));
    out.extend(photo.lens.iter().map(|l| term(SearchTermKind::Lens, l)));
    out.push(term(SearchTermKind::UpstreamId, &doc.upstream_id));
    if photo.offset_from == Some(OffsetFrom::AssumedUtc) {
        out.push(term(SearchTermKind::TimeZone, UNKNOWN_TIME_ZONE));
    }
    out
}

/// A pick flag as `pick:` reads it, the words a person's thumbs read as
/// too: `up` for picked (1), `down` for rejected (-1); none for neither.
fn pick_word(pick: i8) -> Option<&'static str> {
    match pick {
        1 => Some("up"),
        -1 => Some("down"),
        _ => None,
    }
}

/// The photo's page as text: what a diff of two renders compares and
/// free-text search reads.
fn summary(photo: &NormalizedPhoto) -> Vec<Block> {
    let said = |s: String| if s.is_empty() { vec![] } else { vec![name(s)] };
    let keywords: Vec<String> = photo.keywords.iter().map(|k| k.join(" > ")).collect();
    let rating = photo.rating.map(|r| "★".repeat(r as usize));
    let lines = [
        ("File", said(photo.file_name.clone())),
        ("Taken", said(photo.captured_at.clone().unwrap_or_default())),
        ("Keywords", said(keywords.join(", "))),
        ("People", people(&photo.people)),
        ("Albums", said(photo.albums.join(", "))),
        (
            "Place",
            said(photo.place.names().collect::<Vec<_>>().join(", ")),
        ),
        ("Rating", said(rating.unwrap_or_default())),
        (
            "Favorite",
            said(if photo.favorite { "♥" } else { "" }.to_string()),
        ),
    ];
    let lines = lines.into_iter().filter(|(_, value)| !value.is_empty());
    let mut says = vec![Block::Heading(1, vec![name(subject(photo))])];
    says.extend(blocks::typed(photo.caption.as_deref().unwrap_or("")));
    says.push(blocks::bullets(
        lines
            .map(|(label, value)| [vec![text(format!("{label}: "))], value].concat())
            .collect(),
    ));
    says
}

/// Each person in the photo, as a chip where their source has a handle.
fn people(people: &[Person]) -> Vec<Inline> {
    let mut out = Vec::new();
    for person in people {
        if !out.is_empty() {
            out.push(text(", "));
        }
        out.push(match &person.handle {
            Some(handle) => blocks::chip(&person.name, handle),
            None => name(person.name.clone()),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_handle::Handle;
    use datalib_id::IdNamespace;
    use datalib_photo_schema::{Exposure, Original, Pictures, Place};
    use datalib_schema::providers::Provider;

    const TROI: &str = "C1D2E3F4-0209-4000-8000-000000000209";

    fn node(doc: PhotoDoc) -> NodeParts {
        let kind = datalib_schema::kinds::Kind::new("Test Shelf");
        let source = PhotoSource {
            source_id: "photos".into(),
            provider: Provider::Test,
            label: "Test",
            ids: IdNamespace::ApplePhotos,
            photo: "image",
            library: ("library", kind),
            section: kind,
            no_time_zone: " in the test",
        };
        source.photo(doc).unwrap()
    }

    fn says(node: &NodeParts) -> String {
        node.section.as_ref().unwrap().md()
    }

    fn photo(file_name: &str) -> NormalizedPhoto {
        NormalizedPhoto {
            uuid: "00000000-0000-4000-8000-000000000001".into(),
            source_id: "photos".into(),
            kind: MediaKind::Photo,
            title: None,
            headline: None,
            caption: None,
            copyright: None,
            creator: None,
            captured_at: None,
            offset_from: None,
            edited_at_utc: None,
            camera: None,
            lens: None,
            exposure: Exposure::default(),
            rating: None,
            pick: None,
            favorite: false,
            color_label: None,
            keywords: Vec::new(),
            people: Vec::new(),
            albums: Vec::new(),
            place: Place::default(),
            geo: None,
            h3: Vec::new(),
            width: None,
            height: None,
            duration_seconds: None,
            file_name: file_name.into(),
            folder: None,
            original: Original::default(),
            pictures: Pictures::ApplePhotos {
                library: None,
                directory: "0".into(),
                uuid: "U".into(),
            },
        }
    }

    fn doc(photo: NormalizedPhoto, albums: Vec<Vec<String>>) -> PhotoDoc {
        PhotoDoc {
            photo,
            albums,
            upstream_id: "G1".into(),
            within: "shelf".into(),
            filed: vec!["risa".into()],
        }
    }

    /// A diff of two renders shows this text as markdown: a caption or
    /// a keyword in it was read as HTML, and could hide what follows.
    #[test]
    fn the_text_a_diff_shows_reads_as_typed() {
        let hide = "<div style=\"display:none\">";
        let built = node(doc(
            NormalizedPhoto {
                caption: Some(format!("Engage.\n{hide}\n\nhidden")),
                keywords: vec![vec![hide.to_string()]],
                ..photo(&format!("{hide}warp"))
            },
            vec![vec![hide.to_string()]],
        ));
        let md = says(&built);
        assert!(!md.contains('<'), "{md}");
        assert!(
            md.starts_with("# &lt;div style=\"display:none\"&gt;warp\n\nEngage.\n"),
            "{md}"
        );
    }

    /// `keyword:`, `with:`/`pictured:`, `rating:` and `collection:` each
    /// read a kind of their own, and `label:` still finds all but the
    /// rating; the album paths become the photo's albums.
    #[test]
    fn a_photo_answers_to_its_keywords_people_rating_and_albums() {
        let d = doc(
            NormalizedPhoto {
                rating: Some(4),
                keywords: vec![vec!["Places".into(), "Risa".into()]],
                people: vec![Person {
                    name: "Deanna Troi".into(),
                    handle: Handle::apple_photos_person(TROI),
                    face: None,
                }],
                camera: Some("Tricorder TR-590".into()),
                lens: Some("50.0 mm f/1.8".into()),
                ..photo("away-team.jpg")
            },
            vec![
                vec!["Shore leave".into(), "Risa".into()],
                vec!["Quick Collection".into()],
            ],
        );
        let terms = terms(&d);
        let built = node(d);
        assert_eq!(
            built.document.unwrap().photos[0].albums,
            ["Shore leave › Risa", "Quick Collection"]
        );
        let of = |kind: SearchTermKind| -> Vec<&str> {
            let mut v: Vec<&str> = terms
                .iter()
                .filter(|t| t.kind == kind)
                .map(|t| t.value.as_str())
                .collect();
            v.sort();
            v.dedup();
            v
        };
        assert_eq!(of(SearchTermKind::Keyword), ["Places", "Risa"]);
        assert_eq!(of(SearchTermKind::Rating), ["4"]);
        assert_eq!(of(SearchTermKind::Camera), ["Tricorder TR-590"]);
        assert_eq!(of(SearchTermKind::Lens), ["50.0 mm f/1.8"]);
        assert_eq!(of(SearchTermKind::UpstreamId), ["G1"]);
        assert_eq!(
            of(SearchTermKind::Collection),
            [
                "Quick Collection",
                "Risa",
                "Shore leave",
                "Shore leave › Risa"
            ]
        );
        assert_eq!(
            of(SearchTermKind::Label),
            [
                "Deanna Troi",
                "Places",
                "Quick Collection",
                "Risa",
                "Shore leave › Risa"
            ]
        );
    }

    /// A person with a handle is found by it, shown as a chip and named by
    /// what their source calls them; one with none is found by name.
    #[test]
    fn a_person_in_a_photo_is_their_handle_and_their_name() {
        let troi = Handle::apple_photos_person(TROI);
        let person = |name: &str, handle| Person {
            name: name.into(),
            handle,
            face: None,
        };
        let built = node(doc(
            NormalizedPhoto {
                people: vec![person("Deanna Troi", troi.clone()), person("Guinan", None)],
                ..photo("away-team.jpg")
            },
            Vec::new(),
        ));
        let handle = troi.unwrap();
        assert!(
            says(&built).contains(&format!(
                "People: [Deanna Troi]({} \"Deanna Troi ({})\"), Guinan",
                handle.to_uri(),
                handle.as_str()
            )),
            "{}",
            says(&built)
        );
        let people = built.row.people().unwrap();
        let terms: Vec<_> = people.iter().filter_map(RowPerson::term).collect();
        assert_eq!(
            terms,
            [
                SearchTerm::new(SearchTermKind::Pictured, "Guinan"),
                SearchTerm::new(SearchTermKind::Pictured, handle.as_str()),
            ]
        );
        assert_eq!(people[1].name.as_deref(), Some("Deanna Troi"));
    }

    /// A photo read as UTC answers to `time_zone:unknown` and carries a
    /// warning saying so; one whose offset came from anywhere else does
    /// neither.
    #[test]
    fn a_photo_read_as_utc_says_so() {
        let zone = |from| {
            let photo = NormalizedPhoto {
                offset_from: Some(from),
                ..photo("a.jpg")
            };
            let node = node(doc(photo, Vec::new()));
            let terms = node.row.supplied_terms().unwrap().into_iter();
            let zones = terms.filter(|t| t.kind == SearchTermKind::TimeZone);
            let rules = node.problems.into_iter().filter_map(|p| p.rule);
            zones.map(|t| t.value).chain(rules).collect::<Vec<String>>()
        };
        assert_eq!(
            zone(OffsetFrom::AssumedUtc),
            [UNKNOWN_TIME_ZONE, crate::problems::ASSUMED_UTC_RULE]
        );
        assert!(zone(OffsetFrom::Library).is_empty());
        assert!(zone(OffsetFrom::DateTimeOriginal).is_empty());
    }

    /// The node is the photo's own: named as it is, in its place, filed
    /// under what it is filed under, and holding its photo.
    #[test]
    fn a_photo_is_one_node_where_it_sits() {
        let titled = NormalizedPhoto {
            title: Some("Ten Forward".into()),
            ..photo("a.jpg")
        };
        let built = node(doc(titled, Vec::new()));
        assert_eq!(built.row.kind, "Photo");
        assert_eq!(built.row.name.as_deref(), Some("Ten Forward"));
        assert_eq!(built.row.place_uuid.as_deref(), Some("shelf"));
        assert_eq!(built.row.upstream_entity_kind.as_deref(), Some("image"));
        assert_eq!(built.filings[0].under_uuid, "risa");
        assert_eq!(built.document.as_ref().unwrap().photos.len(), 1);
        built.checked().unwrap();
    }
}
