// What a grid row answers to beyond its own columns' search keys: its ids,
// the people it names, its title, its names. One row of the grid index's
// `terms` table per term, so a pasted id or address is one lookup, whatever
// column holds it.

/// What a term is to its row. Stored as its [`code`](SearchTermKind::code).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[strum(serialize_all = "snake_case")]
#[repr(u8)]
pub enum SearchTermKind {
    /// The row's own uuid.
    Id = 1,
    /// The uuid of something the row is in other than its document: its
    /// conversation, its Notion page. A row inside a document answers to
    /// the document's own `Id` through the document's row.
    Container = 2,
    /// The handle of the row's author.
    From = 3,
    /// The title of a document, on its own row; the rows inside it answer
    /// to it through the document's row.
    Title = 4,
    /// A name the row shows: its channel, its account.
    Name = 5,
    /// The handle of someone the row was addressed to: an email's To.
    To = 6,
    /// The handle of someone copied on the row: an email's Cc.
    Cc = 7,
    /// Where the row is filed upstream: an email's mailboxes and labels.
    Label = 8,
    /// The handle of someone sent a blind copy: an email's Bcc, which only
    /// its sender's copy holds.
    Bcc = 9,
    /// The handle of someone the row's text names where its source marks
    /// the name up as a person: Slack's `<@U…>`, an email's `@` link.
    Mention = 10,
    /// The name the row's author was shown under: what `from:` matches
    /// for an author with no handle, an AI model or an account label.
    Author = 11,
    /// Who a contact's own row is about: each of the card's handles, and
    /// the names it gives. What `with:` finds a contact's card by.
    About = 12,
    /// Who took part in a conversation, on its document's own row: every
    /// author, recipient, mention and reactor of the messages it holds,
    /// by handle where the source has one, else by the name shown. What
    /// `with:` finds a conversation by, so `is:document with:…` lists
    /// the conversations someone was in.
    Participant = 13,
    /// Who a conversation with no title of its own is named after, on its
    /// document's own row: a direct message's other party, a group's
    /// members, by handle where the source has one, else by the name
    /// shown. What the grid's Subject cell draws as chips, and what `with:`
    /// finds a direct message by when its other party wrote nothing in it.
    Subject = 14,
    /// The row's own id as its source gave it, where that is a uuid (a
    /// Notion page's, for one), written lowercase with dashes however the
    /// source spelled it: what an id or a link copied from the source
    /// finds the row by.
    UpstreamId = 15,
    /// Where the row was: a place's name (a city, a landmark) or an H3
    /// cell it falls in. What `place:` finds a photo by.
    Place = 16,
    /// The row's caption, where it has one apart from its body: a
    /// photo's. What `caption:` finds it by, since a photo has no page
    /// for free text to search.
    Caption = 17,
    /// A keyword the row is tagged with, or one above it in its source's
    /// keyword tree: a photo's. What `keyword:` finds it by.
    Keyword = 18,
    /// The name of someone shown in the row: a person a photo's face or
    /// keyword tags. What `with:` and `pictured:` find a photo by.
    Pictured = 19,
    /// The row's star rating, `1` to `5`, where it has one. What
    /// `rating:` finds a photo by.
    Rating = 20,
    /// A collection the row is in, by its name, the name of each set
    /// above it, and its whole path: a photo's albums. What
    /// `collection:` finds it by.
    Collection = 21,
    /// The row's thumbs up or down, `up` or `down`, where its source has
    /// one: a Lightroom photo picked or rejected. What `pick:` finds it by.
    Pick = 22,
    /// `unknown` on a row whose time was read as UTC because neither the
    /// record nor its source's config names a time zone: a Lightroom photo
    /// whose camera recorded none. What `time_zone:unknown` finds it by.
    TimeZone = 23,
}

