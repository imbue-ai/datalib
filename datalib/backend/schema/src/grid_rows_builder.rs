// The one way to build a `GridRow` (`grid_rows.rs`, a plain struct with
// public fields): a validating builder, [`GridRow::builder`], so a
// malformed value fails at the producer instead of reaching the grid
// from a hand-written struct literal.

use datalib_time::validate_iso_offset;

use crate::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Stage};
use crate::providers::Provider;
use crate::search_terms::SearchTerm;

/// How many characters of a body the `preview` column keeps.
pub const PREVIEW_CHARS: usize = 240;

/// The first [`PREVIEW_CHARS`] characters of `body` as plain text on one
/// line (`crate::plain_text`), and `…` when there was more.
pub fn preview(body: &str) -> String {
    let text = crate::plain_text::plain_text(body, PREVIEW_CHARS);
    let end = text
        .char_indices()
        .nth(PREVIEW_CHARS)
        .map_or(text.len(), |(i, _)| i);
    let mut out = text[..end].to_string();
    if end < text.len() {
        out.push('…');
    }
    out
}

pub fn body_hash_blake3(body: &str) -> String {
    blake3::hash(body.as_bytes()).to_hex().to_string()
}

/// Why a [`GridRowBuilder::build`] call was rejected.
#[derive(Debug)]
pub enum GridRowError {
    /// A required identity column was empty / whitespace-only.
    EmptyField { field: &'static str },
    /// `created_at` or `modified_at` was `Some` but not RFC 3339 with an
    /// explicit offset. The grid derives its sortable `_utc` twin from
    /// the stamp, so an unparseable value would sort wrong and render
    /// verbatim.
    InvalidStamp {
        field: &'static str,
        value: String,
        reason: String,
    },
}

impl std::fmt::Display for GridRowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GridRowError::EmptyField { field } => {
                write!(f, "grid_row field `{field}` must be non-empty")
            }
            GridRowError::InvalidStamp {
                field,
                value,
                reason,
            } => write!(
                f,
                "grid_row {field} {value:?} must be RFC 3339 with an explicit \
                 offset (e.g. 2026-06-16T00:00:00+00:00): {reason}"
            ),
        }
    }
}

impl std::error::Error for GridRowError {}

/// The `_utc` twin of a record stamp: the instant in UTC at one width, so
/// text order is time order. The offset the source wrote stays in the
/// stamp itself.
fn utc(stamp: Option<&str>) -> Option<String> {
    stamp.and_then(datalib_time::record_stamp_utc)
}

impl GridRow {
    pub fn derived_created_at_utc(&self) -> Option<String> {
        utc(self.created_at.as_deref())
    }

    pub fn derived_modified_at_utc(&self) -> Option<String> {
        utc(self.modified_at.as_deref())
    }

    pub fn derived_touched_at_utc(&self) -> Option<String> {
        utc(self.touched_at.as_deref())
    }

    pub fn set_supplied_terms(&mut self, terms: impl IntoIterator<Item = SearchTerm>) {
        self.supplied_terms = crate::search_terms::encode_supplied(terms);
    }

    /// `Err` for a column this build cannot read: a kind it does not know.
    pub fn supplied_terms(&self) -> Result<Vec<SearchTerm>, String> {
        self.supplied_terms
            .as_deref()
            .map_or(Ok(Vec::new()), crate::search_terms::decode_supplied)
    }

    pub fn set_people(&mut self, people: impl IntoIterator<Item = crate::row_people::RowPerson>) {
        self.people = crate::row_people::encode_people(people);
    }

    /// `more` beside the people the row already names.
    pub fn add_people(
        &mut self,
        more: impl IntoIterator<Item = crate::row_people::RowPerson>,
    ) -> Result<(), String> {
        let mut people = self.people()?;
        people.extend(more);
        self.set_people(people);
        Ok(())
    }

    /// `Err` for a column this build cannot read: a role it does not know.
    pub fn people(&self) -> Result<Vec<crate::row_people::RowPerson>, String> {
        self.people
            .as_deref()
            .map_or(Ok(Vec::new()), crate::row_people::decode_people)
    }

