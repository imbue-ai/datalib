//! A Google Slides deck's native JSON (the Slides API's
//! `presentations.get`) as `doc-common` blocks: each slide under a
//! heading, what is on it in reading order, and its speaker notes after
//! it. Pure. TRANSLATE.md says what is left out.

use std::collections::HashMap;

use datalib_etl_doc_common::{Block, Inline, Marks, Table};
use serde_json::Value;

use crate::doc::{nest, style_marks, text_of, unknown_key, DocBody, ListItem, MissingImage};
use crate::unsupported::Unsupported;

/// The kinds of page element there are. A `line` and a
/// `speakerSpotlight` (a frame for the presenter's camera) show nothing.
const ELEMENT_KEYS: &[&str] = &[
    "objectId",
    "size",
    "transform",
    "title",
    "description",
    "shape",
    "image",
    "table",
    "elementGroup",
    "video",
    "sheetsChart",
    "line",
    "wordArt",
    "speakerSpotlight",
];

/// `images` maps the JSON pointer of each image link the download took
/// out to the image's address in the blob store.
pub fn convert(native: &Value, images: &HashMap<String, String>) -> DocBody {
    let mut cx = Cx {
        images,
        slide: None,
        out: DocBody::default(),
    };
    for (i, slide) in array(native, "slides").iter().enumerate() {
        cx.slide(&format!("/slides/{i}"), i + 1, slide);
    }
    cx.out
}

struct Cx<'a> {
    images: &'a HashMap<String, String>,
    /// The `objectId` of the slide being read.
    slide: Option<String>,
    out: DocBody,
}

impl Cx<'_> {
    /// The slide's title as its heading ("Slide 3" where it has none),
    /// then everything else on it, then its speaker notes.
    fn slide(&mut self, pointer: &str, n: usize, slide: &Value) {
        self.slide = object_id(slide);
        if self.slide.is_none() {
            self.out.headings_unkeyed.push(pointer.to_string());
        }
        let elements = in_reading_order(slide, &format!("{pointer}/pageElements"));
        let title = elements.iter().find(|(_, el)| is_title(el));
        let heading = title
            .map(|(_, el)| title_runs(el))
            .filter(|runs| !Block::Para(runs.clone()).is_empty())
            .unwrap_or_else(|| vec![Inline::plain(&format!("Slide {n}"))]);
        self.out.blocks.push(Block::Heading {
            level: 1,
            content: heading,
            id: self.slide.clone(),
        });
        for (at, el) in &elements {
            if !is_title(el) {
                let blocks = self.element(at, el);
                self.out.blocks.extend(blocks);
            }
        }
        if let Some((at, notes)) = speaker_notes(slide, pointer) {
            let blocks = self.element(&at, notes);
            if !blocks.is_empty() {
                self.out.blocks.push(Block::Details {
                    summary: vec![Inline::plain("Speaker notes")],
                    blocks,
                });
            }
        }
    }

    fn element(&mut self, pointer: &str, el: &Value) -> Vec<Block> {
        if let Some(unknown) = unknown_key(el, ELEMENT_KEYS) {
            return vec![self.unsupported(unknown, pointer, el)];
        }
        if let Some(shape) = el.get("shape") {
            if placeholder(el) == Some("SLIDE_NUMBER") {
                return Vec::new();
            }
            return text_blocks(shape.get("text"));
        }
        if el.get("image").is_some() {
            let image = self.image(el, &format!("{pointer}/image/contentUrl"), "image");
            return vec![Block::Para(vec![image])];
        }
        if el.get("sheetsChart").is_some() {
            let chart = self.image(el, &format!("{pointer}/sheetsChart/contentUrl"), "chart");
            return vec![Block::Para(vec![chart])];
        }
        if let Some(t) = el.get("table") {
            return table(t).into_iter().collect();
        }
        if let Some(group) = el.get("elementGroup") {
            return in_reading_order(group, &format!("{pointer}/elementGroup/children"))
                .into_iter()
                .flat_map(|(at, child)| self.element(&at, child))
                .collect();
        }
        if let Some(video) = el.get("video") {
            let link = video.get("url").and_then(Value::as_str);
            let name = name_of(el).unwrap_or("Video");
            return vec![Block::Para(vec![Inline::Text(
                name.to_string(),
                Marks {
                    link: link.map(str::to_string),
                    ..Marks::default()
                },
            )])];
        }
        if let Some(text) = el.pointer("/wordArt/renderedText").and_then(Value::as_str) {
            return vec![Block::Para(vec![Inline::plain(text)])];
        }
        Vec::new()
    }

    /// An image by where its link was. `alt` is what it is called when
    /// the deck gives it no title or description.
    fn image(&mut self, el: &Value, pointer: &str, alt: &str) -> Inline {
        let alt = name_of(el).unwrap_or(alt).to_string();
        let src = self.images.get(pointer).cloned();
        if src.is_none() {
            self.out.images_missing.push(MissingImage {
                pointer: pointer.to_string(),
                name: alt.clone(),
                id: object_id(el),
                slide: self.slide.clone(),
            });
        }
        Inline::Image { alt, src }
    }

    /// The JSON of something not known, kept to show where it was, and
    /// reported.
    fn unsupported(&mut self, key: &str, pointer: &str, value: &Value) -> Block {
        let u = Unsupported::new(key, pointer, value);
        let block = Block::Raw {
            md: u.details(),
            text: String::new(),
        };
        self.out.unsupported.push(u);
        block
    }
}

