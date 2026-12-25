//! Whatever order the files of a work come, change and go in, the nodes
//! are the ones a run from nothing makes: `World` checks that after each
//! change.

use std::collections::BTreeSet;

use datalib_etl_organize_replay::World;
use datalib_etl_perseus::ingest::schema_raw::full_ddl;
use datalib_etl_perseus_render::ids;
use datalib_etl_perseus_render::organize::Perseus;

const GRC: &str = "tlg0003.tlg001.perseus-grc2.xml";
const ENG: &str = "tlg0003.tlg001.perseus-eng6.xml";
const CTS: &str = "__cts__.xml";

/// Chapter 1.1, whose sections 1, 2, … say `says`.
fn tei(says: &[&str]) -> String {
    let sections = says.iter().zip(1..);
    let sections = sections.map(|(s, n)| format!(r#"<div subtype="section" n="{n}">{s}</div>"#));
    let sections: String = sections.collect();
    format!(
        r#"<TEI><text><body><div type="edition"><div subtype="book" n="1">
             <div subtype="chapter" n="1">{sections}</div>
           </div></div></body></text></TEI>"#
    )
}

fn cts(eng: &str) -> String {
    format!(
        r#"<work><translation urn="urn:cts:greekLit:tlg0003.tlg001.perseus-eng6">
             <label>{eng}</label></translation></work>"#
    )
}

struct Library(World<Perseus>);

impl Library {
    /// The Greek is aligned with the English, a sentence to a sentence,
    /// which needs no model.
    async fn new() -> Self {
        let pair = ["perseus-grc2", "perseus-eng6"].map(str::to_string);
        let source = Perseus::new("tng".into(), &[pair]);
        Library(World::new(source, &full_ddl()).await)
    }

    async fn put(&self, name: &str, says: &str) -> BTreeSet<String> {
        let blake3 = self.0.keep(says.as_bytes(), "application/xml").await;
        let row = format!(
            "INSERT INTO perseus_files (id, owner_id, name, blake3) \
             VALUES ('{name}', '', '{name}', '{blake3}') \
             ON CONFLICT (id) DO UPDATE SET blake3 = excluded.blake3"
        );
        self.0.after(&[&row]).await
    }

    async fn remove(&self, name: &str) -> BTreeSet<String> {
        let gone = format!("DELETE FROM perseus_files WHERE name = '{name}'");
        self.0.after(&[&gone]).await
    }

    fn chapter(&self, edition: &str) -> String {
        self.0.page(&ids::chapter("tng", "1", "1", edition).uuid)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_an_edition_its_books_chapters_and_sections() {
    let library = Library::new().await;
    let nodes = library.put(GRC, &tei(&["Ἕν.", "Δύο."])).await;
    let grc = [
        "Work Thucydides, Histories",
        "Edition grc2 < Thucydides, Histories",
        "Book Thucydides Book 1 < Thucydides, Histories",
        "Chapter 1.1 grc2 < grc2",
        "Section urn:cts:greekLit:tlg0003.tlg001.perseus-grc2:1.1.1 < 1.1 grc2",
        "Section urn:cts:greekLit:tlg0003.tlg001.perseus-grc2:1.1.2 < 1.1 grc2",
        // A section has no name.
        "Sentence urn:cts:greekLit:tlg0003.tlg001.perseus-grc2:1.1.1#0 < nothing held",
        "Sentence urn:cts:greekLit:tlg0003.tlg001.perseus-grc2:1.1.2#0 < nothing held",
    ];
    assert_eq!(nodes, grc.map(str::to_string).into());
    let page = library.chapter("perseus-grc2");
    assert!(page.contains("### 1.1.1"), "{page}");
    assert!(page.contains("Δύο."), "{page}");

    let nodes = library.put(ENG, &tei(&["One."])).await;
    assert!(nodes.contains("Chapter 1.1 eng6 < eng6"), "{nodes:?}");
    library.remove(GRC).await;
    let nodes = library.remove(ENG).await;
    assert!(nodes.is_empty(), "{nodes:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edition_and_its_chapters_have_the_title_the_catalog_gives() {
    let library = Library::new().await;
    library.put(ENG, &tei(&["One."])).await;
    let nodes = library.put(CTS, &cts("The War")).await;
    assert!(nodes.contains("Chapter 1.1 The War < The War"), "{nodes:?}");
    let page = library.chapter("perseus-eng6");
    assert!(page.contains("Thucydides 1.1 — The War"), "{page}");

    let nodes = library.put(CTS, &cts("The Whole War")).await;
    assert!(nodes.contains("Chapter 1.1 The Whole War < The Whole War"));
    let nodes = library.remove(CTS).await;
    assert!(nodes.contains("Chapter 1.1 eng6 < eng6"), "{nodes:?}");
}

/// A sentence links to the one that says the same in the other edition,
/// from either side, whichever file came first.
#[tokio::test(flavor = "multi_thread")]
async fn a_sentence_links_to_its_like_in_the_other_edition() {
    let library = Library::new().await;
    let [grc, eng] = ["perseus-grc2", "perseus-eng6"];
    library.put(ENG, &tei(&["One.", "Two."])).await;
    assert_eq!(library.0.links().await, BTreeSet::new());

    library.put(GRC, &tei(&["Ἕν."])).await;
    let doc = |edition| ids::chapter("tng", "1", "1", edition).uuid;
    let first = |edition| ids::sentence("tng", "1", "1", "1", edition, 0).uuid;
    let both = [
        [doc(grc), String::new(), doc(eng), String::new()],
        [doc(eng), String::new(), doc(grc), String::new()],
        [doc(grc), first(grc), doc(eng), first(eng)],
        [doc(eng), first(eng), doc(grc), first(grc)],
    ];
    assert_eq!(library.0.links().await, both.into());
    assert!(library.chapter(eng).contains(&first(eng)));

    library.put(GRC, &tei(&["Ἕν.", "Δύο."])).await;
    assert_eq!(library.0.links().await.len(), 6);
    library.remove(GRC).await;
    assert_eq!(library.0.links().await, BTreeSet::new());
}