    /// Makes this row the row of `node`, as [`GridRowBuilder::node`] does
    /// for a row still being built: for a renderer that builds a document's
    /// rows before it knows the node one of them is.
    ///
    /// # Panics
    ///
    /// When `node` has another uuid: a node is the row of its own uuid.
    pub fn set_node(&mut self, node: &crate::data_nodes::DataNodeRow) {
        assert_eq!(
            self.uuid, node.uuid,
            "row {} cannot be the row of node {}",
            self.uuid, node.uuid
        );
        self.kind = node.kind.clone();
        self.name = node.name.clone();
        self.parent_uuid = node.parent_uuid.clone();
        self.read_uuid = node.read_uuid.clone();
        self.place_uuid = node.place_uuid.clone();
        if !node.sort_key.is_empty() {
            self.sort_key = node.sort_key.clone();
        }
        self.upstream_entity_kind = node.upstream_entity_kind.clone();
        self.upstream_id = node.upstream_id.clone();
        self.upstream_account = node.upstream_account.clone();
        self.owner_uuid = Some(node.owner_uuid.clone());
        self.search_key = node.search_key.clone();
        self.read_together = node.read_together;
        self.is_place = node.is_place;
    }
}

impl GridRow {
    /// Start building a [`GridRow`]. Set only the columns you need — the
    /// ~17 optional ones default to `None` — then call
    /// [`GridRowBuilder::build`]. This is the supported construction path;
    /// it validates the row so malformed data fails at the producer
    /// instead of silently corrupting the grid.
    pub fn builder() -> GridRowBuilder {
        GridRowBuilder::default()
    }
}

/// Defaulted accumulator for [`GridRow`]. See [`GridRow::builder`].
#[derive(Default, Clone)]
pub struct GridRowBuilder {
    uuid: String,
    provider: String,
    kind: String,
    source_label: String,
    created_at: Option<String>,
    modified_at: Option<String>,
    touched_at: Option<String>,
    is_document: bool,
    author: Option<String>,
    author_handle: Option<String>,
    email: Option<String>,
    phone: Option<String>,
    name: Option<String>,
    message_index: Option<i64>,
    body: String,
    source_url: Option<String>,
    git_sha: Option<String>,
    upstream_id: Option<String>,
    upstream_entity_kind: Option<String>,
    upstream_account: Option<String>,
    notion_page_uuid: Option<String>,
    notion_block_uuid: Option<String>,
    document_uuid: Option<String>,
    parent_uuid: Option<String>,
    sort_key: Option<String>,
    read_uuid: Option<String>,
    place_uuid: Option<String>,
    byte_size: Option<i64>,
    item_count: Option<i64>,
    image: Option<String>,
    geo: Option<(f64, f64)>,
    owner_uuid: Option<String>,
    search_key: Option<String>,
    read_together: bool,
    is_place: bool,
}

/// Generate a required-field setter (`impl Into<String>`).
macro_rules! req_setter {
    ($name:ident) => {
        #[doc = concat!("Set the required `", stringify!($name), "` column.")]
        pub fn $name(mut self, v: impl Into<String>) -> Self {
            self.$name = v.into();
            self
        }
    };
}

/// Generate an optional `String` setter. Accepts `Some(x)`, a bare
/// `String`, or a typed `Option<String>`; omit the call entirely to
/// leave the column `None`.
macro_rules! opt_setter {
    ($name:ident) => {
        #[doc = concat!("Set the optional `", stringify!($name), "` column.")]
        pub fn $name(mut self, v: impl Into<Option<String>>) -> Self {
            self.$name = v.into();
            self
        }
    };
}

impl GridRowBuilder {
    req_setter!(uuid);
    /// What the row is ([`crate::kinds`]).
    pub fn kind(mut self, kind: crate::kinds::Kind) -> Self {
        self.kind = kind.label().to_string();
        self
    }

    /// The kind a node's row is written with when the index rebuilds it
    /// from the label its `nodes` row stored, which a [`crate::kinds::Kind`]
    /// gave it when its source rendered.
    pub fn stored_kind(mut self, label: impl Into<String>) -> Self {
        self.kind = label.into();
        self
    }
    req_setter!(source_label);
    // The row's whole text. Not stored: `build` keeps its preview and hash.
    req_setter!(body);