fn array<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// The elements under `key`'s array, each with its pointer, top to
/// bottom and then left to right, as a person reads the slide. The API
/// lists them back to front.
fn in_reading_order<'v>(parent: &'v Value, pointer: &str) -> Vec<(String, &'v Value)> {
    let key = pointer.rsplit('/').next().unwrap_or_default();
    let mut out: Vec<(String, &Value)> = array(parent, key)
        .iter()
        .enumerate()
        .map(|(i, el)| (format!("{pointer}/{i}"), el))
        .collect();
    let at = |el: &Value, k: &str| {
        el.get("transform")
            .and_then(|t| t.get(k))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    out.sort_by(|(_, a), (_, b)| {
        at(a, "translateY")
            .total_cmp(&at(b, "translateY"))
            .then(at(a, "translateX").total_cmp(&at(b, "translateX")))
    });
    out
}

fn object_id(v: &Value) -> Option<String> {
    v.get("objectId").and_then(Value::as_str).map(String::from)
}

fn placeholder(el: &Value) -> Option<&str> {
    el.pointer("/shape/placeholder/type")
        .and_then(Value::as_str)
}

fn is_title(el: &Value) -> bool {
    matches!(placeholder(el), Some("TITLE" | "CENTERED_TITLE"))
}

fn name_of(el: &Value) -> Option<&str> {
    ["title", "description"]
        .iter()
        .find_map(|k| el.get(*k).and_then(Value::as_str))
        .filter(|s| !s.trim().is_empty())
}

/// A title's paragraphs as one line.
fn title_runs(el: &Value) -> Vec<Inline> {
    let mut out = Vec::new();
    for p in paragraphs(el.pointer("/shape/text")) {
        if Block::Para(p.runs.clone()).is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(Inline::plain(" "));
        }
        out.extend(p.runs);
    }
    out
}

/// The shape on the slide's notes page that holds its speaker notes.
fn speaker_notes<'v>(slide: &'v Value, pointer: &str) -> Option<(String, &'v Value)> {
    let notes = slide.pointer("/slideProperties/notesPage")?;
    let id = notes
        .pointer("/notesProperties/speakerNotesObjectId")
        .and_then(Value::as_str)?;
    let (i, el) = array(notes, "pageElements")
        .iter()
        .enumerate()
        .find(|(_, el)| el.get("objectId").and_then(Value::as_str) == Some(id))?;
    Some((
        format!("{pointer}/slideProperties/notesPage/pageElements/{i}"),
        el,
    ))
}

/// One paragraph of a shape's or a cell's text.
struct Paragraph {
    /// The list it is an item of, its level, and whether it is numbered.
    bullet: Option<(String, u64, bool)>,
    runs: Vec<Inline>,
}

