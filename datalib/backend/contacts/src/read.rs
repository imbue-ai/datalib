//! What the search reads of the contacts store without being its writer:
//! a detached read of `main`'s head (`doltlite_raw::open_reader`), so it
//! takes no lock the `datalib_contacts` applet needs. It answers a
//! `contact:` value with the handles it reaches, the people suggestions
//! with the contacts whose name holds what was typed, and the contacts
//! list's counts and its *Not in contacts* tab with who is filed. The
//! Annotations app reads it too, to follow a merge.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_decision::settled_sql;
use datalib_etl::doltlite_raw;

use crate::{search_in, store_path, ContactSummary};
use datalib_sql::sql;

pub struct ContactsReader {
    reader: doltlite_raw::Reader,
}

/// Who the contacts app has filed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Filing {
    /// Each contact not merged away, by id, with every handle it reaches
    /// as [`ContactsReader::handles`] reads them: what `from:contact:`
    /// finds.
    pub reach: BTreeMap<String, BTreeSet<String>>,
    /// Every handle on a contact, suggestions left out.
    pub held: BTreeSet<String>,
}

impl ContactsReader {
    /// `None` when the root has no contacts store, or nothing committed
    /// in one yet.
    pub async fn open(data_root: &Path) -> Result<Option<Self>> {
        let path = store_path(data_root);
        if !path.is_file() {
            return Ok(None);
        }
        let Some(reader) = doltlite_raw::open_reader(&path, None).await? else {
            return Ok(None);
        };
        // The applet that writes it brings it to this build's shape when
        // it opens it; until then it is refused, not read around.
        let want = doltlite_raw::curated_shape(crate::schema::DDL, crate::LADDER);
        if let Err(e) = datalib_store_meta::require(
            &path,
            None,
            datalib_store_meta::read(reader.pool()).await?.as_ref(),
            &want,
        ) {
            reader.close().await;
            return Err(e);
        }
        Ok(Some(Self { reader }))
    }

    pub async fn close(self) {
        self.reader.close().await;
    }

