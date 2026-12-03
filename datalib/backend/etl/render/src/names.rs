//! What a document's rows, edges, source contacts and photos call people
//! and things, cleaned once for every source as the document is written
//! ([`grid_index::apply_one`](crate::grid_index::apply_one), which both
//! the render store and the grid index write through): a name, a subject
//! or a label loses its bidi controls ([`without_bidi_controls`]), and a
//! source contact loses a name that is someone else's handle
//! ([`NormalizedContact::is_anothers_handle`]). A body (a row's preview,
//! a photo's caption) keeps its controls: right-to-left prose needs them.
//! The page is the renderer's, and its names go through the shared
//! writers (`Title`, `message::chip_link`, `html::escape_name_inline`).
//! One thing here is not a name: a container that is also a row of its
//! document (a thread, a chat) sorts among its siblings as that row does,
//! unless its renderer gave it an order of its own.

use std::borrow::Cow;

use datalib_contact_schema::NormalizedContact;
use datalib_photo_schema::NormalizedPhoto;
use datalib_schema::edges::EdgeRow;
use datalib_schema::grid_rows::GridRow;
use datalib_schema::row_people::RowPerson;
use datalib_schema::search_terms::SearchTerm;

use crate::grid_index::RenderedDocument;
use crate::html::{is_bidi_control, without_bidi_controls};

/// `md` as it is stored. Borrowed when nothing needed changing, which is
/// nearly always, so a document's sections are copied only when it
/// changes.
pub(crate) fn cleaned(md: &RenderedDocument) -> Cow<'_, RenderedDocument> {
    let mut changed = false;
    let mut rows = md.rows.clone();
    for row in &mut rows {
        changed |= clean_row(row);
    }
    let mut edges = md.edges.clone();
    for edge in &mut edges {
        changed |= clean_edge(edge);
    }
    let mut contacts = md.contacts.clone();
    for contact in &mut contacts {
        changed |= clean_contact(contact);
    }
    let mut photos = md.photos.clone();
    for photo in &mut photos {
        changed |= clean_photo(photo);
    }
    let mut data_nodes = md.data_nodes.clone();
    for node in &mut data_nodes {
        changed |= clean_node(node);
        changed |= fill_node_sort_key(node, &rows);
    }
    if !changed {
        return Cow::Borrowed(md);
    }
    Cow::Owned(RenderedDocument {
        document_uuid: md.document_uuid.clone(),
        source_id: md.source_id.clone(),
        upstream_cursor: md.upstream_cursor.clone(),
        render_unit_key: md.render_unit_key.clone(),
        render_version: md.render_version,
        rows,
        sections: md.sections.clone(),
        text_hash_blake3: md.text_hash_blake3.clone(),
        front: md.front.clone(),
        edges,
        contacts,
        data_nodes,
        filings: md.filings.clone(),
        photos,
        problems: md.problems.clone(),
    })
}

/// A container's kind and name are read by a person; the rest are ids,
/// keys and stamps.
fn clean_node(node: &mut datalib_schema::data_nodes::DataNodeRow) -> bool {
    let mut changed = strip(&mut node.kind);
    if let Some(name) = node.name.as_mut() {
        changed |= strip(name);
    }
    changed
}

fn fill_node_sort_key(
    node: &mut datalib_schema::data_nodes::DataNodeRow,
    rows: &[GridRow],
) -> bool {
    if !node.sort_key.is_empty() {
        return false;
    }
    match rows.iter().find(|r| r.uuid == node.uuid) {
        Some(row) if !row.sort_key.is_empty() => {
            node.sort_key = row.sort_key.clone();
            true
        }
        _ => false,
    }
}

/// A string column not named here is an id, a path, a stamp or a body;
/// `every_grid_row_string_is_cleaned_or_kept` lists those, and fails on
/// a new column that is in neither list.
fn clean_row(row: &mut GridRow) -> bool {
    let mut changed = false;
    for s in [&mut row.kind, &mut row.source_label] {
        changed |= strip(s);
    }
    let names = [
        &mut row.author,
        &mut row.contact,
        &mut row.email,
        &mut row.phone,
        &mut row.account,
        &mut row.project,
        &mut row.org_name,
        &mut row.channel,
        &mut row.conversation_name,
    ];
    for s in names.into_iter().flatten() {
        changed |= strip(s);
    }
    changed | clean_supplied_terms(row) | clean_people(row)
}