/// A `text`'s elements as paragraphs: each `paragraphMarker` starts one,
/// and the runs after it are its text.
fn paragraphs(text: Option<&Value>) -> Vec<Paragraph> {
    let mut out: Vec<Paragraph> = Vec::new();
    for el in text.map(|t| array(t, "textElements")).unwrap_or_default() {
        if let Some(marker) = el.get("paragraphMarker") {
            let bullet = marker.get("bullet").map(|b| {
                let list = b.get("listId").and_then(Value::as_str).unwrap_or_default();
                let level = b.get("nestingLevel").and_then(Value::as_u64).unwrap_or(0);
                let glyph = b.get("glyph").and_then(Value::as_str).unwrap_or_default();
                let numbered = glyph.starts_with(|c: char| c.is_ascii_alphanumeric());
                (list.to_string(), level, numbered)
            });
            out.push(Paragraph {
                bullet,
                runs: Vec::new(),
            });
            continue;
        }
        let (content, marks) = match (el.get("textRun"), el.get("autoText")) {
            (Some(run), _) => (run.get("content"), style_marks(run.get("style"))),
            (None, Some(auto)) => (auto.get("content"), style_marks(auto.get("style"))),
            (None, None) => continue,
        };
        let text = text_of(content.and_then(Value::as_str).unwrap_or_default());
        if text.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push(Paragraph {
                bullet: None,
                runs: Vec::new(),
            });
        }
        if let Some(p) = out.last_mut() {
            p.runs.push(Inline::Text(text, marks));
        }
    }
    out
}

/// A shape's or a cell's text as blocks: a run of bulleted paragraphs a
/// list, nested by their levels.
fn text_blocks(text: Option<&Value>) -> Vec<Block> {
    let mut out = Vec::new();
    let mut list: Vec<ListItem> = Vec::new();
    for p in paragraphs(text) {
        let para = Block::Para(p.runs);
        if para.is_empty() {
            continue;
        }
        match p.bullet {
            Some((list_id, level, ordered)) => list.push(ListItem {
                level,
                ordered,
                list_id,
                blocks: vec![para],
            }),
            None => {
                out.extend(nest(&std::mem::take(&mut list)));
                out.push(para);
            }
        }
    }
    out.extend(nest(&list));
    out
}