    /// Set the required `provider` column. Typed, unlike its
    /// neighbours: the tag is a closed set, and it is on disk in the
    /// column, the frontmatter and the rendered-tree path.
    pub fn provider(mut self, v: Provider) -> Self {
        self.provider = v.as_str().to_string();
        self
    }

    opt_setter!(created_at);
    opt_setter!(modified_at);
    // Defaults to `modified_at`, else `created_at`; set it only when the
    // record's last change is neither (a calendar event's edit stamp).
    opt_setter!(touched_at);
    opt_setter!(author);
    opt_setter!(author_handle);
    opt_setter!(email);
    opt_setter!(phone);
    opt_setter!(name);
    opt_setter!(source_url);
    opt_setter!(git_sha);
    opt_setter!(upstream_id);
    opt_setter!(upstream_entity_kind);
    opt_setter!(upstream_account);
    opt_setter!(notion_page_uuid);
    opt_setter!(notion_block_uuid);
    opt_setter!(document_uuid);
    opt_setter!(parent_uuid);
    opt_setter!(read_uuid);
    opt_setter!(place_uuid);

    /// Upstream's own order among siblings that have no time of their
    /// own (a page's blocks). A row with a time sorts by it unless this
    /// is set.
    pub fn sort_key(mut self, v: impl Into<Option<String>>) -> Self {
        self.sort_key = v.into();
        self
    }

    /// Where the row sits in the tree: its parent, and the nearest
    /// containers above it that are read together and that are a place.
    pub fn lineage(self, at: &crate::data_nodes::Lineage) -> Self {
        self.parent_uuid(at.parent_uuid.clone())
            .read_uuid(at.read_uuid.clone())
            .place_uuid(at.place_uuid.clone())
    }
    /// The row of `node`: its uuid, kind, name, place in the tree, upstream
    /// record and what it is as a node are the node's. A node is its row,
    /// so a document never also carries a node that is one of its rows.
    pub fn node(self, node: &crate::data_nodes::DataNodeRow) -> Self {
        let sort_key = (!node.sort_key.is_empty()).then(|| node.sort_key.clone());
        Self {
            uuid: node.uuid.clone(),
            kind: node.kind.clone(),
            name: node.name.clone(),
            parent_uuid: node.parent_uuid.clone(),
            read_uuid: node.read_uuid.clone(),
            place_uuid: node.place_uuid.clone(),
            sort_key,
            upstream_entity_kind: node.upstream_entity_kind.clone(),
            upstream_id: node.upstream_id.clone(),
            upstream_account: node.upstream_account.clone(),
            owner_uuid: Some(node.owner_uuid.clone()),
            search_key: node.search_key.clone(),
            read_together: node.read_together,
            is_place: node.is_place,
            ..self
        }
    }
    opt_setter!(image);

    /// Where the thing was: latitude and longitude, in degrees.
    pub fn geo(mut self, v: impl Into<Option<(f64, f64)>>) -> Self {
        self.geo = v.into();
        self
    }

    /// Mark this row as the one that *is* the rendered document. Exactly
    /// one row per document says so; the render store checks.
    pub fn is_document(mut self, v: bool) -> Self {
        self.is_document = v;
        self
    }

    pub fn message_index(mut self, v: impl Into<Option<i64>>) -> Self {
        self.message_index = v.into();
        self
    }

    pub fn byte_size(mut self, v: impl Into<Option<i64>>) -> Self {
        self.byte_size = v.into();
        self
    }

    pub fn item_count(mut self, v: impl Into<Option<i64>>) -> Self {
        self.item_count = v.into();
        self
    }