impl SearchTermKind {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }

    /// What the search terms store. A code, once given, keeps its kind.
    pub fn code(self) -> u8 {
        self as u8
    }

    /// `None` for a code this build does not know.
    pub fn from_code(code: i64) -> Option<Self> {
        use strum::VariantArray;
        Self::VARIANTS
            .iter()
            .copied()
            .find(|k| i64::from(k.code()) == code)
    }

    /// How strongly a match in this kind says the row is the one meant:
    /// its own id beats its author or addressee, which beat someone
    /// copied or named in it and what contains it, then its title and
    /// labels, and last a name it shows.
    pub fn affinity(self) -> u8 {
        match self {
            SearchTermKind::Id | SearchTermKind::UpstreamId => 5,
            SearchTermKind::From | SearchTermKind::To | SearchTermKind::About => 4,
            SearchTermKind::Cc
            | SearchTermKind::Bcc
            | SearchTermKind::Mention
            | SearchTermKind::Container => 3,
            SearchTermKind::Title
            | SearchTermKind::Subject
            | SearchTermKind::Label
            | SearchTermKind::Place
            | SearchTermKind::Caption
            | SearchTermKind::Keyword
            | SearchTermKind::Pictured
            | SearchTermKind::Collection => 2,
            SearchTermKind::Author
            | SearchTermKind::Name
            | SearchTermKind::Participant
            | SearchTermKind::Rating
            | SearchTermKind::Pick
            | SearchTermKind::TimeZone => 1,
        }
    }

    /// Whether the value is a person's handle, in some role on the row.
    pub fn is_person(self) -> bool {
        match self {
            SearchTermKind::From
            | SearchTermKind::To
            | SearchTermKind::Cc
            | SearchTermKind::Bcc
            | SearchTermKind::Mention => true,
            SearchTermKind::Id
            | SearchTermKind::UpstreamId
            | SearchTermKind::Container
            | SearchTermKind::Title
            | SearchTermKind::Name
            | SearchTermKind::Author
            | SearchTermKind::About
            | SearchTermKind::Participant
            | SearchTermKind::Subject
            | SearchTermKind::Label
            | SearchTermKind::Place
            | SearchTermKind::Caption
            | SearchTermKind::Keyword
            | SearchTermKind::Pictured
            | SearchTermKind::Rating
            | SearchTermKind::Pick
            | SearchTermKind::TimeZone
            | SearchTermKind::Collection => false,
        }
    }
}

/// The kinds of term a row inside a document answers to through the
/// document's own row, where they are stored once: the document's id and
/// its title. Every other kind is the row's own.
pub const FROM_THE_DOCUMENT: &[SearchTermKind] = &[SearchTermKind::Id, SearchTermKind::Title];

/// The columns of a `grid_rows` row its terms come from.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct SearchTermSource {
    /// The row's `rowid` in `grid_rows`, which its terms name it by.
    pub row_id: i64,
    pub uuid: String,
    pub conversation_uuid: String,
    pub document_uuid: Option<String>,
    pub notion_page_uuid: Option<String>,
    pub upstream_id: Option<String>,
    pub author_handle: Option<String>,
    pub conversation_name: Option<String>,
    pub author: Option<String>,
    pub channel: Option<String>,
    pub account: Option<String>,
    pub supplied_terms: Option<String>,
    pub people: Option<String>,
}

impl SearchTermSource {
    /// The `SELECT` list that reads one from `grid_rows`.
    pub const COLUMNS: &'static str = "rowid AS row_id, uuid, conversation_uuid, document_uuid, \
         notion_page_uuid, upstream_id, author_handle, conversation_name, author, channel, \
         account, supplied_terms, people";

    /// The document the row is inside, when it is not the document's own
    /// row.
    fn inside(&self) -> Option<&str> {
        self.document_uuid
            .as_deref()
            .filter(|document| *document != self.uuid)
    }
}

