//! Draws each piece as it is stored, the way its reader and the search
//! index will draw it later. What they draw is a function of what is
//! stored, so a piece that cannot be drawn is found here, where a problem
//! can be filed, rather than when a person opens the page.

use datalib_etl::run_problems::catching_panics;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_search_index::text;

use crate::blocks::Block;
use crate::indexed_markdown::KeptSection;
use crate::section::{Kept, Section};

/// What stands in for a piece that cannot be drawn, so the rest of its
/// document can be.
const NOT_DRAWN: &str = "This could not be shown.";

/// `piece` of `document` with a stand-in for what it says where that cannot
/// be drawn, and a problem on its node saying why.
pub(crate) fn make_drawable(
    source_id: &str,
    document: &str,
    piece: &mut Section,
) -> Option<ProblemRow> {
    let why = draws(document, piece).err()?;
    piece.kept = Kept::Whole;
    piece.says = vec![Block::Plain(NOT_DRAWN.to_string())];
    Some(ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Markdown(document),
        piece.uuid.as_deref(),
        Severity::Error,
        Problem::record(Reason::RenderFailed, &format!("{why:#}")),
    ))
}

fn draws(document: &str, piece: &Section) -> anyhow::Result<()> {
    catching_panics(|| {
        crate::layout::lay_out(document, None, std::slice::from_ref(piece))?;
        let read_back = [KeptSection::of(piece.stored_at(document, "")).piece()?];
        let facts = text::Facts::default();
        text::draw(&read_back, &facts);
        text::head(&read_back, &facts);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deep(levels: usize) -> Block {
        (0..levels).fold(Block::Plain("Engage.".into()), |inside, _| {
            Block::Quote(vec![inside])
        })
    }

    #[test]
    fn a_piece_that_draws_is_left_as_it_is() {
        let mut piece = Section::says(Some("m-1"), vec![Block::Plain("Engage.".into())]);
        let as_handed = piece.clone();
        assert!(make_drawable("enterprise", "d-1", &mut piece).is_none());
        assert_eq!(piece, as_handed);
    }

    /// Quotes nested past what the store's reader follows are written and
    /// cannot be read back.
    #[test]
    fn a_piece_that_cannot_be_drawn_says_so_and_has_a_problem() {
        let mut piece = Section::says(Some("m-2"), vec![deep(200)]);
        let problem = make_drawable("enterprise", "d-1", &mut piece).unwrap();
        assert_eq!(
            (problem.item_uuid.as_deref(), problem.reason),
            (Some("m-2"), Reason::RenderFailed)
        );
        assert!(piece.md().contains(NOT_DRAWN), "{}", piece.md());
    }
}
