//! What the search grid's columns are, and the source identity the
//! applet resolves before a row goes out: the group's name rather than
//! its id, led by the configured source's own mark (Gmail rather than
//! Mail, when the config says which) — the Manage screen's Name cell.
//! It reads `config.toml`: the names live there and nowhere in the
//! index, which is what keeps renaming a source free of a re-index.

use std::collections::HashMap;
use std::path::Path;

use datalib_columns::{
    source_catalog, ColumnSearch, ColumnSpec, ColumnType, Identity, KeyValues, SearchKeySpec,
    ValueSuggestion,
};
use datalib_handle::{Handle, HandleKind};
use datalib_query::table::{Column, FreeText, SearchTable};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_unified_grid_and_search_index::grid_columns::GridColumn;
use datalib_unified_grid_and_search_index::kind_columns::KIND_COLUMNS;
use datalib_unified_grid_and_search_index::query::{AT, MUTED, MUTED_WORDS};
use datalib_unified_grid_and_search_index::search::{AboveNode, SearchRow, SubjectPerson};
use datalib_unified_grid_and_search_index::terms_keys::{Cells, TERMS_KEYS};
use datalib_unified_grid_and_search_index::under_node;
use datalib_unified_grid_and_search_index::view::{self, View};
use serde::Deserialize;

/// The Author cell (docs/dev/chips.md § "In a grid"): the handle
/// as a URI for its id, so the viewer resolves it as it does a chip link
/// in a document, the name the source showed for its label, and the
/// handle kind's mark. A row with neither has no author to draw.
pub fn author_identity(author: &str, handle: Option<&str>) -> Option<Identity> {
    let handle = handle.and_then(Handle::parse);
    if author.is_empty() && handle.is_none() {
        return None;
    }
    let label = match (&handle, author.is_empty()) {
        (Some(h), true) => h.value().to_string(),
        _ => author.to_string(),
    };
    Some(Identity {
        id: handle
            .as_ref()
            .map_or_else(|| author.to_string(), Handle::to_uri),
        label,
        icon: handle.as_ref().map(|h| handle_mark(h.kind()).to_string()),
        detail: handle.as_ref().map(|h| h.describe(author)),
        entity: None,
        group: None,
        step: None,
    })
}

/// The Name cell: on a contact's own row its Contact chip; on a
/// conversation named by its people, each of them, a chip where they have
/// a handle; elsewhere the row's own chip (`own`). Empty for a row with
/// none of those.
pub fn name_identities(
    contact: Option<&Identity>,
    people: &[SubjectPerson],
    own: Option<Identity>,
) -> Vec<Identity> {
    if let Some(contact) = contact {
        return vec![contact.clone()];
    }
    if !people.is_empty() {
        return people
            .iter()
            .filter_map(|p| match Handle::parse(&p.value) {
                Some(h) => author_identity(p.name.as_deref().unwrap_or_default(), Some(h.as_str())),
                None => author_identity(&p.value, None),
            })
            .collect();
    }
    own.into_iter().collect()
}

/// The Contact cell: the contact's name, a chip where its first address,
/// else its first number, makes a handle, else by any handle the contact
/// has (a LinkedIn profile, a Slack user), else by its own page where it
/// is a person (`page`); plain text for a group with no handle. Only a
/// contact's own row has one.
pub fn contact_identity(
    contact: Option<&str>,
    email: Option<&str>,
    phone: Option<&str>,
    handles: &[String],
    page: Option<&str>,
) -> Option<Identity> {
    let name = contact.filter(|c| !c.is_empty())?;
    let handle = email
        .and_then(Handle::email)
        .or_else(|| phone.and_then(Handle::tel))
        .or_else(|| handles.iter().find_map(|h| Handle::parse(h)));
    let id = match (&handle, page) {
        (Some(handle), _) => handle.to_uri(),
        (None, Some(page)) => datalib_contact_schema::contact_page_uri(page),
        (None, None) => name.to_string(),
    };
    Some(Identity {
        id,
        label: name.to_string(),
        icon: handle.as_ref().map(|h| handle_mark(h.kind()).to_string()),
        detail: handle.as_ref().map(|h| h.describe(name)),
        entity: None,
        group: None,
        step: None,
    })
}

/// The icon token for a handle kind; `KIND_ICON` in `ui/src/cards/contacts.ts`
/// is the same table.
pub(crate) fn handle_mark(kind: HandleKind) -> &'static str {
    match kind {
        HandleKind::Email => "email",
        HandleKind::Tel => "sms",
        HandleKind::Slack => "slack",
        HandleKind::Discord => "discord",
        HandleKind::SignalAci => "signal",
        HandleKind::Facebook => "facebook",
        HandleKind::Linkedin => "linkedin",
        HandleKind::Google => "google",
        HandleKind::Github => "github",
        HandleKind::Gitlab => "gitlab",
        HandleKind::Notion => "notion",
        HandleKind::Whatsapp => "whatsapp",
        HandleKind::ApplePhotos => "apple_photos",
        HandleKind::Lightroom => "lightroom",
        HandleKind::Me => "contacts",
        HandleKind::AiModel => "system",
    }
}