/// A name shown beside a handle is read by a person, and searched; a
/// handle holds no control to lose.
fn clean_people(row: &mut GridRow) -> bool {
    let Ok(people) = row.people() else {
        return false;
    };
    let shown = |p: &RowPerson| {
        p.name
            .as_deref()
            .is_some_and(|n| n.contains(is_bidi_control))
    };
    if !people.iter().any(shown) {
        return false;
    }
    row.set_people(people.into_iter().filter_map(|p| {
        let name = p.name.as_deref().map(without_bidi_controls);
        RowPerson::new(p.role, p.handle, name.as_deref())
    }));
    true
}

/// A supplied term is searched for and, for a conversation with no
/// title, drawn as its Subject; a handle holds no control to lose.
fn clean_supplied_terms(row: &mut GridRow) -> bool {
    let Ok(terms) = row.supplied_terms() else {
        return false;
    };
    if !terms.iter().any(|t| t.value.contains(is_bidi_control)) {
        return false;
    }
    row.set_supplied_terms(
        terms
            .into_iter()
            .map(|t| SearchTerm::new(t.kind, without_bidi_controls(&t.value))),
    );
    true
}

fn clean_edge(edge: &mut EdgeRow) -> bool {
    edge.label.as_mut().is_some_and(strip)
}

fn clean_contact(contact: &mut NormalizedContact) -> bool {
    let before = contact.names.clone();
    let mut names: Vec<String> = Vec::with_capacity(contact.names.len());
    for mut name in std::mem::take(&mut contact.names) {
        strip(&mut name);
        if !contact.is_anothers_handle(&name) && !names.contains(&name) {
            names.push(name);
        }
    }
    let mut changed = names != before;
    contact.names = names;
    for s in [&mut contact.org, &mut contact.title].into_iter().flatten() {
        changed |= strip(s);
    }
    for s in contact.groups.iter_mut().chain(&mut contact.members) {
        changed |= strip(s);
    }
    changed
}

/// The caption is prose and keeps its controls; the paths in `original`
/// and `pictures` find the file and stay as the source wrote them.
fn clean_photo(photo: &mut NormalizedPhoto) -> bool {
    let mut changed = strip(&mut photo.file_name);
    let place = &mut photo.place;
    let labels = [
        &mut photo.title,
        &mut photo.headline,
        &mut photo.copyright,
        &mut photo.creator,
        &mut photo.camera,
        &mut photo.lens,
        &mut photo.color_label,
        &mut photo.folder,
        &mut place.location,
        &mut place.city,
        &mut place.state,
        &mut place.country,
    ];
    for s in labels.into_iter().flatten() {
        changed |= strip(s);
    }
    let lists = photo
        .keywords
        .iter_mut()
        .flatten()
        .chain(&mut photo.albums)
        .chain(photo.people.iter_mut().map(|p| &mut p.name));
    for s in lists {
        changed |= strip(s);
    }
    changed
}

fn strip(s: &mut String) -> bool {
    let has = s.contains(is_bidi_control);
    if has {
        *s = without_bidi_controls(s);
    }
    has
}

#[cfg(test)]
mod tests {
    use datalib_contact_schema::{ContactHandle, ContactKind};
    use datalib_photo_schema::{Exposure, MediaKind, Original, Person, Pictures, Place};
    use datalib_schema::grid_rows::GridRowBuilder;
    use datalib_schema::providers::Provider;
    use datalib_schema::row_people::PersonRole;
    use datalib_schema::search_terms::SearchTermKind;

    use crate::indexed_markdown::IndexedMarkdownStore;

    use super::*;

    const RLO: &str = "\u{202E}";

    /// What the store gives back for `md` once it is written, the way
    /// every caller of the store writes one.
    fn stored(md: RenderedDocument) -> RenderedDocument {
        let td = tempfile::tempdir().unwrap();
        let dir = td.path();
        let st = IndexedMarkdownStore::open(dir).unwrap();
        st.put_document(&md).unwrap();
        st.commit("one document").unwrap();
        st.close();
        let rd = IndexedMarkdownStore::open_for_reading(dir, None)
            .unwrap()
            .expect("a committed store is readable");
        let pin = rd.pin().unwrap().clone();
        let mut docs = rd.documents_matching(None, &pin).unwrap();
        rd.close();
        docs.pop().expect("one document")
    }

