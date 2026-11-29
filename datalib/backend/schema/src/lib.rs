//! Datalib **render schema** crate — the "universal schema" for the
//! denormalized tables that back the grid / UI.

pub mod providers {
    include!("providers.rs");
}

pub mod kinds {
    include!("kinds.rs");
}

pub mod grid_rows {
    include!("grid_rows.rs");
    // Hand-written validating builder for the `GridRow` struct above.
    include!("grid_rows_builder.rs");
}

pub mod plain_text {
    include!("plain_text.rs");
}

pub mod edges {
    include!("edges.rs");
}

pub mod data_nodes {
    include!("data_nodes.rs");
}

pub mod nodes {
    include!("nodes.rs");
}

pub mod filings {
    include!("filings.rs");
}

pub mod rendered_nodes {
    include!("rendered_nodes.rs");
}

pub mod sections {
    include!("sections.rs");
}

pub mod drawings {
    include!("drawings.rs");
}

pub mod folds {
    include!("folds.rs");
}

pub mod search_terms {
    include!("search_terms.rs");
}

pub mod markdowns {
    include!("markdowns.rs");
}

/// The `problems` table is a leaf crate of its own so the ingest side
/// can write it too; render crates reach it from here.
pub mod problems {
    pub use datalib_problems::*;
}

pub mod source_cursors {
    include!("source_cursors.rs");
}

pub mod render_cursor {
    include!("render_cursor.rs");
}

pub mod render_inputs {
    include!("render_inputs.rs");
}

pub mod measurements {
    include!("measurements.rs");
}

pub mod diff_status {
    include!("diff_status.rs");
}

pub mod source_contacts {
    include!("source_contacts.rs");
}

pub mod source_contact_handles {
    include!("source_contact_handles.rs");
}

pub mod source_photos {
    include!("source_photos.rs");
}

#[cfg(test)]
mod tests {
    #[test]
    fn grid_rows_table_present() {
        assert_eq!(super::grid_rows::TABLES.len(), 1);
        assert_eq!(super::grid_rows::DDL.len(), 1);
        let (_, cols) = super::grid_rows::COLUMNS[0];
        assert!(cols.contains(&"uuid"));
        assert!(cols.contains(&"channel"));
        // The load-time-derived columns are present in the DDL /
        // COLUMNS metadata even though they are absent from the struct.
        assert!(cols.contains(&"created_at_utc"));
        assert!(cols.contains(&"created_offset"));
        assert!(cols.contains(&"modified_at_utc"));
        assert!(cols.contains(&"modified_offset"));
        assert!(cols.contains(&"is_document"));
    }

    #[test]
    fn edges_table_present() {
        assert_eq!(super::edges::TABLES.len(), 1);
        assert_eq!(super::edges::DDL.len(), 1);
        let (_, cols) = super::edges::COLUMNS[0];
        assert!(cols.contains(&"edge_uuid"));
        assert!(cols.contains(&"src_markdown_uuid"));
        assert!(cols.contains(&"dst_markdown_uuid"));
    }

    #[test]
    fn problems_table_present() {
        assert_eq!(super::problems::TABLES.len(), 1);
        assert_eq!(super::problems::DDL.len(), 1);
        let (_, cols) = super::problems::COLUMNS[0];
        for want in [
            "problem_uuid",
            "scope_key",
            "scope_kind",
            "severity",
            "outcome",
        ] {
            assert!(cols.contains(&want), "missing {want}: {cols:?}");
        }
    }

    /// The `markdowns` DDL this struct derives is the one `unified_grid_and_search_index`
    /// creates, so this spells it out in full: a change to the struct
    /// that nobody meant to make to the table shows up here. Three
    /// drifts had already opened up while nothing read the struct — it
    /// was missing `upstream_cursor`, it
    /// declared `title` as `VARCHAR(512)` where the table had `TEXT`,
    /// and it made `renderer_version` NOT NULL where
    /// the table allows NULL, the last of which fails a write rather
    /// than merely reading wrong. Update the expectation when the
    /// change is deliberate; a re-index is the cost.
    #[test]
    fn markdowns_ddl_is_exactly_this() {
        const EXPECTED: &str = r#"CREATE TABLE IF NOT EXISTS markdowns (
    markdown_uuid VARCHAR(96) NOT NULL,
    source_id VARCHAR(64) NOT NULL,
    provider VARCHAR(32) NOT NULL,
    kind VARCHAR(32) NOT NULL,
    title TEXT,
    created_at VARCHAR(40),
    modified_at VARCHAR(40),
    item_count BIGINT,
    upstream_cursor VARCHAR(64),
    renderer_version VARCHAR(32),
    render_unit_key VARCHAR(256),
    content_hash VARCHAR(64),
    front TEXT,
    PRIMARY KEY (markdown_uuid)
)"#;
        let derived = super::markdowns::DDL[0].1;
        let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            norm(derived),
            norm(EXPECTED),
            "\nderived: {derived}\n\nexpected: {EXPECTED}"
        );
    }

    /// Nothing on `markdowns` may be a per-run stamp: a re-render of an
    /// unchanged document must write an identical row, or doltlite sees
    /// a change and every consumer re-reads it. `rendered_at_utc` was
    /// exactly that, and `source_fingerprint` a second answer to a
    /// question doltlite already answers.
    #[test]
    fn markdowns_carries_no_per_run_stamp() {
        let (_, cols) = super::markdowns::COLUMNS[0];
        for gone in ["rendered_at_utc", "tz_offset", "source_fingerprint"] {
            assert!(
                !cols.contains(&gone),
                "{gone} is back on markdowns: {cols:?}"
            );
        }
        assert!(cols.contains(&"upstream_cursor"), "{cols:?}");
        assert!(cols.contains(&"render_unit_key"), "{cols:?}");
    }

    #[test]
    fn markdowns_table_present() {
        assert_eq!(super::markdowns::TABLES.len(), 1);
        assert_eq!(super::markdowns::DDL.len(), 1);
        let (_, cols) = super::markdowns::COLUMNS[0];
        assert!(cols.contains(&"markdown_uuid"));
    }
}