pub fn columns() -> Vec<ColumnSpec> {
    let mut columns = searchable::<GridColumn>(declared());
    // No column of the index: `mutes::mark` fills it.
    columns.push(ColumnSpec {
        search: Some(ColumnSearch {
            key: MUTED.into(),
            field: "muted".into(),
            partial: false,
        }),
        ..ColumnSpec::new("muted_chip", "Muted", ColumnType::Chips)
            .describe(
                "On a problem a person muted: someone has seen it and asked not to be told \
                 again. It counts toward nothing until it changes or is unmuted. Right-click \
                 problems to mute or unmute them; `muted:no` leaves the muted ones out.",
            )
            .hidden()
            .unsorted()
    });
    columns
}

/// Every key `T`'s search reads (`datalib_unified_grid_and_search_index::query`), with
/// what its values are.
pub fn keys_of<T: SearchTable>() -> Vec<SearchKeySpec> {
    let key = |key, values| SearchKeySpec {
        key,
        aliases: &[],
        values,
        partial: false,
    };
    let mut keys: Vec<SearchKeySpec> = T::KEYS
        .iter()
        .map(|k| SearchKeySpec {
            key: k.key,
            aliases: k.aliases,
            values: match k.vocabulary {
                Some(words) => KeyValues::Words { words: words() },
                // Every table that files its rows under a source names
                // the column so (AGENTS.md, "A source's id is not its name").
                None if k.column.as_str() == "source_id" => KeyValues::Source,
                None => KeyValues::Text,
            },
            partial: false,
        })
        .collect();
    if T::RANGE.is_some() {
        keys.push(key("before", KeyValues::Stamp));
        keys.push(SearchKeySpec {
            aliases: &["since"],
            ..key("after", KeyValues::Stamp)
        });
    }
    if !T::FLAGS.is_empty() {
        let words = T::FLAGS.iter().map(|(word, _)| *word).collect();
        keys.push(key("is", KeyValues::Words { words }));
    }
    if matches!(T::FREE_TEXT, FreeText::Ranked) {
        keys.push(key(
            "semantic",
            KeyValues::Words {
                words: vec!["off", "on"],
            },
        ));
    }
    keys
}

/// The grid's keys: its columns', those that read the search terms, and
/// those of what only one kind of row has.
pub fn grid_keys() -> Vec<SearchKeySpec> {
    let mut keys = keys_of::<DatalibNode>();
    keys.extend(TERMS_KEYS.iter().map(|k| SearchKeySpec {
        key: k.key,
        aliases: k.aliases,
        values: if k.person {
            KeyValues::Person
        } else if k.cells == Cells::Box {
            KeyValues::Box
        } else {
            KeyValues::Text
        },
        partial: true,
    }));
    keys.push(SearchKeySpec {
        key: AT,
        aliases: &[],
        values: KeyValues::Node,
        partial: false,
    });
    keys.extend(KIND_COLUMNS.iter().map(|k| SearchKeySpec {
        key: k.key,
        aliases: &[],
        values: match k.vocabulary {
            Some(words) => KeyValues::Words { words: words() },
            None => KeyValues::Text,
        },
        partial: false,
    }));
    keys.push(SearchKeySpec {
        key: MUTED,
        aliases: &[],
        values: KeyValues::Words {
            words: MUTED_WORDS.to_vec(),
        },
        partial: false,
    });
    keys.extend(under_node::names().map(|key| SearchKeySpec {
        key,
        aliases: &[],
        values: match under_node::key(key) {
            Some(under_node::Under::Id) => KeyValues::Node,
            _ => KeyValues::Text,
        },
        partial: false,
    }));
    keys
}

/// `…/values?key=…&typed=…&q=…`: one key's values holding `typed`,
/// among the rows the rest of the query `q` keeps.
#[derive(Debug, Deserialize)]
pub struct ValuesParams {
    pub key: String,
    #[serde(default)]
    pub typed: String,
    #[serde(default)]
    pub q: String,
}

