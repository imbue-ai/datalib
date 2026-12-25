//! A source of contacts as nodes: a document for each card and each group,
//! and a place for each address book and category.

use std::collections::BTreeSet;

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_contact_schema::Photo;
use datalib_etl::bulk::BulkUpsertable as _;
use datalib_etl_contact_common::{directory_parts, head_handle, ContactDoc};
use datalib_etl_contacts::ingest::google::selection::{is_label, name as group_name};
use datalib_etl_contacts::ingest::google::{label_page, person_page, ACCOUNT_ID};
use datalib_etl_contacts::ingest::schema_raw::{contact_pk, GooglePhotoRow};
use datalib_etl_organize::{
    json, text, worked_out, Function, NodeParts, Output, Reader, Row, Source, Table, Units,
};
use datalib_etl_render::photo;
use datalib_etl_render::problem::NodeName;
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::problems::{Problem, Reason};
use datalib_schema::providers::Provider;

use crate::card::{also_held, book, category, profile, Card, RENDER_VERSION, SOURCE_LABEL};
use crate::vcard::{self, Vcard};
use crate::{google, ids, kinds};

/// Read for who is signed in to Google.
static ACCOUNTS: Table = Table {
    name: "accounts",
    key: "id",
    columns: &[text("login")],
};
static BOOKS: Table = Table {
    name: "addressbooks",
    key: "id",
    columns: &[text("display_name"), text("href")],
};
static VCARDS: Table = Table {
    name: "contacts",
    key: "id",
    columns: &[text("addressbook_id"), text("uid"), json("payload")],
};
/// The photo a vCard carries, keyed by its row, a `#`, and its place in it.
static VCARD_PHOTOS: Table = Table {
    name: "contact_photos",
    key: "id",
    columns: &[text("blake3")],
};
static PEOPLE: Table = Table {
    name: "google_people",
    key: "id",
    columns: &[
        text("addressbook_id"),
        text("resource_name"),
        json("payload"),
    ],
};
/// When Google last stamped each place it knows a person from, which the
/// download keeps out of the person's own row.
static PEOPLE_STAMPS: Table = Table {
    name: "google_people_bookkeeping",
    key: "id",
    columns: &[worked_out("stamps", "{volatile_payload->$.metadata}")],
};
static PEOPLE_PHOTOS: Table = Table {
    name: GooglePhotoRow::TABLE,
    key: "id",
    columns: &[text("owner_id"), text("name"), text("blake3")],
};
/// A person's labels, and Google's own groups (`starred`).
static GROUPS: Table = Table {
    name: "google_contact_groups",
    key: "id",
    columns: &[
        text("addressbook_id"),
        text("resource_name"),
        json("payload"),
    ],
};

/// Each card of a raw row, keyed `<raw row> <n>` for the nth it holds.
static CARDS: Table = Table {
    name: "organize_cards",
    key: "id",
    columns: &[
        // The table of the raw store the raw row is in.
        text("raw_table"),
        // The card's node: one for a `UID`, whichever books hold it.
        text("card_uuid").indexed(),
        text("book").indexed(),
        // `<address book>#<UID>`, which is how a group names a member.
        text("in_book").indexed(),
        // What a group's page shows of it.
        text("name"),
        text("handle"),
    ],
};
/// What each card is filed under: a row for each member a group names, and
/// for each category a card does, keyed by the raw row that says so and the
/// place there.
static FILED: Table = Table {
    name: "organize_filed",
    key: "id",
    columns: &[
        // An `in_book` of `organize_cards`. NULL where the group names no
        // card, as by an address.
        text("member").indexed(),
        // The member as the group writes it.
        text("written"),
        // The group's `in_book`. NULL for a category.
        text("in_group").indexed(),
        // A group with no card of its own, a vCard's category or one of
        // Google's own groups: a JSON array of its address book and name.
        text("category").indexed(),
    ],
};
/// The tables that hold cards.
static RAW: [&Table; 3] = [&VCARDS, &PEOPLE, &GROUPS];

static FUNCTIONS: &[Function] = &[
    Function::new("read", Units::Rows(&VCARDS))
        .and(Units::Rows(&PEOPLE))
        .and(Units::Rows(&GROUPS))
        .writes(&CARDS),
    Function::new("file", Units::Rows(&VCARDS))
        .and(Units::Rows(&PEOPLE))
        .writes(&FILED),
    // A group's too.
    Function::new("card", Units::Values(&CARDS, "card_uuid")),
    Function::new("book", Units::Rows(&BOOKS)).and(Units::Values(&CARDS, "book")),
    Function::new("category", Units::Values(&FILED, "category")),
];