/// A table, its first row the header. `None` for one with no text.
fn table(t: &Value) -> Option<Block> {
    let mut rows: Vec<Vec<Vec<Block>>> = array(t, "tableRows")
        .iter()
        .map(|row| {
            array(row, "tableCells")
                .iter()
                .map(|cell| text_blocks(cell.get("text")))
                .collect()
        })
        .collect();
    if rows.iter().flatten().all(Vec::is_empty) {
        return None;
    }
    let header = rows.remove(0);
    Some(Block::Table(Table {
        header: Some(header),
        rows,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_doc_common::markdown;
    use serde_json::json;

    fn text(paras: &[(&str, Option<Value>)]) -> Value {
        let mut els = Vec::new();
        for (t, bullet) in paras {
            let mut marker = json!({"style": {}});
            if let Some(b) = bullet {
                marker["bullet"] = b.clone();
            }
            els.push(json!({"paragraphMarker": marker}));
            els.push(json!({"textRun": {"content": format!("{t}\n"), "style": {}}}));
        }
        json!({"textElements": els})
    }

    fn shape(kind: Option<&str>, y: f64, paras: &[(&str, Option<Value>)]) -> Value {
        let mut s = json!({"shapeType": "TEXT_BOX", "text": text(paras)});
        if let Some(k) = kind {
            s["placeholder"] = json!({"type": k});
        }
        json!({"objectId": format!("s{y}"), "transform": {"translateX": 0, "translateY": y},
               "shape": s})
    }

    fn render(native: Value) -> String {
        markdown(&convert(&native, &HashMap::new()).blocks)
    }

    /// The API lists a slide's elements back to front; a person reads
    /// them top to bottom.
    #[test]
    fn a_slide_is_its_title_then_what_is_on_it_top_to_bottom() {
        let md = render(json!({"slides": [{"pageElements": [
            shape(None, 300.0, &[("Engage.", None)]),
            shape(Some("SLIDE_NUMBER"), 400.0, &[("1", None)]),
            shape(Some("TITLE"), 0.0, &[("Away team", None)]),
            shape(Some("BODY"), 100.0, &[("Beam down to Deneb IV.", None)]),
        ]}, {"pageElements": [shape(None, 0.0, &[("No title here.", None)])]}]}));
        assert_eq!(
            md,
            "# Away team\n\nBeam down to Deneb IV.\n\nEngage.\n\n# Slide 2\n\nNo title here."
        );
    }

    #[test]
    fn bullets_nest_by_level_and_a_numbered_glyph_is_an_ordered_list() {
        let b = |level: u64, glyph: &str| {
            Some(json!({"listId": "l1", "nestingLevel": level, "glyph": glyph}))
        };
        let md = render(
            json!({"slides": [{"pageElements": [shape(Some("BODY"), 0.0, &[
            ("Crew:", None),
            ("Riker", b(0, "●")),
            ("Data", b(1, "○")),
            ("Worf", b(0, "●")),
        ]), shape(None, 50.0, &[("Scan", b(0, "1.")), ("Report", b(0, "2."))])]}]}),
        );
        assert_eq!(
            md,
            "# Slide 1\n\nCrew:\n\n- Riker\n    - Data\n- Worf\n\n1. Scan\n1. Report"
        );
    }

    #[test]
    fn a_table_an_image_and_the_speaker_notes() {
        let cell = |t: &str| json!({"text": text(&[(t, None)])});
        let images = HashMap::from([(
            "/slides/0/pageElements/1/image/contentUrl".to_string(),
            "blob:ship".to_string(),
        )]);
        let body = convert(
            &json!({"slides": [{"pageElements": [
                {"objectId": "t", "transform": {"translateY": 10},
                 "table": {"tableRows": [
                     {"tableCells": [cell("Officer"), cell("Post")]},
                     {"tableCells": [cell("Worf"), {}]}]}},
                {"objectId": "i", "title": "The Enterprise", "transform": {"translateY": 0},
                 "image": {"sourceUrl": "https://example.test/e.png"}},
                {"objectId": "c", "transform": {"translateY": 20}, "sheetsChart": {}},
            ], "slideProperties": {"notesPage": {
                "notesProperties": {"speakerNotesObjectId": "n"},
                "pageElements": [shape(Some("SLIDE_IMAGE"), 0.0, &[]),
                                 {"objectId": "n", "shape": {"text": text(&[("Mind the time.", None)])}}]}}}]}),
            &images,
        );
        assert_eq!(
            markdown(&body.blocks),
            "# Slide 1\n\n![The Enterprise](blob:ship)\n\n\
             | Officer | Post |\n| --- | --- |\n| Worf |  |\n\n*(image not downloaded: chart)*\n\n\
             <details>\n\n<summary>Speaker notes</summary>\n\nMind the time.\n\n</details>"
        );
        assert_eq!(
            body.images_missing,
            [MissingImage {
                pointer: "/slides/0/pageElements/2/sheetsChart/contentUrl".to_string(),
                name: "chart".to_string(),
                id: Some("c".to_string()),
                slide: None,
            }]
        );
    }

    #[test]
    fn a_group_reads_its_children_a_video_is_a_link_and_the_unknown_is_shown() {
        let body = convert(
            &json!({"slides": [{"pageElements": [
                {"objectId": "g", "elementGroup": {"children": [
                    shape(None, 50.0, &[("Second", None)]),
                    shape(None, 10.0, &[("First", None)]),
                ]}},
                {"objectId": "v", "transform": {"translateY": 100},
                 "video": {"url": "https://example.test/v", "source": "YOUTUBE"}},
                {"objectId": "l", "transform": {"translateY": 150}, "line": {}},
                {"objectId": "h", "transform": {"translateY": 200}, "holodeckProgram": {}},
            ]}]}),
            &HashMap::new(),
        );
        let md = markdown(&body.blocks);
        assert!(
            md.starts_with(
                "# Slide 1\n\nFirst\n\nSecond\n\n[Video](https://example.test/v)\n\n\
                 <details class=\"unsupported-json\">"
            ),
            "{md}"
        );
        assert_eq!(body.unsupported[0].key, "holodeckProgram");
        assert_eq!(body.unsupported[0].pointer, "/slides/0/pageElements/3");
    }
}