/// Where a key's values come from.
pub enum ValueSource<C> {
    /// Its closed set.
    Words(Vec<&'static str>),
    /// The column's values among the rows.
    Column(C),
    /// Nothing to offer: a date, the words free text ranks by, a key
    /// the table does not have.
    Nothing,
}

pub fn value_source<T: SearchTable>(key: &str) -> ValueSource<T::Column> {
    if key == "is" {
        return ValueSource::Words(T::FLAGS.iter().map(|(word, _)| *word).collect());
    }
    match datalib_query::table::key::<T>(key) {
        Some(k) => match k.vocabulary {
            Some(words) => ValueSource::Words(words()),
            None => ValueSource::Column(k.column),
        },
        None => ValueSource::Nothing,
    }
}

/// The words holding `typed`, case-blind, in their own order.
pub fn words_holding(words: &[&'static str], typed: &str) -> Vec<ValueSuggestion> {
    let typed = typed.to_lowercase();
    words
        .iter()
        .filter(|w| w.to_lowercase().contains(&typed))
        .map(|w| ValueSuggestion {
            value: (*w).to_string(),
            count: None,
            label: None,
        })
        .collect()
}

pub fn counted(values: Vec<(String, u64)>) -> Vec<ValueSuggestion> {
    values
        .into_iter()
        .map(|(value, count)| ValueSuggestion {
            value,
            count: Some(count),
            label: None,
        })
        .collect()
}

/// The search bar is a grid's one filter: each column says which of its
/// keys filters its cells.
pub fn searchable<V: View>(mut columns: Vec<ColumnSpec>) -> Vec<ColumnSpec> {
    for c in &mut columns {
        c.search = view::for_column::<V>(&c.field).map(|(key, field)| ColumnSearch {
            key: key.into(),
            field: field.into(),
            partial: view::filters_by_terms::<V>(&c.field),
        });
    }
    columns
}

fn declared() -> Vec<ColumnSpec> {
    vec![
        // Hidden until a row has one: the grid shows it as soon as one does.
        ColumnSpec::new("image", "Picture", ColumnType::Image)
            .describe("The photo or video's picture, from the applet that serves photos.")
            .hidden(),
        ColumnSpec::new("score", "Score", ColumnType::Number).describe(
            "How well the row matched a free-text search. Not comparable across searches.",
        ),
        ColumnSpec::new("source_ref", "Source", ColumnType::Identity).describe(
            "The configured source this row came from, led by the mark of the service it \
             mirrors — its id is its directory under the data root; the cell shows the name \
             config.toml gives it.",
        ),
        // Second, so what a row says is on screen at any width.
        ColumnSpec::new("snippet", "Contents", ColumnType::Text),
        ColumnSpec::new("kind", "Type", ColumnType::Text),
        ColumnSpec::new("name_ref", "Name", ColumnType::Identities).describe(
            "The row's own name: a document's, a channel's or a folder's; a conversation \
             with no name of its own, the people it is named after, as chips; a contact's \
             own row, the contact, as a chip. Empty on a row inside a document, which In \
             ends at. `subject:` finds a document by its name. Sorting by it orders the \
             named rows by name, and the rest after them.",
        ),
        ColumnSpec::new("above_ref", "In", ColumnType::Identities)
            .describe(
                "Where the row sits, top first, ending at the document it is in: a workspace, \
                 a channel and a thread; a project and its organization; a file's folders. \
                 Double-click the document to open it. Keep only keeps the rows under the \
                 nearest; `channel:`, `project:`, `org:`, `account:` and `calendar:` find one \
                 by name.",
            )
            .unsorted(),
        ColumnSpec::new("touched_at", "Touched", ColumnType::Datetime).describe(
            "When it last changed at its source: Modified where the row has one, else \
             Created. The grid's newest-first order sorts on it.",
        ),
        ColumnSpec::new("created_at", "Created", ColumnType::Datetime)
            .describe(
                "When the thing came into being, as the source wrote it: a message's own \
                 stamp; for a document, the earliest moment in it; for a calendar event, \
                 when it happens.",
            )
            .hidden(),
        // Off by default in the unified grid, where most rows are
        // messages with nothing here; a Browse of one source names it,
        // and there — one row per thread — it is the column that says
        // which are still alive.
        ColumnSpec::new("modified_at", "Modified", ColumnType::Datetime)
            .describe(
                "When it last changed, as the source wrote it: the last message of a \
                 thread, a PR's updated_at, a page's last_edited_time. Empty on a row \
                 not known to have changed since it was created.",
            )
            .hidden(),
        ColumnSpec::new("author_ref", "Author", ColumnType::Identity).describe(
            "Who wrote it, as the source showed them. Where the source has an identifier \
             for them — an address, a number, a Slack user — the cell is a chip the \
             contacts app resolves, and `from:` finds it by that identifier.",
        ),
        ColumnSpec::new("contact_ref", "Contact", ColumnType::Identity)
            .describe(
                "On a contact's own row, who it is: a chip drawn from the contact's first \
                 email address, else its first phone number, else any other handle it has \
                 (a LinkedIn profile, a Slack user), so it shows their photo and the name \
                 your contacts give them.",
            )
            .hidden(),
        ColumnSpec::new("email", "Email", ColumnType::Text)
            .describe("A contact's first email address.")
            .hidden(),
        ColumnSpec::new("phone", "Phone", ColumnType::Text)
            .describe("A contact's first phone number, as the address book wrote it.")
            .hidden(),
        ColumnSpec::new("size_bytes", "Size", ColumnType::Bytes).hidden(),
        ColumnSpec::new("item_count", "Items", ColumnType::Count)
            .describe(
                "What is being counted depends on the row's Type: messages for a chat, \
                 pages for a PDF.",
            )
            .hidden(),
        // Set only on a diff group's rows; a real source's rows carry
        // null in both, and the grid colours a row off the first.
        ColumnSpec::new("diff_status", "Change", ColumnType::Text)
            .describe(
                "How this row differs between the two commits its diff group compares: \
                 added, removed, modified or unchanged. Empty on every real source's rows.",
            )
            .hidden(),
        ColumnSpec::new("diff_changed_columns", "Changed columns", ColumnType::Text)
            .describe("For a modified row, the columns whose value differs.")
            .hidden(),
        // What only a problem has; `kind:Problem` finds them.
        ColumnSpec::new("severity", "Severity", ColumnType::Text)
            .describe(
                "On a problem: error when something is not in your library, warning when it \
                 is but not all of it, or not as the source had it.",
            )
            .hidden(),
        ColumnSpec::new("code", "Problem", ColumnType::Text)
            .describe("On a problem, what went wrong, in one word: render_failed.")
            .hidden(),
        ColumnSpec::new("step_id", "Found by", ColumnType::Text)
            .describe("On a problem, the step that found it: slack/render_markdown.")
            .hidden(),
    ]
}

/// What a document is called where its page has no title: the title bar
/// says the same (`ui/src/cards/documentMenu.ts::documentTitle`).
pub const UNTITLED_DOCUMENT: &str = "Untitled document";

/// A document as its chip: its title, led by the mark of the source it
/// came from, named by its `datalib:node` URI (docs/dev/chips.md §"A
/// node").
pub fn document_identity(document_uuid: &str, title: Option<&str>, source: &Identity) -> Identity {
    Identity {
        id: document_uuid.to_string(),
        label: title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(UNTITLED_DOCUMENT)
            .to_string(),
        icon: source.icon.clone(),
        detail: Some(source.label.clone()),
        entity: Some(datalib_uri::Name::node(document_uuid).write()),
        group: None,
        step: None,
    }
}

/// A node above a row as its chip: its name, else its kind, led by its
/// source's mark, named by its `datalib:node` URI.
pub fn node_identity(node: &AboveNode, source: &Identity) -> Identity {
    Identity {
        id: node.uuid.clone(),
        label: node
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(&node.kind)
            .to_string(),
        icon: source.icon.clone(),
        detail: Some(node.kind.clone()),
        entity: Some(datalib_uri::Name::node(&node.uuid).write()),
        group: None,
        step: None,
    }
}

/// The type of a group that compares two of a source's commits.
const DIFF: &str = "diff";

/// What the config says about each group: its name, its type, and its
/// ingest step's params (which narrow the type to a variant); and the
/// ids of its steps and its applets, each in the config's order.
#[derive(Default)]
pub struct Sources {
    groups: HashMap<String, Group>,
    /// The groups' ids, in the config's order.
    order: Vec<String>,
    steps: Vec<String>,
    applets: Vec<String>,
}

struct Group {
    name: Option<String>,
    r#type: Option<String>,
    ingest_params: serde_json::Value,
}

impl Sources {
    /// Read leniently: a config the loader would reject still names its
    /// groups, and a name is all this needs. A file that is not TOML
    /// at all, or is absent, resolves nothing.
    pub fn read(root: &Path) -> Sources {
        let text = std::fs::read_to_string(root.join("config.toml")).unwrap_or_default();
        let Ok(doc) = toml::from_str::<toml::Value>(&text) else {
            return Sources::default();
        };
        let tables = |key: &str| -> Vec<&toml::Value> {
            doc.get(key)
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter(|v| v.is_table()).collect())
                .unwrap_or_default()
        };
        let s = |v: &toml::Value, k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        let order: Vec<String> = tables("groups")
            .into_iter()
            .filter_map(|v| s(v, "id"))
            .collect();
        let mut groups: HashMap<String, Group> = tables("groups")
            .into_iter()
            .filter_map(|v| {
                let id = s(v, "id")?;
                let name = s(v, "name")
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty());
                Some((
                    id,
                    Group {
                        name,
                        r#type: s(v, "type"),
                        ingest_params: serde_json::Value::Null,
                    },
                ))
            })
            .collect();
        let steps: Vec<String> = tables("steps")
            .into_iter()
            .filter_map(|v| s(v, "id"))
            .collect();
        let applets: Vec<String> = tables("applets")
            .into_iter()
            .filter_map(|v| s(v, "id"))
            .collect();
        for v in tables("steps") {
            // A step's id is `<group>/<function>`.
            let Some((group, "ingest")) = s(v, "id")
                .as_deref()
                .and_then(|id| id.split_once('/'))
                .map(|(g, f)| (g.to_string(), f))
            else {
                continue;
            };
            let Some(g) = groups.get_mut(&group) else {
                continue;
            };
            g.ingest_params = v
                .get("params")
                .and_then(|p| serde_json::to_value(p).ok())
                .unwrap_or(serde_json::Value::Null);
        }
        Sources {
            groups,
            order,
            steps,
            applets,
        }
    }

