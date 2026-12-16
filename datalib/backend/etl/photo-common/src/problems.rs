//! What a photo source says about a photo it could not fully read.

use datalib_schema::problems::{Outcome, Problem, ProblemRow, Scope, Severity, Stage};

/// The rule of the warning [`assumed_utc`] makes.
pub const ASSUMED_UTC_RULE: &str = "capture_time_assumed_utc";

/// The `time_zone:` term of a photo whose time was read as UTC for want
/// of a zone.
pub const UNKNOWN_TIME_ZONE: &str = "unknown";

/// The warning on a photo whose time came with no zone and was read as
/// UTC, on its own document, so a render of the photos that changed keeps
/// every photo's right. `why` says where no zone was found and, where a
/// setting fixes it, which.
pub fn assumed_utc(
    source_id: &str,
    photo_uuid: &str,
    why: &str,
    render_version: u32,
) -> ProblemRow {
    ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Markdown(photo_uuid),
        Some(photo_uuid),
        Outcome::Nulled,
        Problem::lossy_explained(
            ASSUMED_UTC_RULE,
            Some("created_at".to_string()),
            &format!("the photo records no time zone{why}, so its time is read as UTC"),
        )
        .severity(Severity::Warning),
        Some(render_version),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A photo read as UTC says so on its own document, naming where no
    /// zone was found.
    #[test]
    fn a_photo_read_as_utc_is_a_warning_on_it() {
        let row = assumed_utc("lr", "photo-1", " in the library", 1);
        assert_eq!(
            row.sample,
            "the photo records no time zone in the library, so its time is read as UTC"
        );
        assert_eq!(row.rule.as_deref(), Some(ASSUMED_UTC_RULE));
        assert_eq!(row.severity, Severity::Warning);
        assert_eq!(row.scope_key, "photo-1");
    }
}
