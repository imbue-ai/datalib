//! Draws each document as it is stored, the way its reader and the search
//! index will draw it later. What they draw is a function of what is
//! stored, so a piece that cannot be drawn is found here, where a problem
//! can be filed, rather than when a person opens the page.

use std::borrow::Cow;

use datalib_etl::run_problems::catching_panics;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_search_index::text;

use crate::blocks::Block;
use crate::grid_index::RenderedDocument;
use crate::indexed_markdown::KeptSection;
use crate::processor::document_failed;
use crate::section::{self, Kept, Section};

/// What stands in for a piece that cannot be drawn, so the rest of its
/// document can be.
const NOT_DRAWN: &str = "This could not be shown.";

/// `md` as it can be drawn: itself, or with a stand-in for each piece that
/// cannot be, and a problem on its node saying why.
pub(crate) fn drawable(md: &RenderedDocument) -> Cow<'_, RenderedDocument> {
    let Err(why) = draws(md) else {
        return Cow::Borrowed(md);
    };
    let mut md = md.clone();
    let mut problems = Vec::new();
    for at in 0..md.sections.len() {
        let alone = Section {
            order_key: None,
            ..md.sections[at].clone()
        };
        let Err(why) = draws(&holding(&md.document_uuid, vec![alone])) else {
            continue;
        };
        let piece = &mut md.sections[at];
        problems.push(ProblemRow::new(
            &md.source_id,
            Stage::Render,
            Scope::Markdown(&md.document_uuid),
            piece.uuid.as_deref(),
            Severity::Error,
            Problem::record(Reason::RenderFailed, &format!("{why:#}")),
        ));
        piece.kept = Kept::Whole;
        piece.says = vec![Block::Plain(NOT_DRAWN.to_string())];
    }
    if draws(&md).is_err() {
        problems.push(document_failed(
            &md.source_id,
            &md.document_uuid,
            &format!("{why:#}"),
        ));
    }
    md.problems.extend(problems);
    Cow::Owned(md)
}

/// A document with no nodes: enough to draw `sections` in.
fn holding(document_uuid: &str, sections: Vec<Section>) -> RenderedDocument {
    RenderedDocument {
        document_uuid: document_uuid.to_string(),
        source_id: String::new(),
        render_unit_key: None,
        render_version: 0,
        rows: Vec::new(),
        sections,
        text_hash_blake3: None,
        front: Default::default(),
        heading: None,
        edges: Vec::new(),
        filings: Vec::new(),
        contact: None,
        photos: Vec::new(),
        images: Vec::new(),
        problems: Vec::new(),
    }
}

fn draws(md: &RenderedDocument) -> anyhow::Result<()> {
    catching_panics(|| {
        md.try_drawn()?;
        let keys = section::order_keys(&md.document_uuid, &md.sections)?;
        let folds = section::folds(&md.document_uuid, &md.sections, &keys);
        let stored = section::stored(&md.document_uuid, &md.sections, &keys);
        let pieces = KeptSection::of(stored, folds)
            .into_iter()
            .map(KeptSection::piece)
            .collect::<anyhow::Result<Vec<_>>>()?;
        let facts = text::Facts::default();
        text::draw(&pieces, &facts);
        text::head(&pieces, &facts);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saying(pieces: &[(&str, Vec<Block>)]) -> RenderedDocument {
        let sections = pieces
            .iter()
            .map(|(uuid, says)| Section::says(Some(uuid), says.clone()))
            .collect();
        holding("d-1", sections)
    }

    fn deep(levels: usize) -> Block {
        (0..levels).fold(Block::Plain("Engage.".into()), |inside, _| {
            Block::Quote(vec![inside])
        })
    }

    #[test]
    fn a_document_that_draws_is_left_as_it_is() {
        let md = saying(&[("m-1", vec![Block::Plain("Engage.".into())])]);
        assert!(matches!(drawable(&md), Cow::Borrowed(_)));
    }

    /// Quotes nested past what the store's reader follows are written and
    /// cannot be read back.
    #[test]
    fn a_piece_that_cannot_be_drawn_costs_only_itself() {
        let md = saying(&[
            ("m-1", vec![Block::Plain("Engage.".into())]),
            ("m-2", vec![deep(200)]),
        ]);
        let shown = drawable(&md);
        let body = shown.body();
        assert!(body.contains("Engage."), "{body}");
        assert!(body.contains(NOT_DRAWN), "{body}");
        let found: Vec<_> = shown
            .problems
            .iter()
            .map(|p| (p.item_uuid.as_deref(), p.reason))
            .collect();
        assert_eq!(found, [(Some("m-2"), Reason::RenderFailed)]);
    }
}
