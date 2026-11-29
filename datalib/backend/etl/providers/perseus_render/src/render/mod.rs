//! Perseus TEI XML → grid_rows + rendered markdown.

pub mod align;
pub mod parse;
// `render/render.rs` inside `render/` is the layout several render crates
// share, not an accident: the directory is the render stage, and the
// file is the rendering step within it, beside `parse.rs`. Allowed
// here rather than repo-wide so an unintentional inception elsewhere
// still fails the build.
#[allow(clippy::module_inception)]
pub mod render;
mod tree;

/// Bump when the rendered markdown layout or grid row shape changes
/// enough that every existing doc needs re-rendering. v7 was the
/// initial Rust port (same row shape as the Python `v6`, bumped so
/// everything re-rendered once). v8 adds the per-section `<div
/// data-section-uuid="…">` deep-link wrappers + per-paragraph grid
/// rows + the book index's chapter cross-link table. v9 drops the
/// inline `*Other:*` cross-language hyperlink (now expressed as an
/// `edges` row with no markdown footprint) and wraps each section's
/// first word in a `<span data-section-uuid="…">` that the
/// bilingual-alignment edges hang off. v10 replaces the doc-level
/// edge's "cross-language" label with the destination language
/// itself ("Greek" / "English") so the UI's outgoing-destinations
/// list reads as a human would expect. v11 puts the language into
/// the chapter / section rows' `conversation_name` (and therefore
/// the canonical `markdowns.title`) so "Thucydides 1.1 (Greek)" vs.
/// "Thucydides 1.1 (English)" stays distinguishable everywhere the
/// title surfaces, not just in `kind`. v12 reduces the book doc to
/// a pure navigation entry — empty body, no `## Chapters` table —
/// and replaces the inline chapter cross-links with one `chapter`-
/// labeled outgoing edge per (chapter, language) pair. v13 upgrades
/// the bilingual-alignment edges from section-level placeholders
/// (first-word ↔ first-word) to per-sentence anchors: each section's
/// body now contains one `<span data-section-uuid="…">` per sentence
/// (ids from `crate::ids::sentence`), and the edges
/// table carries one row per aligned (grc-sentence, eng-sentence)
/// pair — within-section sentence alignment is computed by the
/// `render::align` module using Ancient-Greek-BERT. v14 generalizes
/// from the hardcoded grc+eng pair to N independent editions: every
/// `tlg0003.tlg001.<id>.xml` under `input_path` renders its own
/// per-(chapter, edition) doc, `kind` carries the edition id
/// (`"Chapter (perseus-grc2)"`), `conversation_name` carries the
/// CTS-derived edition title, and within-section sentence alignment is
/// opt-in per edition *pair* (the `alignment_pairs` config), off by
/// default — so most editions render with section-level anchors only.
/// v15: ids are minted through `datalib_id` under `Content`, edges
/// through `datalib_id::edge_id`, and every row carries its
/// backpointer. Every uuid moved.
/// v16: a row's Contents cell is its body as plain text
///      (`datalib_schema::plain_text`), not the markdown.
/// v17: an edition's title and text are escaped as markdown, so markup
///      in them shows as typed.
/// v18: the front matter's values are JSON-quoted (`yaml_scalar`).
/// v19: the work and each edition are emitted once, not copied into
///      every document.
/// v20: a chapter or section is of kind `Chapter` or `Section`; the
///      edition it belongs to is its parent, not part of its kind.
pub const RENDER_VERSION: u32 = 20;