    fn type_of(&self, id: &str) -> Option<&str> {
        self.groups.get(id).and_then(|g| g.r#type.as_deref())
    }

    /// The groups that are sources, in the config's order: those with a
    /// type, less a comparison of two of a source's commits (`diff`).
    pub fn source_ids(&self) -> impl Iterator<Item = &str> {
        self.order
            .iter()
            .map(String::as_str)
            .filter(|id| self.type_of(id).is_some_and(|t| t != DIFF))
    }

    /// The comparisons of two of a source's commits, in the config's order.
    pub fn comparison_ids(&self) -> impl Iterator<Item = &str> {
        self.order
            .iter()
            .map(String::as_str)
            .filter(|id| self.type_of(id) == Some(DIFF))
    }

    /// The groups with no type that run a step: the indexes over every
    /// source, in the config's order. A group that only files applets
    /// runs none.
    pub fn index_ids(&self) -> impl Iterator<Item = &str> {
        self.order
            .iter()
            .map(String::as_str)
            .filter(|id| self.type_of(id).is_none() && self.steps_of(id).next().is_some())
    }

    /// The steps of `group`, in the config's order: those whose id's first
    /// part is the group's.
    pub fn steps_of<'a>(&'a self, group: &'a str) -> impl Iterator<Item = &'a str> {
        self.steps
            .iter()
            .map(String::as_str)
            .filter(move |id| id.split('/').next() == Some(group))
    }

    /// Whether `id` is a source, as `source_ids` counts one.
    pub fn is_source(&self, id: &str) -> bool {
        self.source_ids().any(|s| s == id)
    }

    /// The source whose data node under *Data* is `uuid`.
    pub fn source_of_data(&self, uuid: &str) -> Option<&str> {
        self.source_ids()
            .find(|id| datalib_uri::library::source_data_uuid(id) == uuid)
    }

    /// The `[[groups]]` entry whose node is `uuid`.
    pub fn group_of_node(&self, uuid: &str) -> Option<&str> {
        self.order
            .iter()
            .map(String::as_str)
            .find(|id| datalib_uri::library::group_uuid(id) == uuid)
    }

    /// The `[[steps]]` entry whose node is `uuid`.
    pub fn step_of_node(&self, uuid: &str) -> Option<&str> {
        self.steps
            .iter()
            .map(String::as_str)
            .find(|id| datalib_uri::library::step_uuid(id) == uuid)
    }

    /// Every applet the config runs, in its order.
    pub fn applet_ids(&self) -> impl Iterator<Item = &str> {
        self.applets.iter().map(String::as_str)
    }

    pub fn resolve(&self, row: &mut SearchRow) {
        let mut source = self.identity(&row.source_id);
        // A source the config no longer names still has its provider
        // tag, and the tag names its own mark.
        if source.icon.is_none() && !row.provider.is_empty() {
            source.icon = Some(row.provider.clone());
            source.detail = Some(row.source.clone());
        }
        row.source_ref = Some(source.clone());
        row.author_ref = author_identity(&row.author, row.author_handle.as_deref());
        row.contact_ref = contact_identity(
            row.contact.as_deref(),
            row.email.as_deref(),
            row.phone.as_deref(),
            &row.contact_handles,
            row.contact_page.as_deref(),
        );
        let own = row
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(|name| match row.is_document {
                true => document_identity(&row.uuid, Some(name), &source),
                false => node_identity(
                    &AboveNode {
                        uuid: row.uuid.clone(),
                        name: Some(name.to_string()),
                        kind: row.kind.clone(),
                        search_key: None,
                    },
                    &source,
                ),
            });
        row.name_ref = name_identities(row.contact_ref.as_ref(), &row.subject_people, own);
        // The document a row is inside is its In cell's last chip, which
        // opens it as a document does.
        row.above_ref = row
            .above
            .iter()
            .map(
                |node| match row.document_uuid.as_deref() == Some(node.uuid.as_str()) {
                    true => document_identity(&node.uuid, node.name.as_deref(), &source),
                    false => node_identity(node, &source),
                },
            )
            .collect();
        row.author_term = row
            .author_handle
            .clone()
            .or_else(|| Some(row.author.clone()))
            .filter(|t| !t.is_empty());
    }

    /// The source as the grid shows it: the name the config gives the
    /// group, or its id when the config does not name it, led by its
    /// type's mark with the type's label on hover.
    pub fn identity(&self, source_id: &str) -> Identity {
        let group = self.groups.get(source_id);
        let r#type = group.and_then(|g| {
            g.r#type
                .as_deref()
                .map(|t| source_catalog::source_type(t, &g.ingest_params))
        });
        Identity {
            id: source_id.to_string(),
            label: group
                .and_then(|g| g.name.clone())
                .unwrap_or_else(|| source_id.to_string()),
            icon: r#type.as_ref().and_then(|t| t.icon.clone()),
            detail: r#type.map(|t| t.label),
            // A group the config declares is a chip the viewer can
            // resolve and open; an id it does not know is only a name.
            entity: group.map(|_| datalib_uri::library::group_name(source_id)),
            group: group.map(|_| source_id.to_string()),
            step: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::datalib_nodes::DatalibNodeColumn;

    /// A document's chip is its title, led by its source's mark, and
    /// named by its `datalib:node` URI; with no title it says so rather
    /// than showing its uuid.
    #[test]
    fn a_documents_chip_is_its_title_named_by_its_uri() {
        let slack = Identity {
            id: "slack".into(),
            label: "Work Slack".into(),
            icon: Some("slack".into()),
            ..Identity::default()
        };
        let doc = "6c8f2f43-1d3c-4a5e-9b5e-0d3f6a1b2c3d";
        let titled = document_identity(doc, Some(" #bridge "), &slack);
        assert_eq!(titled.id, doc);
        assert_eq!(titled.label, "#bridge");
        assert_eq!(titled.icon.as_deref(), Some("slack"));
        assert_eq!(titled.detail.as_deref(), Some("Work Slack"));
        assert_eq!(
            titled.entity.as_deref(),
            Some("datalib:node/6c8f2f43-1d3c-4a5e-9b5e-0d3f6a1b2c3d")
        );
        for title in [None, Some(""), Some("  ")] {
            assert_eq!(
                document_identity(doc, title, &slack).label,
                UNTITLED_DOCUMENT
            );
        }
    }

    /// A contact's cell is a chip by its address, else its number, else
    /// any handle the contact has, else its page; plain text where it has
    /// none, and any other row has none.
    #[test]
    fn a_contacts_cell_is_its_address_else_its_number_else_any_handle() {
        let id = |c, e, p, h: &[&str]| {
            let h: Vec<String> = h.iter().map(|s| s.to_string()).collect();
            contact_identity(c, e, p, &h, None).map(|i| (i.id, i.label))
        };
        let riker = Some("Will Riker");
        assert_eq!(
            id(
                riker,
                Some("riker@enterprise.org"),
                Some("+1 202 555 0101"),
                &["linkedin:wriker"]
            ),
            Some(("mailto:riker@enterprise.org".into(), "Will Riker".into()))
        );
        assert_eq!(
            id(riker, None, Some("+1 202 555 0101"), &[]),
            Some(("tel:+12025550101".into(), "Will Riker".into()))
        );
        assert_eq!(
            id(riker, None, None, &["linkedin:wriker"]),
            Some((
                "https://www.linkedin.com/in/wriker".into(),
                "Will Riker".into()
            ))
        );
        assert_eq!(
            id(Some("Bridge crew"), None, Some("(202) 555-0101"), &[]),
            Some(("Bridge crew".into(), "Bridge crew".into()))
        );
        assert_eq!(id(None, Some("riker@enterprise.org"), None, &[]), None);
        let kalita = contact_identity(
            Some("Kalita"),
            None,
            Some("(202) 555-0147"),
            &[],
            Some("c-1"),
        );
        assert_eq!(kalita.unwrap().id, "datalib:contact_page/c-1");
    }

    /// A conversation named by its people shows a chip for each, by
    /// handle where they have one, by name where not; a named row shows
    /// its own chip; a contact's own row, the contact.
    #[test]
    fn a_name_is_its_contact_else_its_people_else_its_own() {
        let ids = |v: Vec<Identity>| v.into_iter().map(|i| (i.id, i.label)).collect::<Vec<_>>();
        let person = |value: &str, name: Option<&str>, items| SubjectPerson {
            value: value.into(),
            name: name.map(str::to_string),
            items,
        };
        let people = [
            person("linkedin:jlpicard", Some("Jean-Luc Picard"), 2),
            person("linkedin:wriker", None, 1),
            person("Q", None, 0),
        ];
        let source = Sources::read(Path::new("/nonexistent")).identity("slack");
        let bridge = node_identity(
            &AboveNode {
                uuid: "c-1".into(),
                name: Some("bridge".into()),
                kind: "Slack Channel".into(),
                search_key: Some("channel".into()),
            },
            &source,
        );
        assert_eq!(
            ids(name_identities(None, &people, Some(bridge.clone()))),
            [
                (
                    "https://www.linkedin.com/in/jlpicard".into(),
                    "Jean-Luc Picard".into()
                ),
                ("https://www.linkedin.com/in/wriker".into(), "wriker".into()),
                ("Q".into(), "Q".into()),
            ]
        );
        assert_eq!(
            ids(name_identities(None, &[], Some(bridge.clone()))),
            [("c-1".into(), "bridge".into())]
        );
        assert!(name_identities(None, &[], None).is_empty());
        let riker = contact_identity(
            Some("Will Riker"),
            None,
            None,
            &["linkedin:wriker".into()],
            None,
        );
        assert_eq!(
            ids(name_identities(riker.as_ref(), &people, Some(bridge))),
            [(
                "https://www.linkedin.com/in/wriker".into(),
                "Will Riker".into()
            )]
        );
    }

    fn values_of(keys: &[SearchKeySpec], key: &str) -> KeyValues {
        keys.iter()
            .find(|k| k.key == key)
            .unwrap_or_else(|| panic!("no `{key}:` in {keys:?}"))
            .values
            .clone()
    }

    /// Every key the grid's search reads is offered, each saying what its
    /// values are, so the bar can draw a source as its chip.
    #[test]
    fn the_grid_offers_every_key_it_reads() {
        let keys = grid_keys();
        assert_eq!(values_of(&keys, "source"), KeyValues::Source);
        assert_eq!(values_of(&keys, "channel"), KeyValues::Text);
        assert_eq!(values_of(&keys, "before"), KeyValues::Stamp);
        assert_eq!(
            values_of(&keys, "is"),
            KeyValues::Words {
                words: vec!["document"]
            }
        );
        assert_eq!(
            values_of(&keys, "semantic"),
            KeyValues::Words {
                words: vec!["off", "on"]
            }
        );
        assert_eq!(values_of(&keys, "from"), KeyValues::Person);
        assert_eq!(values_of(&keys, "label"), KeyValues::Text);
        let from = keys.iter().find(|k| k.key == "from").unwrap();
        assert_eq!(from.aliases, ["author"]);
        for k in &keys {
            let value = match &k.values {
                KeyValues::Words { words } => words[0],
                KeyValues::Stamp => "2026-11-01",
                KeyValues::Box => "-122.52,37.70,-122.35,37.83",
                KeyValues::Node => "00000000-0000-4000-8000-000000000001",
                _ => "x",
            };
            let q = format!("{}:{value}", k.key);
            let refused = datalib_unified_grid_and_search_index::query::parse_query(&q).refusal();
            assert_eq!(refused, None, "`{q}` is offered but refused");
        }
    }

    #[test]
    fn a_key_takes_its_values_from_its_words_or_its_column() {
        assert!(matches!(
            value_source::<DatalibNode>("is"),
            ValueSource::Words(w) if w == ["document"]
        ));
        assert!(matches!(
            value_source::<DatalibNode>("kind"),
            ValueSource::Column(DatalibNodeColumn::Kind)
        ));
        assert!(matches!(
            value_source::<DatalibNode>("project"),
            ValueSource::Nothing
        ));
        assert!(matches!(
            value_source::<DatalibNode>("before"),
            ValueSource::Nothing
        ));
        assert!(matches!(
            value_source::<DatalibNode>("nope"),
            ValueSource::Nothing
        ));
        let held: Vec<String> = words_holding(&["error", "warning", "info"], "R")
            .into_iter()
            .map(|v| v.value)
            .collect();
        assert_eq!(held, ["error", "warning"]);
    }

    /// The search bar is the grid's one filter: every column a person
    /// might narrow by names its key, and a row field the grid can read
    /// the term's value from. A contact card's name, email and phone have
    /// no key: `with:` finds a card.
    #[test]
    fn every_column_but_score_contents_picture_and_a_cards_says_how_to_search_it() {
        // A row as the applet sends it, with what it resolves filled in.
        let mut row = SearchRow {
            author: "Worf".into(),
            ..SearchRow::default()
        };
        Sources::read(Path::new("/nonexistent")).resolve(&mut row);
        let row = serde_json::to_value(row).unwrap();
        for c in columns() {
            match (&c.search, c.field.as_str()) {
                (None, "score" | "snippet" | "image" | "contact_ref" | "email" | "phone") => {}
                (None, field) => panic!("{field} has no search key"),
                (Some(s), field) => assert!(
                    row.get(&s.field).is_some(),
                    "{field} searches by {}, which a row does not carry",
                    s.field
                ),
            }
        }
    }

    fn row(provider: &str, source: &str, source_id: &str) -> SearchRow {
        SearchRow {
            provider: provider.into(),
            source: source.into(),
            source_id: source_id.into(),
            ..Default::default()
        }
    }

    /// The specs name `SearchRow` fields as strings, and the viewer
    /// draws whatever key that string finds — a spec for a field that
    /// was renamed away draws an empty column and nothing complains.
    /// So: every spec names a key the row serializes, holding a value
    /// its type can draw; and every key without a spec is one this
    /// list says is not a column, so a new field has to be placed.
    #[test]
    fn every_column_names_a_wire_field_of_the_type_it_declares() {
        let mut row = SearchRow {
            uuid: "u".into(),
            document_uuid: Some("m".into()),
            message_index: Some(0),
            snippet: "s".into(),
            sender: "who".into(),
            created_at: Some("2026-06-02T13:00:00-07:00".into()),
            modified_at: Some("2026-06-03T09:30:00-07:00".into()),
            touched_at: Some("2026-06-03T09:30:00-07:00".into()),
            is_document: true,
            name: Some("n".into()),
            above: vec![AboveNode {
                uuid: "c-1".into(),
                name: Some("bridge".into()),
                kind: "Slack Channel".into(),
                search_key: Some("channel".into()),
            }],
            above_uuid: Some("c-1".into()),
            above_ref: Vec::new(),
            source: "Slack".into(),
            provider: "slack".into(),
            source_ref: None,
            source_id: "slack".into(),
            kind: "k".into(),
            author: "who".into(),
            author_handle: None,
            author_ref: None,
            contact: Some("Will Riker".into()),
            email: Some("riker@enterprise.org".into()),
            phone: Some("+1 202 555 0101".into()),
            contact_handles: Vec::new(),
            contact_page: None,
            contact_ref: None,
            subject_people: Vec::new(),
            name_ref: Vec::new(),
            author_term: None,
            source_url: "https://x".into(),
            upstream_id: "1".into(),
            upstream_entity_kind: "message".into(),
            size_bytes: Some(1),
            item_count: Some(1),
            diff_status: Some("modified".into()),
            diff_changed_columns: Some("text".into()),
            image: Some("datalib:photo/p-1".into()),
            severity: Some("error".into()),
            code: Some("render_failed".into()),
            step_id: Some("slack/render_markdown".into()),
            muted: Some("yes".into()),
            muted_chip: vec![datalib_columns::Chip {
                kind: datalib_columns::ChipKind::Metric,
                text: "MUTED".into(),
                title: "Muted by you".into(),
            }],
            score: Some(0.5),
            link: Some("datalib:node/m-1".into()),
        };
        Sources::read(Path::new("/nonexistent")).resolve(&mut row);
        let wire = serde_json::to_value(&row).unwrap();
        let wire = wire.as_object().unwrap();

        // Row identity, joins and facets the grid reads without a
        // column of their own.
        const NOT_A_COLUMN: &[&str] = &[
            "uuid",
            "document_uuid",
            "name",
            "above",
            "above_uuid",
            "message_index",
            "sender",
            "author",
            "author_handle",
            "contact",
            "author_term",
            "source",
            "provider",
            "source_id",
            "source_url",
            "upstream_id",
            "upstream_entity_kind",
            "is_document",
            "link",
            "muted",
        ];
        let specs = columns();
        for spec in &specs {
            let value = wire
                .get(&spec.field)
                .unwrap_or_else(|| panic!("column `{}` names no SearchRow field", spec.field));
            let fits = match spec.r#type {
                ColumnType::Text => value.is_string(),
                ColumnType::Image => value.as_str().is_some_and(|s| s.starts_with("datalib:")),
                ColumnType::Count | ColumnType::Bytes => value.is_i64(),
                ColumnType::Number => value.is_number(),
                ColumnType::Datetime | ColumnType::Timestamp => value
                    .as_str()
                    .is_some_and(|s| datalib_time::validate_iso_offset(s).is_ok()),
                ColumnType::Identity => value.get("id").is_some() && value.get("label").is_some(),
                ColumnType::Identities => value.as_array().is_some_and(|all| {
                    all.iter()
                        .all(|v| v.get("id").is_some() && v.get("label").is_some())
                }),
                ColumnType::Chips => value.as_array().is_some_and(|all| {
                    all.iter()
                        .all(|v| v.get("kind").is_some() && v.get("text").is_some())
                }),
                other => panic!("column `{}`: no rule for {other:?} here yet", spec.field),
            };
            assert!(
                fits,
                "column `{}` is {:?} but the row holds {value}",
                spec.field, spec.r#type
            );
        }
        for key in wire.keys() {
            assert!(
                specs.iter().any(|s| s.field == *key) || NOT_A_COLUMN.contains(&key.as_str()),
                "SearchRow.{key} has no column and is not listed as not-a-column"
            );
        }
        for key in NOT_A_COLUMN {
            assert!(
                wire.contains_key(*key),
                "NOT_A_COLUMN names `{key}`, which is gone"
            );
            assert!(
                !specs.iter().any(|s| s.field == *key),
                "`{key}` is both a column and not one"
            );
        }
    }

