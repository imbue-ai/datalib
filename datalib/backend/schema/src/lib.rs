//! Datalib **render schema** crate — the "universal schema" for the
//! denormalized tables that back the grid / UI.

pub mod providers {
    include!("providers.rs");
}

pub mod kinds {
    include!("kinds.rs");
}

pub mod datalib_nodes {
    include!("datalib_nodes.rs");
    // Hand-written validating builder for the `DatalibNode` struct above.
    include!("datalib_nodes_builder.rs");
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

pub mod node_filings {
    include!("node_filings.rs");
}

pub mod node_renders {
    include!("node_renders.rs");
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

pub mod document_sizes {
    include!("document_sizes.rs");
}

pub mod search_terms {
    include!("search_terms.rs");
}

pub mod row_people {
    include!("row_people.rs");
}

pub mod documents {
    include!("documents.rs");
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

pub mod diff_status {
    include!("diff_status.rs");
}

pub mod contact_records {
    include!("contact_records.rs");
}

pub mod source_photos {
    include!("source_photos.rs");
}

pub mod row_images {
    include!("row_images.rs");
}

#[cfg(test)]
mod tests {
    #[test]
    fn datalib_nodes_table_present() {
        assert_eq!(super::datalib_nodes::TABLES.len(), 1);
        assert_eq!(super::datalib_nodes::DDL.len(), 1);
        let (_, cols) = super::datalib_nodes::COLUMNS[0];
        assert!(cols.contains(&"uuid"));
        assert!(cols.contains(&"document_uuid"));
        assert!(!cols.contains(&"channel"));
        // The load-time-derived columns are present in the DDL /
        // COLUMNS metadata even though they are absent from the struct.
        assert!(cols.contains(&"created_at_utc"));
        assert!(cols.contains(&"modified_at_utc"));
        assert!(!cols.contains(&"created_offset"));
        assert!(cols.contains(&"is_document"));
    }

    #[test]
    fn edges_table_present() {
        assert_eq!(super::edges::TABLES.len(), 1);
        assert_eq!(super::edges::DDL.len(), 1);
        let (_, cols) = super::edges::COLUMNS[0];
        assert!(cols.contains(&"edge_uuid"));
        assert!(cols.contains(&"src_document_uuid"));
        assert!(cols.contains(&"dst_document_uuid"));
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

    /// The `documents` DDL this struct derives is the one both the render
    /// store and the grid index create, so this spells it out in full: a
    /// change to the struct that nobody meant to make to the table shows
    /// up here. Update the expectation when the change is deliberate; a
    /// re-render and a re-index are the cost.
    #[test]
    fn documents_ddl_is_exactly_this() {
        const EXPECTED: &str = r#"CREATE TABLE IF NOT EXISTS documents (
    document_uuid VARCHAR(96) NOT NULL,
    source_id VARCHAR(64) NOT NULL,
    upstream_cursor VARCHAR(64),
    renderer_version VARCHAR(32),
    render_unit_key VARCHAR(256),
    text_hash_blake3 VARCHAR(64),
    front TEXT,
    PRIMARY KEY (document_uuid)
)"#;
        let derived = super::documents::DDL[0].1;
        let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            norm(derived),
            norm(EXPECTED),
            "\nderived: {derived}\n\nexpected: {EXPECTED}"
        );
    }

    /// Nothing on `documents` may be a per-run stamp: a re-render of an
    /// unchanged document must write an identical row, or doltlite sees
    /// a change and every consumer re-reads it. Nor may it copy what the
    /// document's own grid row says, which it did on every document
    /// until the six columns below went.
    #[test]
    fn documents_carries_no_stamp_and_no_copy_of_its_row() {
        let (_, cols) = super::documents::COLUMNS[0];
        for gone in [
            "rendered_at_utc",
            "tz_offset",
            "source_fingerprint",
            "provider",
            "kind",
            "title",
            "created_at",
            "modified_at",
            "item_count",
        ] {
            assert!(
                !cols.contains(&gone),
                "{gone} is back on documents: {cols:?}"
            );
        }
        assert!(cols.contains(&"upstream_cursor"), "{cols:?}");
        assert!(cols.contains(&"render_unit_key"), "{cols:?}");
    }
}