    /// Validate and finalize the row, recording what had to give. A
    /// stamp that will not parse is nulled and the row kept — a record
    /// with an identity is still a record, and the grid only loses its
    /// place in time order; a row with no identity is dropped and `None`
    /// comes back so the caller keeps going.
    pub fn build_or_record(
        mut self,
        source_id: &str,
        scope_key: &str,
        render_version: u32,
        problems: &mut Vec<ProblemRow>,
    ) -> Option<GridRow> {
        // Keep the identity before `build` consumes the builder, so a
        // rejected row can still be named. A row with no uuid has no
        // identity to key its problem on either; the id is then minted
        // from the scope and the field alone, which is stable across
        // runs, so the same bad record does not accumulate a new row
        // every run.
        let uuid = self.uuid.clone();
        let item_uuid = (!uuid.trim().is_empty()).then_some(uuid.as_str());
        let scope = Scope::Markdown(scope_key);
        for (field, slot) in [
            ("created_at", &mut self.created_at),
            ("modified_at", &mut self.modified_at),
            ("touched_at", &mut self.touched_at),
        ] {
            let Some(ts) = slot.take() else { continue };
            if validate_iso_offset(&ts).is_ok() {
                *slot = Some(ts);
            } else {
                problems.push(ProblemRow::new(
                    source_id,
                    Stage::GridRow,
                    scope,
                    item_uuid,
                    Outcome::Nulled,
                    Problem::field(field, Reason::CoercionFailed, &ts),
                    Some(render_version),
                ));
            }
        }
        match self.build() {
            Ok(row) => Some(row),
            Err(e) => {
                let field = match &e {
                    GridRowError::EmptyField { field } => *field,
                    // Cleared above.
                    GridRowError::InvalidStamp { field, .. } => *field,
                };
                problems.push(ProblemRow::new(
                    source_id,
                    Stage::GridRow,
                    scope,
                    item_uuid,
                    Outcome::Dropped,
                    Problem::field(field, Reason::NoIdentity, ""),
                    Some(render_version),
                ));
                // Deliberately no `warn!` here: the problem row above is
                // what a person sees, and a log line alone reaches nobody
                // (AGENTS.md §"No fallbacks, no workarounds").
                None
            }
        }
    }

    pub fn build(self) -> Result<GridRow, GridRowError> {
        for (field, val) in [
            ("uuid", &self.uuid),
            ("provider", &self.provider),
            ("kind", &self.kind),
            ("source_label", &self.source_label),
        ] {
            if val.trim().is_empty() {
                return Err(GridRowError::EmptyField { field });
            }
        }
        for (field, stamp) in [
            ("created_at", &self.created_at),
            ("modified_at", &self.modified_at),
            ("touched_at", &self.touched_at),
        ] {
            if let Some(ts) = stamp {
                validate_iso_offset(ts).map_err(|e| GridRowError::InvalidStamp {
                    field,
                    value: ts.clone(),
                    reason: e.to_string(),
                })?;
            }
        }
        let sort_key = self
            .sort_key
            .or_else(|| utc(self.created_at.as_deref()))
            .unwrap_or_default();
        let touched_at = self
            .touched_at
            .or_else(|| self.modified_at.clone())
            .or_else(|| self.created_at.clone());
        Ok(GridRow {
            uuid: self.uuid,
            provider: self.provider,
            kind: self.kind,
            source_label: self.source_label,
            created_at: self.created_at,
            touched_at,
            modified_at: self.modified_at,
            is_document: self.is_document,
            author: self.author,
            author_handle: self.author_handle,
            email: self.email,
            phone: self.phone,
            name: self.name,
            parent_uuid: self.parent_uuid,
            sort_key,
            read_uuid: self.read_uuid,
            place_uuid: self.place_uuid,
            message_index: self.message_index,
            preview: preview(&self.body),
            body_hash_blake3: body_hash_blake3(&self.body),
            source_id: None,
            source_url: self.source_url,
            git_sha: self.git_sha,
            upstream_id: self.upstream_id,
            upstream_entity_kind: self.upstream_entity_kind,
            upstream_account: self.upstream_account,
            notion_page_uuid: self.notion_page_uuid,
            notion_block_uuid: self.notion_block_uuid,
            document_uuid: self.document_uuid,
            byte_size: self.byte_size,
            item_count: self.item_count,
            // A renderer never sets these: a diff marks a finished row.
            diff_status: None,
            diff_changed_columns: None,
            supplied_terms: None,
            people: None,
            image: self.image,
            latitude: self.geo.map(|(lat, _)| lat),
            longitude: self.geo.map(|(_, lng)| lng),
            h3: self
                .geo
                .and_then(|(lat, lng)| datalib_h3::locate(lat, lng))
                .map(datalib_h3::stored),
            owner_uuid: self.owner_uuid,
            search_key: self.search_key,
            read_together: self.read_together,
            is_place: self.is_place,
        })
    }
}

#[cfg(test)]
mod builder_tests {
    use super::*;