    fn doc(row: GridRow) -> RenderedDocument {
        RenderedDocument {
            document_uuid: "md-1".into(),
            source_id: "src".into(),
            upstream_cursor: None,
            render_unit_key: None,
            render_version: 1,
            rows: vec![row],
            sections: Vec::new(),
            front: Default::default(),
            text_hash_blake3: None,
            edges: Vec::new(),
            contacts: Vec::new(),
            data_nodes: Vec::new(),
            filings: Vec::new(),
            photos: Vec::new(),
            problems: Vec::new(),
        }
    }

    fn row() -> GridRowBuilder {
        GridRow::builder()
            .uuid("row-1")
            .provider(Provider::Test)
            .kind(datalib_schema::kinds::Kind::new("Event"))
            .source_label("Test")
            .conversation_uuid("md-1")
            .document_uuid(Some("md-1".to_string()))
            .body("Orders \u{202E}exe.live stays as written in a body")
            .is_document(true)
            .item_count(Some(1))
    }

    /// A chat's container sorts among a channel's threads by when its
    /// document row says it started; one its renderer ordered keeps that
    /// order, and one with no row of its own keeps none.
    #[test]
    fn a_container_with_a_row_sorts_as_its_row() {
        use datalib_schema::data_nodes::DataNodeRow;
        let mut d = doc(row()
            .created_at(Some("2026-03-01T09:00:00-05:00".to_string()))
            .build()
            .unwrap());
        d.data_nodes = vec![
            DataNodeRow::new(
                "md-1",
                "row-1",
                "src",
                datalib_schema::kinds::Kind::new("Chat"),
            ),
            DataNodeRow::new(
                "md-1",
                "channel",
                "src",
                datalib_schema::kinds::Kind::new("Channel"),
            ),
        ];
        let cleaned_doc = cleaned(&d);
        let keys: Vec<&str> = cleaned_doc
            .data_nodes
            .iter()
            .map(|n| n.sort_key.as_str())
            .collect();
        assert_eq!(keys, ["2026-03-01T14:00:00.000000Z", ""]);

        d.data_nodes = vec![DataNodeRow::new(
            "md-1",
            "row-1",
            "src",
            datalib_schema::kinds::Kind::new("Chat"),
        )
        .sort_key(Some("0007".into()))];
        assert!(matches!(super::cleaned(&d), Cow::Borrowed(_)));
    }

    fn photo() -> NormalizedPhoto {
        NormalizedPhoto {
            uuid: "row-1".into(),
            source_id: "src".into(),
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
            file_name: "ten_forward.jpg".into(),
            folder: None,
            original: Original::default(),
            pictures: Pictures::Lightroom {
                catalog: None,
                image_id_local: 1,
                file_uuid: "F1".into(),
            },
        }
    }

    /// A right-to-left override showed `evil.exe` as `exe.live` in the
    /// grid's Author, Subject and Calendar columns, and in a contact's
    /// name, for any source: none of them went through chat-common.
    #[test]
    fn every_source_s_rows_and_contacts_lose_their_bidi_controls() {
        let r = row()
            .author(format!("Pic{RLO}ard"))
            .contact(format!("Wo{RLO}rf"))
            .channel(format!("Bridge {RLO}werC"))
            .conversation_name(format!("Orders {RLO}exe.live"))
            .org_name("\u{2067}Starfleet\u{2069}".to_string())
            .build()
            .unwrap();
        let mut troi = NormalizedContact::new("src", "troi", ContactKind::Person);
        troi.names = vec![format!("Deanna {RLO}Troi"), "Deanna\u{200F}".into()];
        troi.org = Some(format!("{RLO}Betazed"));
        troi.groups = vec![format!("Bridge{RLO}")];
        let got = stored(RenderedDocument {
            contacts: vec![troi],
            ..doc(r)
        });

        let row = &got.rows[0];
        assert_eq!(row.author.as_deref(), Some("Picard"));
        assert_eq!(row.contact.as_deref(), Some("Worf"));
        assert_eq!(row.channel.as_deref(), Some("Bridge werC"));
        assert_eq!(row.conversation_name.as_deref(), Some("Orders exe.live"));
        assert_eq!(row.org_name.as_deref(), Some("Starfleet"));
        let troi = &got.contacts[0];
        assert_eq!(troi.names, ["Deanna Troi", "Deanna\u{200F}"], "marks stay");
        assert_eq!(troi.org.as_deref(), Some("Betazed"));
        assert_eq!(troi.groups, ["Bridge"]);
    }

