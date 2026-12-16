//! The render half of the `google_drive` provider: each Google Doc's,
//! Sheet's and Slides deck's newest capture as markdown, its comment
//! threads folded in, and its `datalib_nodes`. The download half is
//! [`datalib_etl_google_drive`]; what becomes what is TRANSLATE.md.

pub mod comments;
pub mod doc;
pub mod ids;
pub mod kinds;
pub mod processor;
pub mod render;
pub mod sheet;
pub mod slide;
pub mod store;
pub mod tree;
pub mod unsupported;

/// What `blocks` show, as the markdown their tests read.
#[cfg(test)]
fn markdown(blocks: &[datalib_etl_doc_common::Block]) -> String {
    let drawn = datalib_etl_doc_common::drawn(blocks);
    datalib_etl_render::blocks::draw(&drawn)
        .trim_end()
        .to_string()
}