    fn ok_builder() -> GridRowBuilder {
        GridRow::builder()
            .uuid("u-1")
            .provider(Provider::Linkedin)
            .kind(crate::kinds::Kind::new("Contact"))
            .source_label("LinkedIn")
            .body("Jean-Luc Picard")
    }

    /// Newest-first sorts on `touched_at`, so a row with no stamp of its
    /// own for it must still get the latest one it has.
    #[test]
    fn touched_at_is_modified_at_else_created_at_unless_set() {
        let created = "2024-01-01T09:00:00+00:00";
        let modified = "2024-06-01T09:00:00-07:00";
        let row = |b: GridRowBuilder| b.build().unwrap().touched_at;
        assert_eq!(row(ok_builder()), None);
        assert_eq!(
            row(ok_builder().created_at(created.to_string())),
            Some(created.into())
        );
        assert_eq!(
            row(ok_builder()
                .created_at(created.to_string())
                .modified_at(modified.to_string())),
            Some(modified.into())
        );
        let edited = "2023-12-24T10:00:00+00:00";
        assert_eq!(
            row(ok_builder()
                .created_at("2031-12-31T00:00:00+00:00".to_string())
                .touched_at(edited.to_string())),
            Some(edited.into()),
            "a calendar event edited in 2023 sorts in 2023, not at its 2031 start"
        );
    }