/// `value` as a term of `kind` stores it: an id that is a uuid lowercase
/// with dashes, so a lookup is one comparison however it was typed or
/// written; anything else as it is.
pub fn stored_value(kind: SearchTermKind, value: &str) -> String {
    let id = matches!(
        kind,
        SearchTermKind::Id | SearchTermKind::UpstreamId | SearchTermKind::Container
    );
    id.then(|| datalib_uuid_text::canonical(value))
        .flatten()
        .unwrap_or_else(|| value.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchTerm {
    pub kind: SearchTermKind,
    pub value: String,
}

impl SearchTerm {
    pub fn new(kind: SearchTermKind, value: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
        }
    }
}

/// A row's supplied terms as `grid_rows.supplied_terms` holds them: a JSON
/// array of `[kind, value]` pairs, sorted and each once, so an unchanged
/// row writes the same bytes. `None` for no terms.
pub fn encode_supplied(terms: impl IntoIterator<Item = SearchTerm>) -> Option<String> {
    let pairs: std::collections::BTreeSet<(&'static str, String)> = terms
        .into_iter()
        .map(|t| (t.kind.as_str(), t.value))
        .collect();
    (!pairs.is_empty()).then(|| serde_json::to_string(&pairs).expect("pairs of strings serialize"))
}

pub fn decode_supplied(json: &str) -> Result<Vec<SearchTerm>, String> {
    let pairs: Vec<(String, String)> =
        serde_json::from_str(json).map_err(|e| format!("supplied_terms {json:?}: {e}"))?;
    pairs
        .into_iter()
        .map(|(kind, value)| match SearchTermKind::parse(&kind) {
            Some(kind) => Ok(SearchTerm { kind, value }),
            None => Err(format!(
                "a supplied search term of a kind this build does not know: {kind:?}"
            )),
        })
        .collect()
}

/// Every term `row` answers to, each `(kind, value)` once and in kind
/// order, ids as [`stored_value`] writes them. An id is a `Container` only
/// when it is neither the row's own nor its document's, a row inside a
/// document has no `Title` ([`FROM_THE_DOCUMENT`]), and an empty value is
/// no term.
pub fn search_terms_of(row: &SearchTermSource) -> Vec<SearchTerm> {
    let inside = row.inside();
    let containers = [
        Some(row.conversation_uuid.as_str()),
        row.document_uuid.as_deref(),
        row.notion_page_uuid.as_deref(),
    ];
    let names = [row.channel.as_deref(), row.account.as_deref()];
    // Only an upstream id that is a uuid is a term: a pasted id is read as
    // a uuid or a handle (`query::identifier`), and `id:` reads the column.
    let upstream_id = row
        .upstream_id
        .as_deref()
        .filter(|id| datalib_uuid_text::canonical(id).is_some());
    let title = row
        .conversation_name
        .as_deref()
        .filter(|_| inside.is_none());
    let candidates = std::iter::once((SearchTermKind::Id, Some(row.uuid.as_str())))
        .chain(std::iter::once((SearchTermKind::UpstreamId, upstream_id)))
        .chain(
            containers
                .into_iter()
                .filter(|id| *id != Some(row.uuid.as_str()) && *id != inside)
                .map(|id| (SearchTermKind::Container, id)),
        )
        .chain(std::iter::once((
            SearchTermKind::From,
            row.author_handle.as_deref(),
        )))
        .chain(std::iter::once((SearchTermKind::Title, title)))
        .chain(std::iter::once((
            SearchTermKind::Author,
            row.author.as_deref(),
        )))
        .chain(names.into_iter().map(|name| (SearchTermKind::Name, name)));
    let mut out: Vec<SearchTerm> = Vec::new();
    for (kind, value) in candidates {
        let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            continue;
        };
        let value = stored_value(kind, value);
        if !out.iter().any(|t| t.kind == kind && t.value == value) {
            out.push(SearchTerm { kind, value });
        }
    }
    out
}

/// What [`search_terms_of`] derives and how [`TERMS_DDL`] lays it out. It
/// is part of the shape of the grid's tables in the grid index, which a
/// build that moves it fills again, so change it whenever either changes. A kind a render
/// starts to supply needs no change: it arrives as its rows are written.
pub const TERMS_SHAPE: &str = "12";

/// The search terms' tables in the grid index, dictionary-encoded: each grid row once in
/// `rows`, each distinct value once in `vals`, and a term is three
/// integers. A row's `row_id` is its `rowid` in `grid_rows`, which every
/// index of `grid_rows` ends in, so a filter on a column and one on the
/// terms both come out as row ids; `doc_row_id` is its document's own
/// row, through which it answers to [`FROM_THE_DOCUMENT`]. The two FTS5 indexes cover `vals` alone, linked by rowid:
/// `vals_fts` by word, keeping `@ . - _ + : /` inside a token so an id or
/// a handle is one token (`docs/dev/doltlite.md` § "Full-text search
/// (FTS5)"), and `vals_tri` by every run of three characters, so a value
/// holding a bare word is looked up rather than read from every value.
pub const TERMS_DDL: &[&str] = &[
    // The words beside `terms.kind`'s numbers: one row per
    // [`SearchTermKind`], written from the enum each time the index opens.
    "CREATE TABLE IF NOT EXISTS term_kinds (kind INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE)",
    "CREATE TABLE IF NOT EXISTS rows (row_id INTEGER PRIMARY KEY, \
     uuid TEXT NOT NULL UNIQUE, doc_row_id INTEGER, is_document INTEGER NOT NULL)",
    "CREATE INDEX IF NOT EXISTS rows_by_doc ON rows (doc_row_id)",
    "CREATE TABLE IF NOT EXISTS vals (val_id INTEGER PRIMARY KEY, value TEXT NOT NULL UNIQUE)",
    "CREATE TABLE IF NOT EXISTS terms (val_id INTEGER NOT NULL, kind INTEGER NOT NULL, \
     row_id INTEGER NOT NULL, PRIMARY KEY (val_id, kind, row_id)) WITHOUT ROWID",
    "CREATE INDEX IF NOT EXISTS terms_by_row ON terms (row_id)",
    // A quoted value or a handle on a search key matches a whole value,
    // case-blind.
    "CREATE INDEX IF NOT EXISTS vals_nocase ON vals (value COLLATE NOCASE)",
    "CREATE VIRTUAL TABLE IF NOT EXISTS vals_fts USING fts5(value, content='', \
     contentless_delete=1, tokenize=\"unicode61 tokenchars '@.-_+:/'\")",
    "CREATE VIRTUAL TABLE IF NOT EXISTS vals_tri USING fts5(value, content='', \
     contentless_delete=1, tokenize='trigram')",
    // Each handle with every name it was seen under, so a name finds the
    // handles of whoever went by it (`datalib_etl_render::search_terms`).
    "CREATE TABLE IF NOT EXISTS names (handle TEXT NOT NULL, name TEXT NOT NULL, \
     PRIMARY KEY (handle, name)) WITHOUT ROWID",
    "CREATE INDEX IF NOT EXISTS names_by_name ON names (name COLLATE NOCASE)",
    // Each handle a source says is its account's own, so `me` finds them.
    "CREATE TABLE IF NOT EXISTS account_handles (handle TEXT NOT NULL, \
     source_id TEXT NOT NULL, PRIMARY KEY (handle, source_id)) WITHOUT ROWID",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> SearchTermSource {
        SearchTermSource {
            uuid: "m-1".into(),
            conversation_uuid: "c-1".into(),
            document_uuid: Some("c-1".into()),
            author_handle: Some("email:ann@example.com".into()),
            conversation_name: Some("Away team roster".into()),
            author: Some("Ann".into()),
            channel: Some("".into()),
            ..SearchTermSource::default()
        }
    }

    fn pairs(terms: &[SearchTerm]) -> Vec<(&str, &str)> {
        terms
            .iter()
            .map(|t| (t.kind.as_str(), t.value.as_str()))
            .collect()
    }

    /// A message's document and title are its document's, stored once on
    /// the document's row; a container other than its document is its own.
    #[test]
    fn a_message_answers_to_its_id_its_author_and_any_other_container() {
        assert_eq!(
            pairs(&search_terms_of(&row())),
            [
                ("id", "m-1"),
                ("from", "email:ann@example.com"),
                ("author", "Ann"),
            ]
        );
        let in_a_thread = SearchTermSource {
            conversation_uuid: "t-1".into(),
            ..row()
        };
        assert_eq!(
            pairs(&search_terms_of(&in_a_thread))[..2],
            [("id", "m-1"), ("container", "t-1")]
        );
        let document = SearchTermSource {
            uuid: "c-1".into(),
            ..row()
        };
        assert!(pairs(&search_terms_of(&document)).contains(&("title", "Away team roster")));
    }

    /// A row's supplied terms are a set: in any order and with repeats they
    /// write one spelling, so an unchanged row is unchanged in its store.
    #[test]
    fn supplied_terms_are_one_sorted_set_and_read_back() {
        use SearchTermKind::{Label, Mention, To};
        let written = encode_supplied([
            SearchTerm::new(To, "email:bo@example.com"),
            SearchTerm::new(Label, "Inbox"),
            SearchTerm::new(To, "email:bo@example.com"),
            SearchTerm::new(Mention, "slack:T/U1"),
        ])
        .unwrap();
        assert_eq!(
            written,
            r#"[["label","Inbox"],["mention","slack:T/U1"],["to","email:bo@example.com"]]"#
        );
        assert_eq!(
            pairs(&decode_supplied(&written).unwrap()),
            [
                ("label", "Inbox"),
                ("mention", "slack:T/U1"),
                ("to", "email:bo@example.com")
            ]
        );
        assert_eq!(encode_supplied([]), None);
        assert!(decode_supplied(r#"[["shoe_size","9"]]"#).is_err());
    }

    /// A Notion page's id as Notion writes it is what a link to the page
    /// carries, in one spelling however the source wrote it; a key datalib
    /// composed is no term.
    #[test]
    fn an_upstream_id_is_a_term_when_it_is_a_uuid() {
        for written in [
            "b1d6e000-1701-4d00-8000-000000000001",
            "B1D6E000-1701-4D00-8000-000000000001",
            "b1d6e00017014d008000000000000001",
        ] {
            let page = SearchTermSource {
                upstream_id: Some(written.into()),
                ..row()
            };
            assert_eq!(
                pairs(&search_terms_of(&page))[..2],
                [
                    ("id", "m-1"),
                    ("upstream_id", "b1d6e000-1701-4d00-8000-000000000001")
                ],
                "{written}"
            );
        }
        let period = SearchTermSource {
            upstream_id: Some("2369-04".into()),
            ..row()
        };
        assert_eq!(search_terms_of(&period), search_terms_of(&row()));
    }

    /// A conversation's own row is its conversation and its document: one
    /// id, not three.
    #[test]
    fn a_document_row_is_not_its_own_container() {
        let doc = SearchTermSource {
            uuid: "c-1".into(),
            ..row()
        };
        let terms = search_terms_of(&doc);
        assert_eq!(
            terms.iter().filter(|t| t.value == "c-1").count(),
            1,
            "{terms:?}"
        );
        assert_eq!(terms[0].kind, SearchTermKind::Id);
    }

    #[test]
    fn every_kind_reads_back_by_its_spelling_and_its_code() {
        use strum::VariantArray;
        for kind in SearchTermKind::VARIANTS {
            assert_eq!(SearchTermKind::parse(kind.as_str()), Some(*kind));
            assert_eq!(
                SearchTermKind::from_code(i64::from(kind.code())),
                Some(*kind)
            );
        }
        assert_eq!(SearchTermKind::parse("reactor"), None);
        assert_eq!(SearchTermKind::from_code(0), None);
    }

    /// A stored code is a promise: a kind keeps its number, or every index
    /// written before reads its terms as another kind.
    #[test]
    fn the_codes_are_the_ones_files_hold() {
        let codes: Vec<(SearchTermKind, u8)> = [
            SearchTermKind::Id,
            SearchTermKind::Container,
            SearchTermKind::From,
            SearchTermKind::Title,
            SearchTermKind::Name,
            SearchTermKind::To,
            SearchTermKind::Cc,
            SearchTermKind::Label,
            SearchTermKind::Bcc,
            SearchTermKind::Mention,
            SearchTermKind::Author,
            SearchTermKind::UpstreamId,
            SearchTermKind::Place,
            SearchTermKind::Caption,
        ]
        .into_iter()
        .map(|k| (k, k.code()))
        .collect();
        assert_eq!(
            codes,
            [
                (SearchTermKind::Id, 1),
                (SearchTermKind::Container, 2),
                (SearchTermKind::From, 3),
                (SearchTermKind::Title, 4),
                (SearchTermKind::Name, 5),
                (SearchTermKind::To, 6),
                (SearchTermKind::Cc, 7),
                (SearchTermKind::Label, 8),
                (SearchTermKind::Bcc, 9),
                (SearchTermKind::Mention, 10),
                (SearchTermKind::Author, 11),
                (SearchTermKind::UpstreamId, 15),
                (SearchTermKind::Place, 16),
                (SearchTermKind::Caption, 17),
            ]
        );
    }
}