pub struct Contacts {
    pub source_id: String,
    /// The step the raw store is of.
    pub files_in: String,
}

#[async_trait]
impl Source for Contacts {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        format!("files in {}", self.files_in)
    }
    fn raw(&self) -> Vec<&'static Table> {
        let looked_up = [
            &ACCOUNTS,
            &BOOKS,
            &VCARD_PHOTOS,
            &PEOPLE_STAMPS,
            &PEOPLE_PHOTOS,
        ];
        RAW.into_iter().chain(looked_up).collect()
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "read" => self.read(unit, read).await,
            "file" => file(unit, read).await,
            "card" => self.card(unit, read).await,
            "book" => self.book(unit, read).await,
            "category" => self.category(unit),
            other => anyhow::bail!("no function {other}"),
        }
    }
    /// A card of Google's, then the address book its key begins with. A
    /// book's id and a card's address may each hold a `#`, so each place the
    /// key could be cut is tried.
    fn nodes_of_record(&self, table: &str, id: &str) -> Vec<NodeName> {
        if table == BOOKS.name {
            return vec![ids::addressbook(&self.source_id, id).into()];
        }
        // `<address book>#people/<id>`, and a photo's source after another
        // `#`.
        let googles = [PEOPLE.name, GROUPS.name, PEOPLE_PHOTOS.name].contains(&table);
        let card = id.split('#').nth(1).filter(|_| googles);
        let card = card.map(|uid| ids::contact(&self.source_id, uid).into());
        let books = id
            .match_indices('#')
            .map(|(at, _)| ids::addressbook(&self.source_id, &id[..at]).into());
        card.into_iter().chain(books).collect()
    }
}

fn book_of(row: &Row) -> anyhow::Result<&str> {
    let book = row.get("addressbook_id");
    book.context("the row is in no address book")
}

fn vcards(row: &Row, read: &Reader) -> anyhow::Result<Vec<Vcard>> {
    let Some(says) = read.json(row, "payload") else {
        return Ok(Vec::new());
    };
    let text = says["vcard"].as_str();
    let text = text.context("the payload holds no `vcard` text")?;
    Ok(vcard::parse(text, row.get("uid").unwrap_or_default()))
}

/// The cards a row of `table` holds. One of Google's own groups is none.
fn cards(table: &Table, row: &Row, read: &Reader) -> anyhow::Result<Vec<Card>> {
    if table.name == VCARDS.name {
        return Ok(vcards(row, read)?.into_iter().map(|v| v.card).collect());
    }
    let Some(says) = read.json(row, "payload") else {
        return Ok(Vec::new());
    };
    let name = row.get("resource_name").unwrap_or_default();
    Ok(if table.name == PEOPLE.name {
        vec![google::person(name, &says)]
    } else if is_label(&says) {
        vec![google::label(name, &says)]
    } else {
        Vec::new()
    })
}

/// What the raw row `unit` files: each member of a group, and each card
/// under its categories.
async fn file(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let mut rows: Vec<Row> = Vec::new();
    let next = |rows: &[Row]| FILED.row(format!("{unit} {:06}", rows.len()));
    if let Some(raw) = read.get(&VCARDS, unit).await? {
        let book = book_of(&raw)?;
        for vcard in vcards(&raw, read)? {
            let own = contact_pk(book, &vcard.card.uid);
            for (written, uid) in vcard.members {
                let row = next(&rows).set("member", uid.map(|uid| contact_pk(book, &uid)));
                rows.push(row.set("written", written).set("in_group", own.clone()));
            }
            for name in vcard.categories {
                let row = next(&rows).set("member", own.clone());
                rows.push(row.set("category", serde_json::to_string(&(book, name))?));
            }
        }
    }
    if let Some(raw) = read.get(&PEOPLE, unit).await? {
        let book = book_of(&raw)?;
        let says = read.json(&raw, "payload").unwrap_or_default();
        for group in google::groups_of(&says) {
            let group = contact_pk(book, group);
            let held = read.get(&GROUPS, &group).await?;
            let Some(says) = held.and_then(|held| read.json(&held, "payload")) else {
                continue;
            };
            let row = next(&rows).set("member", unit.to_string());
            if is_label(&says) {
                let written = raw.get("resource_name").map(str::to_string);
                rows.push(row.set("written", written).set("in_group", group));
            } else if let Some(name) = group_name(&says) {
                rows.push(row.set("category", serde_json::to_string(&(book, name))?));
            }
        }
    }
    Ok(Output::rows(rows))
}

