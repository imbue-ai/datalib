//! A document's problems, as the document view shows them above its body
//! and, for each that names a section, under that section's heading: the
//! problem nodes filed in it.

use datalib_unified_grid_and_search_index::repo::DocumentProblem;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct DocProblem {
    pub uuid: String,
    /// `error` or `warning`.
    pub severity: String,
    /// What went wrong, in one word: `render_failed`.
    pub code: String,
    pub message: String,
    /// The section in the body this is about; none when it is about the
    /// whole document.
    pub item_uuid: Option<String>,
    pub first_seen_at: Option<String>,
    /// A person muted it: still listed, and counted nowhere.
    pub muted: bool,
}

impl DocProblem {
    pub fn of(problem: DocumentProblem, document_uuid: &str, muted: bool) -> Self {
        DocProblem {
            uuid: problem.uuid,
            severity: problem.severity,
            code: problem.code,
            message: problem.message,
            item_uuid: problem.about.filter(|about| about != document_uuid),
            first_seen_at: problem.first_seen_at,
            muted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_problem_of_the_whole_document_offers_no_section_to_jump_to() {
        let about = |uuid: &str| {
            let found = DocumentProblem {
                uuid: "p-1".into(),
                severity: "error".into(),
                code: "render_failed".into(),
                message: "This record could not be rendered".into(),
                about: Some(uuid.into()),
                first_seen_at: None,
            };
            DocProblem::of(found, "log-1", false).item_uuid
        };
        assert_eq!(about("log-1"), None);
        assert_eq!(about("entry-2").as_deref(), Some("entry-2"));
    }
}