    /// A forged `From: "picard@enterprise.org" <q@continuum.test>` named
    /// Q's record after Picard's address, and the search then knew Q by
    /// it. A name that is a handle the record holds stays.
    #[test]
    fn a_contact_loses_a_name_that_is_someone_else_s_handle() {
        let mut q = NormalizedContact::new("mail", "email:q@continuum.test", ContactKind::Person);
        q.handles = vec![ContactHandle::email(None, "q@continuum.test")];
        q.names = vec![
            "picard@enterprise.org".into(),
            "picard\u{202E}@enterprise.org".into(),
            "+1 202 555 0101".into(),
            "Q".into(),
            "q@continuum.test".into(),
        ];
        let got = stored(RenderedDocument {
            contacts: vec![q],
            ..doc(row().build().unwrap())
        });
        assert_eq!(got.contacts[0].names, ["Q", "q@continuum.test"]);
    }

    /// A diff group's documents are written straight to the store, never
    /// through `emit_doc`, and kept their controls.
    #[test]
    fn a_document_written_straight_to_the_store_is_cleaned_too() {
        let r = row().author(format!("Pic{RLO}ard")).build().unwrap();
        let got = stored(doc(r));
        assert_eq!(got.rows[0].author.as_deref(), Some("Picard"));
    }

    /// A contact's own row showed its address and number in the grid's
    /// Email and Phone columns as the card wrote them, overrides and all.
    #[test]
    fn a_row_s_email_phone_kind_and_source_label_lose_their_controls() {
        let r = row()
            .stored_kind(format!("Ev{RLO}ent"))
            .source_label(format!("Te{RLO}st"))
            .email(Some(format!("worf{RLO}@enterprise.org")))
            .phone(Some(format!("+1 202 555 {RLO}0101")))
            .build()
            .unwrap();
        let got = stored(doc(r));
        let row = &got.rows[0];
        assert_eq!(row.kind, "Event");
        assert_eq!(row.source_label, "Test");
        assert_eq!(row.email.as_deref(), Some("worf@enterprise.org"));
        assert_eq!(row.phone.as_deref(), Some("+1 202 555 0101"));
        assert!(row.preview.contains(RLO), "a body keeps its controls");
    }

    /// A direct message's Subject is drawn from its supplied terms, by the
    /// name shown where the other party has no handle; a label is shown
    /// as it is searched.
    #[test]
    fn a_row_s_supplied_terms_lose_their_controls() {
        let mut r = row().build().unwrap();
        r.set_supplied_terms([
            SearchTerm::new(SearchTermKind::Subject, format!("Gu{RLO}inan")),
            SearchTerm::new(SearchTermKind::Label, format!("Ten {RLO}Forward")),
            SearchTerm::new(SearchTermKind::To, "email:guinan@enterprise.org"),
        ]);
        let got = stored(doc(r));
        let values: Vec<String> = got.rows[0]
            .supplied_terms()
            .unwrap()
            .into_iter()
            .map(|t| t.value)
            .collect();
        assert_eq!(
            values,
            ["Ten Forward", "Guinan", "email:guinan@enterprise.org"]
        );
    }

    #[test]
    fn an_edge_s_label_loses_its_controls() {
        let mut d = doc(row().build().unwrap());
        d.edges = vec![EdgeRow {
            kind: datalib_schema::edges::EdgeKind::Link.as_i64(),
            edge_uuid: "e-1".into(),
            src_document_uuid: "md-1".into(),
            src_anchor_uuid: None,
            dst_document_uuid: "md-2".into(),
            dst_anchor_uuid: None,
            label: Some(format!("url{RLO}-target")),
        }];
        let got = stored(d);
        assert_eq!(got.edges[0].label.as_deref(), Some("url-target"));
    }