/// The first card of each `in_book` that has one.
async fn cards_in_book(
    in_book: impl IntoIterator<Item = &str>,
    read: &Reader,
) -> anyhow::Result<Vec<Option<Row>>> {
    let found = read.lists(&CARDS, "in_book", in_book).await?;
    Ok(found.into_iter().map(|c| c.into_iter().next()).collect())
}

impl Contacts {
    async fn read(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut rows = Vec::new();
        for table in RAW {
            let Some(raw) = read.get(table, unit).await? else {
                continue;
            };
            let book = book_of(&raw)?;
            for (n, card) in cards(table, &raw, read)?.iter().enumerate() {
                let handle = head_handle(&card.says).map(|h| h.as_str().to_string());
                let row = CARDS
                    .row(format!("{unit} {n:04}"))
                    .set("raw_table", table.name.to_string())
                    .set("card_uuid", card.id(&self.source_id, book).uuid)
                    .set("book", book.to_string())
                    .set("in_book", contact_pk(book, &card.uid))
                    .set("name", card.says.name().map(str::to_string))
                    .set("handle", handle);
                rows.push(row);
            }
        }
        Ok(Output::rows(rows))
    }

    /// The card as the first address book to hold it has it, and filed
    /// under the others.
    async fn card(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let held = read.list(&CARDS, "card_uuid", unit).await?;
        let (first, others) = held.split_first().context("no row holds the card")?;
        let (_, mut card) = self.copy(first, read).await?;
        for row in others {
            let (book, copy) = self.copy(row, read).await?;
            also_held(&mut card, copy, book_name(&book, read).await?);
        }
        let profile = profile(card.contact.kind);
        let nodes = directory_parts(&profile, &[], &[card], &self.source_id)?;
        Ok(Output::nodes(nodes))
    }

    /// The card a row of [`CARDS`] names, as its address book has it, and
    /// that book.
    async fn copy(&self, row: &Row, read: &Reader) -> anyhow::Result<(String, ContactDoc)> {
        let (id, n) = row.key().rsplit_once(' ').context("it names no raw row")?;
        let n: usize = n.parse()?;
        let mut tables = RAW.into_iter();
        let table = tables.find(|t| Some(t.name) == row.get("raw_table"));
        let table = table.context("it names no raw table")?;
        let raw = read.get(table, id).await?;
        let raw = raw.context("its raw row is gone")?;
        let book = book_of(&raw)?.to_string();
        let card = cards(table, &raw, read)?.into_iter().nth(n);
        let card = card.with_context(|| format!("raw row {id} holds no card {n}"))?;

        let id_of = card.id(&self.source_id, &book);
        let (is_group, uid, mut says) = (card.is_group(), card.uid, card.says);
        says.source_id = self.source_id.clone();
        says.key = id_of.natural_key;
        let mut problems = Vec::new();
        if table.name == VCARDS.name {
            let edge = read.get(&VCARD_PHOTOS, &format!("{id}#{n}")).await?;
            if let Some(blake3) = edge.as_ref().and_then(|e| e.get("blake3")) {
                says.photo = self.photo(blake3, None, &mut problems, read).await?;
            }
        } else {
            let account = read.get(&ACCOUNTS, ACCOUNT_ID).await?;
            let login = account.as_ref().and_then(|a| a.get("login"));
            let page = if is_group { label_page } else { person_page };
            says.source_url = page(&uid, login);
        }
        if table.name == PEOPLE.name {
            let stamps = read.get(&PEOPLE_STAMPS, id).await?;
            let stamps = stamps.and_then(|row| read.json(&row, "stamps"));
            let person = read.json(&raw, "payload").unwrap_or_default();
            says.modified_at = google::changed_at(&person, stamps.unwrap_or_default());
            let edges = read.list(&PEOPLE_PHOTOS, "owner_id", id).await?;
            let edge = edges.first();
            if let Some(blake3) = edge.and_then(|e| e.get("blake3")) {
                let of = edge.and_then(|e| e.get("name"));
                says.photo = self.photo(blake3, of, &mut problems, read).await?;
            }
        }

        let in_book = contact_pk(&book, &uid);
        let mut groups = Vec::new();
        for (name, node) in self.groups(&book, &in_book, read).await? {
            if !says.groups.contains(&name) {
                says.groups.push(name);
            }
            groups.push(node);
        }
        let mut member_handles = Vec::new();
        if is_group {
            let filed = read.list(&FILED, "in_group", &in_book).await?;
            let named = filed.iter().map(|f| f.get("member").unwrap_or_default());
            for (filed, card) in filed.iter().zip(cards_in_book(named, read).await?) {
                let card = card.as_ref();
                let name = card.and_then(|c| c.get("name")).or(filed.get("written"));
                says.members.push(name.unwrap_or_default().to_string());
                let handle = card.and_then(|c| c.get("handle"));
                member_handles.push(handle.and_then(Handle::parse));
            }
        }
        let doc = ContactDoc {
            contact: says,
            doc_uuid: id_of.uuid,
            group_label: String::new(),
            address_book: Some(crate::card::book(&self.source_id, &book, None)),
            groups,
            member_handles,
            upstream_account: None,
            differs_in: Vec::new(),
            problems,
        };
        Ok((book, doc))
    }

