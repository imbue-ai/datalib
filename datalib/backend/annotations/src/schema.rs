// The Annotations app's tables, one row struct each: the struct is the
// table's schema, and its DDL and column list are derived from it
// (`etl/macros/README.md` § "PortableTable").

use datalib_decided_how::DecidedHow;
use datalib_etl_macros::PortableTable;

use crate::{AnnotationKind, Role};

pub mod labels {
    use super::*;

    /// A label a person made: a name, unique among its siblings ignoring
    /// case, inside another label or at the top. One the app made itself
    /// has a `role`, by which the app finds it whatever it is called.
    #[derive(Debug, Clone, PartialEq, Eq, PortableTable)]
    #[portable_table(
        table = "labels",
        primary_key = "label_uuid",
        index = "labels_by_parent:parent_uuid"
    )]
    pub struct LabelRow {
        #[col(sql = "TEXT")]
        pub label_uuid: String,
        #[col(sql = "TEXT")]
        pub name: String,
        #[col(sql = "TEXT")]
        pub parent_uuid: Option<String>,
        #[col(sql = "TEXT", enum)]
        pub role: Option<Role>,
        #[col(sql = "TEXT")]
        pub created_at_utc: String,
        #[col(sql = "TEXT")]
        pub tz_offset: String,
    }
}

pub mod annotations {
    use super::*;

    /// One thing said about `target`, a `datalib:` name or a handle's
    /// link. A filing names its label and is in (1) or out (0); a rating
    /// is 1 to 5 stars; a pick is 1 (thumbs up) or -1 (down); a comment
    /// has text. A rating or pick with no value is an agent's that a
    /// person said No to, kept so the agent does not say it again. An
    /// agent's row waits for a person until `reviewed_at_utc`.
    #[derive(Debug, Clone, PartialEq, PortableTable)]
    #[portable_table(
        table = "annotations",
        primary_key = "annotation_uuid",
        index = "annotations_by_target:target,kind",
        index = "annotations_by_label:label_uuid,value"
    )]
    pub struct AnnotationRow {
        #[col(sql = "TEXT")]
        pub annotation_uuid: String,
        #[col(sql = "TEXT", enum)]
        pub kind: AnnotationKind,
        #[col(sql = "TEXT")]
        pub target: String,
        /// What the target was called when this was said, drawn for it
        /// once it is gone, as a link of *Home* keeps its name.
        #[col(sql = "TEXT")]
        pub shown_as: Option<String>,
        #[col(sql = "TEXT")]
        pub label_uuid: Option<String>,
        #[col(sql = "INTEGER")]
        pub value: Option<i64>,
        #[col(sql = "TEXT")]
        pub text: Option<String>,
        #[col(sql = "TEXT", enum)]
        pub decided_how: DecidedHow,
        #[col(sql = "TEXT")]
        pub agent: Option<String>,
        #[col(sql = "TEXT")]
        pub reason: Option<String>,
        #[col(sql = "REAL")]
        pub confidence: Option<f64>,
        #[col(sql = "TEXT")]
        pub run: Option<String>,
        #[col(sql = "TEXT")]
        pub decided_at_utc: String,
        #[col(sql = "TEXT")]
        pub reviewed_at_utc: Option<String>,
        #[col(sql = "TEXT")]
        pub edited_at_utc: Option<String>,
        #[col(sql = "TEXT")]
        pub tz_offset: String,
    }
}

pub mod once {
    use super::*;

    /// What the app did once, when it first opened its store, so it never
    /// does it again: make the label *Bookmarks*. An older build also
    /// copied the contacts app's labels once, at the commit named.
    #[derive(Debug, Clone, PartialEq, Eq, PortableTable)]
    #[portable_table(table = "once", primary_key = "what")]
    pub struct OnceRow {
        #[col(sql = "TEXT")]
        pub what: String,
        #[col(sql = "TEXT")]
        pub commit_hash: Option<String>,
        #[col(sql = "INTEGER")]
        pub rows: i64,
        #[col(sql = "TEXT")]
        pub done_at_utc: String,
        #[col(sql = "TEXT")]
        pub tz_offset: String,
    }
}

/// Every table, then every index: what the store is opened with.
pub const DDL: &[&str] = &[
    labels::DDL[0].1,
    annotations::DDL[0].1,
    once::DDL[0].1,
    labels::INDEXES[0].1,
    annotations::INDEXES[0].1,
    annotations::INDEXES[1].1,
];