    /// A Lightroom title, keyword or place written with an override
    /// showed reordered in the photos applet's sheet and on its tiles.
    #[test]
    fn a_photo_s_labels_lose_their_controls_and_its_caption_keeps_them() {
        let mut p = photo();
        p.title = Some(format!("Ten {RLO}Forward"));
        p.headline = Some(format!("Guinan{RLO}"));
        p.caption = Some(format!("A quiet {RLO}evening"));
        p.copyright = Some(format!("{RLO}Starfleet"));
        p.creator = Some(format!("Da{RLO}ta"));
        p.camera = Some(format!("Tri{RLO}corder"));
        p.lens = Some(format!("{RLO}50mm"));
        p.color_label = Some(format!("Re{RLO}d"));
        p.keywords = vec![vec![format!("Ship{RLO}"), format!("Bar{RLO}")]];
        p.people = vec![Person {
            name: format!("Gui{RLO}nan"),
            face: None,
        }];
        p.albums = vec![format!("Enter{RLO}prise")];
        p.place = Place {
            location: Some(format!("Ten {RLO}Forward")),
            city: Some(format!("{RLO}Deck 10")),
            state: Some(format!("Sector{RLO} 001")),
            country: Some(format!("Feder{RLO}ation")),
        };
        p.file_name = format!("ten_forward{RLO}gpj.exe");
        p.folder = Some(format!("{RLO}2369"));
        let mut d = doc(row().build().unwrap());
        d.photos = vec![p];
        let got = &stored(d).photos[0];
        assert_eq!(got.title.as_deref(), Some("Ten Forward"));
        assert_eq!(got.headline.as_deref(), Some("Guinan"));
        assert_eq!(got.copyright.as_deref(), Some("Starfleet"));
        assert_eq!(got.creator.as_deref(), Some("Data"));
        assert_eq!(got.camera.as_deref(), Some("Tricorder"));
        assert_eq!(got.lens.as_deref(), Some("50mm"));
        assert_eq!(got.color_label.as_deref(), Some("Red"));
        assert_eq!(got.keywords, [["Ship", "Bar"]]);
        assert_eq!(got.people[0].name, "Guinan");
        assert_eq!(got.albums, ["Enterprise"]);
        assert_eq!(got.place.location.as_deref(), Some("Ten Forward"));
        assert_eq!(got.place.city.as_deref(), Some("Deck 10"));
        assert_eq!(got.place.state.as_deref(), Some("Sector 001"));
        assert_eq!(got.place.country.as_deref(), Some("Federation"));
        assert_eq!(got.file_name, "ten_forwardgpj.exe");
        assert_eq!(got.folder.as_deref(), Some("2369"));
        assert_eq!(
            got.caption.as_deref(),
            Some(format!("A quiet {RLO}evening").as_str()),
            "a caption is prose"
        );
    }

    #[test]
    fn a_document_with_nothing_to_clean_is_not_copied() {
        let d = doc(row().author("Picard".to_string()).build().unwrap());
        assert!(matches!(cleaned(&d), Cow::Borrowed(_)));
    }

    /// Every string column of `GridRow` is either cleaned or listed here
    /// as one a person does not read as a name: an id, a path, a stamp,
    /// a body. A column added to `GridRow` fails this until it is put in
    /// `clean_row` or here.
    #[test]
    fn every_grid_row_string_is_cleaned_or_kept() {
        const KEPT: &[&str] = &[
            "uuid",
            "provider",
            "created_at",
            "modified_at",
            "touched_at",
            "author_handle",
            "org_uuid",
            "conversation_uuid",
            "parent_uuid",
            "sort_key",
            "read_uuid",
            "place_uuid",
            "preview",
            "body_hash_blake3",
            "source_id",
            "source_url",
            "git_sha",
            "upstream_id",
            "upstream_entity_kind",
            "upstream_account",
            "notion_page_uuid",
            "notion_block_uuid",
            "document_uuid",
            "diff_status",
            "diff_changed_columns",
            "image",
        ];
        let base = serde_json::to_value(row().build().unwrap()).unwrap();
        let columns = base.as_object().unwrap().keys().cloned();
        let mut strings = Vec::new();
        for column in columns {
            let mut v = base.clone();
            v[&column] = if column == "supplied_terms" {
                let term = SearchTerm::new(SearchTermKind::Subject, format!("a{RLO}b"));
                datalib_schema::search_terms::encode_supplied([term]).into()
            } else if column == "people" {
                let shown = format!("a{RLO}b");
                let person = RowPerson::new(PersonRole::To, None, Some(&shown));
                datalib_schema::row_people::encode_people(person).into()
            } else {
                format!("a{RLO}b").into()
            };
            let Ok(mut r) = serde_json::from_value::<GridRow>(v) else {
                continue; // not a string column
            };
            strings.push(column.clone());
            let was_cleaned = clean_row(&mut r);
            let kept = KEPT.contains(&column.as_str());
            assert!(
                was_cleaned != kept,
                "GridRow.{column}: clean it in `clean_row` if a person reads it \
                 as a name or a label, or add it to KEPT if it is an id, a path, \
                 a stamp or a body"
            );
        }
        for k in KEPT {
            assert!(
                strings.iter().any(|s| s == k),
                "KEPT names {k}, not a column"
            );
        }
    }
}