    /// The groups the card `in_book` is filed under, by name, then its
    /// categories in its own order.
    async fn groups(
        &self,
        book: &str,
        in_book: &str,
        read: &Reader,
    ) -> anyhow::Result<Vec<(String, DataNodeRow)>> {
        let filed = read.list(&FILED, "member", in_book).await?;
        let named: BTreeSet<&str> = filed.iter().filter_map(|f| f.get("in_group")).collect();
        let cards = cards_in_book(named, read).await?;
        let mut out: Vec<(String, DataNodeRow)> = Vec::new();
        for group in cards.iter().flatten() {
            let uuid = group.get("card_uuid").context("the group has no card")?;
            let node = DataNodeRow::new(uuid, &self.source_id, kinds::CONTACT_GROUP);
            let uid = group.get("in_book").and_then(|g| g.get(book.len() + 1..));
            let name = group.get("name").or(uid).unwrap_or_default();
            out.push((name.to_string(), node));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        for says in filed.iter().filter_map(|f| f.get("category")) {
            let (book, name): (String, String) = serde_json::from_str(says)?;
            let node = category(&self.source_id, &book, &name);
            if !out.iter().any(|(_, n)| n.uuid == node.uuid) {
                out.push((name, node));
            }
        }
        Ok(out)
    }

    /// The photo `blake3` names, linked by its key, `of` on
    /// `google_photos`, where it has one and at its hash where not. None for
    /// one the blob store lacks, which is a problem.
    async fn photo(
        &self,
        blake3: &str,
        of: Option<&str>,
        problems: &mut Vec<Problem>,
        read: &Reader,
    ) -> anyhow::Result<Option<Photo>> {
        let held = read.settle(|known| Ok(known.blob(blake3))).await?;
        if held.is_none() {
            problems.push(Problem::field("photo", Reason::BlobMissing, blake3));
        }
        Ok(held.map(|held| match of {
            Some(of) => photo::keyed(&self.files_in, PEOPLE_PHOTOS.name, of, &held),
            None => photo::stored(&self.files_in, &held),
        }))
    }

    async fn book(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let name = book_name(unit, read).await?;
        let node = book(&self.source_id, unit, Some(name));
        let node = NodeParts::place(&node, Provider::Contacts, SOURCE_LABEL)?;
        Ok(Output::nodes([node]))
    }

    fn category(&self, unit: &str) -> anyhow::Result<Output> {
        let (book, name): (String, String) = serde_json::from_str(unit)?;
        let node = category(&self.source_id, &book, &name);
        let node = NodeParts::place(&node, Provider::Contacts, SOURCE_LABEL)?;
        Ok(Output::nodes([node]))
    }
}

async fn book_name(id: &str, read: &Reader) -> anyhow::Result<String> {
    let row = read.get(&BOOKS, id).await?;
    let of = |column| row.as_ref().and_then(|r| r.get(column));
    let name = of("display_name").or(of("href")).unwrap_or(id);
    Ok(name.to_string())
}