    /// Every contact that is one person with `contact_id`: itself, the
    /// contact it was merged into and any merged into it, followed to the
    /// end, each once. `None` for a contact the store does not have.
    pub async fn same_person(&self, contact_id: &str) -> Result<Option<BTreeSet<String>>> {
        let pool = self.reader.pool();
        let known: Option<String> = sql!(
            "contacts_app.read.contact_exists",
            "SELECT contact_id FROM contacts WHERE contact_id = ?"
        )
        .query_scalar()
        .bind(contact_id)
        .fetch_optional(pool)
        .await
        .context("read a contact")?;
        if known.is_none() {
            return Ok(None);
        }
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::from([contact_id.to_string()]);
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let next: Vec<String> = sql!("contacts_app.read.list_related_contacts", "SELECT merged_into FROM contacts WHERE contact_id = ?1 AND merged_into IS NOT NULL \
                 UNION SELECT contact_id FROM contacts WHERE merged_into = ?1").query_scalar()
            .bind(&id)
            .fetch_all(pool)
            .await
            .context("read who a contact reaches")?;
            queue.extend(next);
        }
        Ok(Some(seen))
    }

    /// Every handle `contact_id` reaches: its own, and those of every
    /// contact that is one person with it ([`Self::same_person`]). Stopped
    /// handles count: they still name the person in what they sent. One
    /// an agent suggested and nobody said Yes to does not.
    /// `None` for a contact the store does not have.
    pub async fn handles(&self, contact_id: &str) -> Result<Option<BTreeSet<String>>> {
        let Some(ids) = self.same_person(contact_id).await? else {
            return Ok(None);
        };
        let mut handles: BTreeSet<String> = BTreeSet::new();
        for id in ids {
            let own: Vec<String> = sql!(
                "contacts_app.read.list_handles_of_contact",
                concat!(
                    "SELECT handle FROM handles INDEXED BY handles_by_contact \
                      WHERE contact_id = ? AND ",
                    settled_sql!()
                )
            )
            .query_scalar()
            .bind(&id)
            .fetch_all(self.reader.pool())
            .await
            .context("read a contact's handles")?;
            handles.extend(own);
        }
        Ok(Some(handles))
    }

    /// Every handle the contacts marked as me reach, as [`Self::handles`]
    /// reads each.
    pub async fn me_handles(&self) -> Result<BTreeSet<String>> {
        let pool = self.reader.pool();
        let marked: Vec<String> =
            sql!("contacts_app.read.list_me_ids", "SELECT contact_id FROM me")
                .query_scalar()
                .fetch_all(pool)
                .await
                .context("read the contacts that are me")?;
        let mut out = BTreeSet::new();
        for id in marked {
            out.extend(self.handles(&id).await?.unwrap_or_default());
        }
        Ok(out)
    }

    /// Every contact and the handles each reaches, every handle on one,
    /// and the senders marked not real.
    pub async fn filing(&self) -> Result<Filing> {
        let pool = self.reader.pool();
        let ids: Vec<String> = sql!(
            "contacts_app.read.list_unmerged_contact_ids",
            "SELECT contact_id FROM contacts WHERE merged_into IS NULL ORDER BY contact_id"
        )
        .query_scalar()
        .fetch_all(pool)
        .await
        .context("list the contacts")?;
        let mut reach = BTreeMap::new();
        for id in ids {
            let handles = self.handles(&id).await?.unwrap_or_default();
            reach.insert(id, handles);
        }
        let held: Vec<String> = sql!(
            "contacts_app.read.list_held_handles",
            concat!("SELECT DISTINCT handle FROM handles WHERE ", settled_sql!())
        )
        .query_scalar()
        .fetch_all(pool)
        .await
        .context("list the handles on contacts")?;
        Ok(Filing {
            reach,
            held: held.into_iter().collect(),
        })
    }

    /// Every handle on a contact, by the name of the contact it is on, the
    /// first by name where it is on several. Suggestions are left out.
    pub async fn names(&self) -> Result<BTreeMap<String, String>> {
        let filing = self.filing().await?;
        let mut names: BTreeMap<String, String> = BTreeMap::new();
        for (id, handles) in filing.reach {
            let Some(contact) = self.contact(&id).await? else {
                continue;
            };
            for handle in handles {
                let first = |a: &String| a.to_lowercase() <= contact.name.to_lowercase();
                if !names.get(&handle).is_some_and(first) {
                    names.insert(handle, contact.name.clone());
                }
            }
        }
        Ok(names)
    }

    /// The contact `contact_id` is now: itself, or the one it was merged
    /// into, followed to the end; `None` for a contact the store does not
    /// have. A link that named a contact before a merge still reaches the
    /// person.
    pub async fn contact(&self, contact_id: &str) -> Result<Option<ContactSummary>> {
        let pool = self.reader.pool();
        let mut seen = BTreeSet::new();
        let mut id = contact_id.to_string();
        while seen.insert(id.clone()) {
            let row: Option<(String, Option<String>)> = sql!(
                "contacts_app.read.read_contact_name",
                "SELECT name, merged_into FROM contacts WHERE contact_id = ?"
            )
            .query_as()
            .bind(&id)
            .fetch_optional(pool)
            .await
            .context("read a contact")?;
            match row {
                None => return Ok(None),
                Some((_, Some(into))) => id = into,
                Some((name, None)) => {
                    return Ok(Some(ContactSummary {
                        contact_id: id,
                        name,
                    }))
                }
            }
        }
        anyhow::bail!("the contacts merged into {contact_id} go round in a circle")
    }

    /// Contacts whose name contains `q`, as the store's own search.
    pub async fn search(&self, q: &str, limit: u32) -> Result<Vec<ContactSummary>> {
        search_in(self.reader.pool(), q, limit).await
    }

    /// The commit this read is of: what a search over its answers is
    /// cached under.
    pub fn commit(&self) -> &str {
        self.reader.pin().commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use datalib_handle::Handle;

    use datalib_sql::test_sql;
    fn email(s: &str) -> Handle {
        Handle::email(s).unwrap()
    }

    /// Who is filed: each contact not merged away with the handles it
    /// reaches, and every handle on one.
    #[tokio::test]
    async fn the_filing_names_each_contact_and_every_handle_on_one() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(&store_path(tmp.path())).await.unwrap();
        let riker = store
            .create("Will Riker", &[email("riker@enterprise.org")])
            .await
            .unwrap();
        let old = store
            .create("W. Riker", &[email("wtr@old.org")])
            .await
            .unwrap();
        store.merge(&old, &riker).await.unwrap();
        store.close().await;

        let reader = ContactsReader::open(tmp.path()).await.unwrap().unwrap();
        let filing = reader.filing().await.unwrap();
        reader.close().await;
        let both: BTreeSet<String> = ["email:riker@enterprise.org", "email:wtr@old.org"]
            .map(String::from)
            .into();
        assert_eq!(
            filing,
            Filing {
                reach: BTreeMap::from([(riker, both.clone())]),
                held: both,
            }
        );
    }

    /// A handle goes by the name of the contact it is on now, through a
    /// merge.
    #[tokio::test]
    async fn a_handle_is_named_by_its_contact() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(&store_path(tmp.path())).await.unwrap();
        let riker = store
            .create("Will Riker", &[email("riker@enterprise.org")])
            .await
            .unwrap();
        let old = store
            .create("W. Riker", &[email("wtr@old.org")])
            .await
            .unwrap();
        store.merge(&old, &riker).await.unwrap();
        store.rename(&riker, "Number One").await.unwrap();
        store.close().await;

        let reader = ContactsReader::open(tmp.path()).await.unwrap().unwrap();
        let names = reader.names().await.unwrap();
        reader.close().await;
        assert_eq!(
            names,
            ["email:riker@enterprise.org", "email:wtr@old.org"]
                .map(|h| (h.to_string(), "Number One".to_string()))
                .into()
        );
    }

    /// A merged-away contact reads as its survivor, and its survivor's
    /// handles as both of them; a contact the store lacks reads as `None`.
    #[tokio::test]
    async fn a_contact_reaches_its_survivor() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(&store_path(tmp.path())).await.unwrap();
        let riker = store
            .create("Will Riker", &[email("riker@enterprise.org")])
            .await
            .unwrap();
        let old = store
            .create("W. Riker", &[email("wtr@old.org")])
            .await
            .unwrap();
        test_sql!("UPDATE contacts SET merged_into = ? WHERE contact_id = ?")
            .query()
            .bind(&riker)
            .bind(&old)
            .execute(&store.pool)
            .await
            .unwrap();
        doltlite_raw::commit_run(&store.pool, "merge")
            .await
            .unwrap();
        store.close().await;

        let r = ContactsReader::open(tmp.path()).await.unwrap().unwrap();
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let both = set(&["email:riker@enterprise.org", "email:wtr@old.org"]);
        assert_eq!(
            r.handles(&old).await.unwrap(),
            Some(both.clone()),
            "a merged-away contact and its survivor are one person"
        );
        assert_eq!(r.handles(&riker).await.unwrap(), Some(both));
        assert_eq!(r.handles("no-such-contact").await.unwrap(), None);
        let survivor = Some(ContactSummary {
            contact_id: riker.clone(),
            name: "Will Riker".into(),
        });
        assert_eq!(
            r.contact(&old).await.unwrap(),
            survivor,
            "a link from before the merge"
        );
        assert_eq!(r.contact(&riker).await.unwrap(), survivor);
        assert_eq!(r.contact("no-such-contact").await.unwrap(), None);
        let found: Vec<String> = r
            .search("riker", 10)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(found, ["Will Riker"]);
        r.close().await;
    }

    /// `me` reaches every handle of each contact marked as me, a merged
    /// one's included; a store an older build wrote is refused.
    #[tokio::test]
    async fn me_is_every_handle_of_the_contacts_marked_as_me() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(&store_path(tmp.path())).await.unwrap();
        let picard = store.create("Picard", &[email("jlp@e.org")]).await.unwrap();
        let old = store
            .create("J. Picard", &[email("old@e.org")])
            .await
            .unwrap();
        let other = store
            .create("Locutus", &[email("borg@e.org")])
            .await
            .unwrap();
        store.set_me(&picard, true).await.unwrap();
        store.set_me(&other, true).await.unwrap();
        store.set_me(&other, false).await.unwrap();
        store.merge(&old, &picard).await.unwrap();
        store.close().await;

        let r = ContactsReader::open(tmp.path()).await.unwrap().unwrap();
        let want: BTreeSet<String> = ["email:jlp@e.org", "email:old@e.org"]
            .map(String::from)
            .into();
        assert_eq!(r.me_handles().await.unwrap(), want);
        r.close().await;

        // A store an older build wrote is refused until the applet opens
        // it, not read as marking no one.
        let store = Store::open(&store_path(tmp.path())).await.unwrap();
        test_sql!("UPDATE _datalib_meta SET value = 'older' WHERE key = 'schema_hash'")
            .query()
            .execute(&store.pool)
            .await
            .unwrap();
        doltlite_raw::commit_run(&store.pool, "an older build's store")
            .await
            .unwrap();
        store.close().await;
        let e = ContactsReader::open(tmp.path())
            .await
            .err()
            .expect("refused");
        assert!(datalib_store_meta::other_shape(&e).is_some(), "{e:#}");
    }

    #[tokio::test]
    async fn a_root_without_a_contacts_store_has_no_reader() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(ContactsReader::open(tmp.path()).await.unwrap().is_none());
    }
}
