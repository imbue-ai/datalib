//! What a document's nodes add up to, for the row of the document itself:
//! when it began and ended, how much is in it, who took part and how it
//! starts. Asked of the store in one go for many documents, so a chat's row
//! never needs its messages built.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use datalib_handle::{Handle, HandleKind};
use datalib_schema::row_people::{decode_people, PersonRole};
use datalib_sql::{sql, Sql};

use super::{blocking, IndexedMarkdownStore};
use crate::node_parts::NodeParts;

/// A document's messages are the nodes in it, however deep, that count as
/// one (`item_count`): not a tool call or a note that someone joined, and
/// not a reaction, whose count is of those who reacted and which has no
/// piece of the page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentSum {
    /// The earliest stamp of a message or of a node right under it, as its
    /// source wrote it.
    pub first: Option<String>,
    /// The latest of any node in it: a reaction is a change to a chat.
    pub last: Option<String>,
    pub item_count: i64,
    /// Everyone who wrote a message, was addressed or named in one, or
    /// reacted to one: by handle, else by the name shown.
    pub participants: BTreeSet<String>,
    /// What its first messages say, enough for a preview.
    pub words: String,
}

/// Stamps are compared in UTC, and handed on as they were written.
const ENDS: Sql = sql!(
    "etl.render.sums.read_ends",
    "SELECT document_uuid, min(CASE WHEN told THEN stamp END), max(stamp), \
            coalesce(sum(CASE WHEN told THEN item_count END), 0) \
       FROM (SELECT n.document_uuid, n.item_count, \
                    n.created_at_utc || ' ' || n.created_at AS stamp, \
                    n.parent_uuid = n.document_uuid OR n.item_count IS NOT NULL AND EXISTS \
                      (SELECT 1 FROM sections s INDEXED BY sections_by_node \
                        WHERE s.uuid = n.uuid AND s.document_uuid = n.document_uuid) AS told \
               FROM datalib_nodes n INDEXED BY nodes_by_document \
              WHERE n.document_uuid IN (SELECT value FROM json_each(?)) AND n.is_document = 0 \
                AND n.uuid NOT IN (SELECT uuid FROM problem_nodes)) \
      GROUP BY document_uuid"
);
/// A name is looked up only where there is no handle to go by.
const PEOPLE: Sql = sql!(
    "etl.render.sums.read_people",
    "SELECT DISTINCT n.document_uuid, n.author_handle, \
            CASE WHEN n.author_handle IS NULL AND n.author IS NOT NULL THEN \
              (SELECT n.author FROM sections s INDEXED BY sections_by_node \
                WHERE s.document_uuid = n.document_uuid AND s.uuid = n.uuid AND s.author_named) \
            END, n.people \
       FROM datalib_nodes n INDEXED BY nodes_by_document \
      WHERE n.document_uuid IN (SELECT value FROM json_each(?)) \
        AND n.is_document = 0 AND n.item_count IS NOT NULL \
        AND (n.parent_uuid = n.document_uuid OR EXISTS \
              (SELECT 1 FROM sections s INDEXED BY sections_by_node \
                WHERE s.uuid = n.uuid AND s.document_uuid = n.document_uuid))"
);
/// As many messages as could fill a preview a letter at a time. A version
/// of a conversation the account left is not how it starts. An aside is no
/// message, and is passed over here so that its node is never looked up: an
/// agent's session is mostly those.
const FIRST_WORDS: Sql = sql!(
    "etl.render.sums.read_first_words",
    "SELECT d.value, (SELECT group_concat(preview, ' ') FROM \
       (SELECT n.preview FROM sections s INDEXED BY sqlite_autoindex_sections_1 \
          JOIN datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 ON n.uuid = s.uuid \
         WHERE s.document_uuid = d.value AND n.is_document = 0 \
           AND NOT s.aside \
           AND n.item_count IS NOT NULL AND s.branch IS NULL AND n.preview <> '' \
         ORDER BY s.order_key LIMIT 121)) \
       FROM json_each(?) d"
);