    /// A bad `touched_at` is nulled and recorded like the other stamps,
    /// and the row then falls back to the stamps it does have.
    #[test]
    fn a_bad_touched_at_is_nulled_and_the_default_applies() {
        let mut problems = Vec::new();
        let row = ok_builder()
            .created_at("2024-01-01T09:00:00+00:00".to_string())
            .touched_at("yesterday".to_string())
            .build_or_record("s", "k", 1, &mut problems)
            .unwrap();
        assert_eq!(row.touched_at.as_deref(), Some("2024-01-01T09:00:00+00:00"));
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].field.as_deref(), Some("touched_at"));
    }

    /// The column that replaced a stored whole body: it must keep the
    /// start, say when it cut, stay one line, and count characters, not
    /// bytes, so a multi-byte body is never split inside a character.
    #[test]
    fn the_preview_is_the_start_of_the_body_on_one_line() {
        assert_eq!(preview("Tea.\nEarl Grey."), "Tea. Earl Grey.");
        assert_eq!(
            preview(&"é".repeat(PREVIEW_CHARS)),
            "é".repeat(PREVIEW_CHARS)
        );
        assert_eq!(
            preview(&"é".repeat(PREVIEW_CHARS + 1)),
            "é".repeat(PREVIEW_CHARS) + "…"
        );
    }

    /// A body that differs only past the preview must still change the
    /// row, or a diff calls an edited email unchanged.
    #[test]
    fn a_change_past_the_preview_changes_the_hash() {
        let head = "a".repeat(PREVIEW_CHARS);
        let a = ok_builder().body(format!("{head} one")).build().unwrap();
        let b = ok_builder().body(format!("{head} two")).build().unwrap();
        assert_eq!(a.preview, b.preview);
        assert_ne!(a.body_hash_blake3, b.body_hash_blake3);
    }

    #[test]
    fn builds_minimal_row_with_none_created_at() {
        let row = ok_builder().build().expect("valid row");
        assert_eq!(row.uuid, "u-1");
        assert!(row.created_at.is_none());
        assert!(row.author.is_none());
    }

    #[test]
    fn accepts_offset_bearing_created_at() {
        let row = ok_builder()
            .created_at(Some("2026-06-16T00:00:00+00:00".to_string()))
            .build()
            .expect("offset-bearing ts is valid");
        assert_eq!(row.created_at.as_deref(), Some("2026-06-16T00:00:00+00:00"));
    }

    #[test]
    fn rejects_bare_date_created_at() {
        // The LinkedIn "Connected On" bug: a bare "DD Mon YYYY" date has
        // no time and no offset, so it can't be a valid created_at.
        let err = ok_builder()
            .created_at(Some("16 Jun 2026".to_string()))
            .build()
            .expect_err("bare date must be rejected");
        assert!(matches!(err, GridRowError::InvalidStamp { .. }), "{err}");
    }

    #[test]
    fn rejects_naive_datetime_without_offset() {
        let err = ok_builder()
            .created_at(Some("2026-06-16T00:00:00".to_string()))
            .build()
            .expect_err("offset is required");
        assert!(matches!(err, GridRowError::InvalidStamp { .. }), "{err}");
    }

    #[test]
    fn rejects_empty_required_field() {
        let err = ok_builder().uuid("").build().expect_err("empty uuid");
        assert!(matches!(err, GridRowError::EmptyField { field: "uuid" }));
    }

    /// R1 in `data_architecture_parse_and_render.md`: a field that fails
    /// its coercion is nulled and the record kept. A merge request whose
    /// `created_at` was garbled still has an identity, a title and a
    /// body; dropping the row lost the whole document over one
    /// unsortable field.
    #[test]
    fn a_bad_created_at_is_nulled_and_the_row_kept() {
        let mut problems = Vec::new();
        let row = ok_builder()
            .created_at(Some("16 Jun 2026".to_string()))
            .build_or_record("src", "doc-1", 3, &mut problems)
            .expect("the row survives");
        assert!(row.created_at.is_none());
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].item_uuid.as_deref(), Some("u-1"));
        assert_eq!(problems[0].scope_key, "doc-1");
        assert_eq!(problems[0].outcome, Outcome::Nulled);
        assert_eq!(problems[0].field.as_deref(), Some("created_at"));
        assert_eq!(problems[0].sample, "16 Jun 2026");
    }

    /// Two bad stamps on one record are two rows with two ids — the
    /// store's primary key is the problem, not the record. Under the
    /// old item-keyed table this was a constraint failure on the
    /// second insert.
    #[test]
    fn two_bad_stamps_are_two_rows() {
        let mut problems = Vec::new();
        let row = ok_builder()
            .created_at(Some("16 Jun 2026".to_string()))
            .modified_at(Some("yesterday".to_string()))
            .build_or_record("src", "doc-1", 3, &mut problems)
            .expect("the row survives");
        assert!(row.created_at.is_none() && row.modified_at.is_none());
        assert_eq!(problems.len(), 2);
        assert_ne!(problems[0].problem_uuid, problems[1].problem_uuid);
        let mut again = Vec::new();
        ok_builder()
            .created_at(Some("16 Jun 2026".to_string()))
            .modified_at(Some("yesterday".to_string()))
            .build_or_record("src", "doc-1", 3, &mut again);
        assert_eq!(
            problems.iter().map(|p| &p.problem_uuid).collect::<Vec<_>>(),
            again.iter().map(|p| &p.problem_uuid).collect::<Vec<_>>(),
            "the same record on the next run mints the same ids"
        );
    }

    /// `modified_at` is held to the same form as `created_at`, and the
    /// problem row names which of the two gave.
    #[test]
    fn a_bad_modified_at_is_nulled_by_name() {
        let mut problems = Vec::new();
        let row = ok_builder()
            .created_at(Some("2026-06-16T00:00:00+00:00".to_string()))
            .modified_at(Some("yesterday".to_string()))
            .build_or_record("src", "doc-1", 3, &mut problems)
            .expect("the row survives");
        assert_eq!(row.created_at.as_deref(), Some("2026-06-16T00:00:00+00:00"));
        assert!(row.modified_at.is_none());
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].field.as_deref(), Some("modified_at"));
        let err = ok_builder()
            .modified_at(Some("yesterday".to_string()))
            .build()
            .expect_err("rejected outright by build");
        assert!(
            matches!(
                err,
                GridRowError::InvalidStamp {
                    field: "modified_at",
                    ..
                }
            ),
            "{err}"
        );
    }

    #[test]
    fn a_row_is_not_a_document_unless_it_says_so() {
        assert!(!ok_builder().build().unwrap().is_document);
        assert!(ok_builder().is_document(true).build().unwrap().is_document);
    }

    #[test]
    fn a_row_without_identity_is_dropped() {
        let mut problems = Vec::new();
        let row = ok_builder()
            .uuid("")
            .build_or_record("src", "doc-1", 3, &mut problems);
        assert!(row.is_none());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].item_uuid.is_none());
        assert_eq!(problems[0].outcome, Outcome::Dropped);
        assert_eq!(problems[0].reason, Reason::NoIdentity);
        assert_eq!(problems[0].field.as_deref(), Some("uuid"));
    }
}
