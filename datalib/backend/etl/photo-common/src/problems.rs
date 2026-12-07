//! What a photo source says once, on the source, about many photos.

use datalib_schema::problems::{Outcome, Problem, ProblemRow, Scope, Severity, Stage};

/// The rule of the warning [`assumed_utc`] makes.
pub const ASSUMED_UTC_RULE: &str = "capture_time_assumed_utc";

/// The `time_zone:` term of a photo whose time was read as UTC for want
/// of a zone.
pub const UNKNOWN_TIME_ZONE: &str = "unknown";

/// Photos whose time came with no zone have it read as UTC. One warning on
/// the source counts them, keyed on `scope` (the table and column the
/// time is in) so a mute outlives the count; `why` says where no zone was
/// found and, where a setting fixes it, which. The run that finds none
/// clears it.
pub fn assumed_utc(
    source_id: &str,
    scope: &str,
    why: &str,
    photos: usize,
    render_version: u32,
) -> Vec<ProblemRow> {
    let counted = match photos {
        0 => return Vec::new(),
        1 => "1 photo records".to_string(),
        n => format!("{n} photos record"),
    };
    vec![ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Entity(scope),
        None,
        Outcome::Nulled,
        Problem::lossy_explained(
            ASSUMED_UTC_RULE,
            Some("created_at".to_string()),
            &format!(
                "{counted} no time zone{why}, so their times are read as UTC; \
                 `time_zone:{UNKNOWN_TIME_ZONE}` lists them"
            ),
        )
        .severity(Severity::Warning),
        Some(render_version),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The photos read as UTC are one warning, counting them and naming
    /// the search that lists them, and a mute outlives the count.
    #[test]
    fn photos_read_as_utc_are_one_warning_that_counts_them() {
        let rows = |n| assumed_utc("lr", "t:c", " in the library", n, 1);
        assert!(rows(0).is_empty());
        let (one, many) = (rows(1), rows(112_179));
        assert_eq!((one.len(), many.len()), (1, 1));
        assert!(
            one[0]
                .sample
                .starts_with("1 photo records no time zone in the library, so"),
            "{}",
            one[0].sample
        );
        assert!(
            many[0]
                .sample
                .starts_with("112179 photos record no time zone"),
            "{}",
            many[0].sample
        );
        assert!(many[0].sample.ends_with("`time_zone:unknown` lists them"));
        assert_eq!(many[0].rule.as_deref(), Some(ASSUMED_UTC_RULE));
        assert_eq!(many[0].severity, Severity::Warning);
        assert_eq!(one[0].problem_uuid, many[0].problem_uuid);
    }
}