impl IndexedMarkdownStore {
    /// What each of `documents` adds up to; one that holds nothing yet, to
    /// nothing.
    pub async fn sums_of(&self, documents: &[&str]) -> Result<BTreeMap<String, DocumentSum>> {
        type Ends = (String, Option<String>, Option<String>, i64);
        type Person = (String, Option<String>, Option<String>, Option<String>);
        let set = serde_json::to_string(documents)?;
        let mut guard = self.write_lock.acquire().await?;
        let conn = &mut **guard.conn();
        let mut out: BTreeMap<String, DocumentSum> = documents
            .iter()
            .map(|d| (d.to_string(), DocumentSum::default()))
            .collect();
        let ends: Vec<Ends> = ENDS
            .query_as()
            .bind(&set)
            .fetch_all(&mut *conn)
            .await
            .context("read when documents begin and end")?;
        let written = |s: Option<String>| Some(s?.split_once(' ')?.1.to_string());
        for (document, first, last, item_count) in ends {
            let sum = out.entry(document).or_default();
            sum.first = written(first);
            sum.last = written(last);
            sum.item_count = item_count;
        }

        let people: Vec<Person> = PEOPLE
            .query_as()
            .bind(&set)
            .fetch_all(&mut *conn)
            .await
            .context("read who took part in documents")?;
        for (document, author_handle, author, others) in people {
            let sum = out.entry(document).or_default();
            sum.participants
                .extend(person(author_handle, author.as_deref()));
            let others = others.as_deref().map_or(Ok(Vec::new()), decode_people);
            let others = others.map_err(anyhow::Error::msg)?;
            let took_part = others.into_iter().filter(|p| took_part(p.role));
            sum.participants
                .extend(took_part.filter_map(|p| person(p.handle, p.name.as_deref())));
        }

        let words: Vec<(String, Option<String>)> = FIRST_WORDS
            .query_as()
            .bind(&set)
            .fetch_all(conn)
            .await
            .context("read how documents start")?;
        for (document, words) in words {
            out.entry(document).or_default().words = words.unwrap_or_default();
        }
        Ok(out)
    }

    /// What `document` adds up to once `said` is put in it: for a test or
    /// a sample, whose nodes no source organized.
    pub fn sum_with(&self, document: &str, said: &[NodeParts]) -> Result<DocumentSum> {
        let said = said.iter().cloned().map(NodeParts::checked);
        self.put_parts(1, &said.collect::<Result<Vec<_>>>()?, &[])?;
        let mut sums = blocking(self.sums_of(&[document]))?;
        Ok(sums.remove(document).unwrap_or_default())
    }
}

fn took_part(role: PersonRole) -> bool {
    use PersonRole::*;
    matches!(role, To | Cc | Bcc | Mentioned | Reacted)
}

/// `me:self` is in every conversation the account wrote in, so it tells
/// none apart; a handle the source has for the account does.
fn person(handle: Option<String>, name: Option<&str>) -> Option<String> {
    let is_me = |h: &String| Handle::parse(h).is_some_and(|h| h.kind() == HandleKind::Me);
    match handle {
        Some(handle) => (!is_me(&handle)).then_some(handle),
        None => Some(name?.trim().to_string()).filter(|n| !n.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use datalib_schema::datalib_nodes::DatalibNode;
    use datalib_schema::kinds::Kind;
    use datalib_schema::providers::Provider;

    use super::*;
    use crate::blocks::Block;
    use crate::order_key::OrderKey;
    use crate::section::Section;

    fn node(uuid: &str, under: &str, hour: usize, says: bool) -> NodeParts {
        let row = DatalibNode::builder()
            .uuid(uuid)
            .provider(Provider::Test)
            .kind(Kind::new("Task"))
            .source_label("Test")
            .document_uuid(Some("duties".to_string()))
            .parent_uuid(Some(under.to_string()))
            .created_at(Some(format!("2364-04-13T{hour:02}:00:00+00:00")))
            .words(uuid)
            .item_count(Some(5 - 4 * i64::from(says)));
        let piece = Section::says(Some(uuid), vec![Block::Plain(uuid.to_string())]);
        NodeParts {
            section: says.then(|| piece.at(OrderKey::position(hour))),
            ..NodeParts::of(DatalibNode {
                source_id: Some("tng".to_string()),
                ..row.build().unwrap()
            })
        }
    }

    /// A task is in its section and a comment in its task, and each is one
    /// of the things in the document; five who reacted to one are not.
    #[test]
    fn what_is_deep_in_a_document_counts_and_a_reaction_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let store = IndexedMarkdownStore::open(dir.path(), Provider::Test).unwrap();
        let said = [
            node("swab decks", "a section", 9, true),
            node("aye", "swab decks", 10, true),
            node("reacted", "aye", 8, false),
        ];
        let sum = store.sum_with("duties", &said).unwrap();
        assert_eq!(sum.item_count, 2);
        assert_eq!(sum.first.as_deref(), Some("2364-04-13T09:00:00+00:00"));
        assert_eq!(sum.words, "swab decks aye");
    }
}