    #[test]
    fn the_configured_source_names_the_source_and_leads_with_its_mark() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.toml"),
            r#"
[[groups]]
id = "work-mail"
name = "Work mail"
type = "email"

[[steps]]
id = "work-mail/ingest"
command = "datalib-step run ingest email"
[steps.params.gmail]
account = "x"
"#,
        )
        .unwrap();
        let sources = Sources::read(tmp.path());
        let mut r = row("email", "Mail", "work-mail");
        sources.resolve(&mut r);
        let s = r.source_ref.unwrap();
        assert_eq!(
            (
                s.id.as_str(),
                s.label.as_str(),
                s.icon.as_deref(),
                s.detail.as_deref()
            ),
            ("work-mail", "Work mail", Some("gmail"), Some("Gmail"))
        );
    }

    #[test]
    fn an_unconfigured_source_falls_back_to_the_id_and_the_provider_mark() {
        let sources = Sources::read(Path::new("/nonexistent"));
        let mut r = row("slack", "Slack", "old-slack");
        sources.resolve(&mut r);
        let s = r.source_ref.unwrap();
        assert_eq!(
            (s.label.as_str(), s.icon.as_deref(), s.detail.as_deref()),
            ("old-slack", Some("slack"), Some("Slack"))
        );
    }
}
