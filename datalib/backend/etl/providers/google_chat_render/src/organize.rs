//! A Google Chat account's rows as nodes: each message, the space it is in
//! as its document, and a card for each person.

use async_trait::async_trait;
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl_chat_common::organize::{files_of, MESSAGES as SAID, PEOPLE};
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat};
use datalib_etl_contact_common::directory_parts;
use datalib_etl_google_chat::ingest::schema_raw::GoogleChatAttachmentRow;
use datalib_etl_organize::{Function, NodeParts, Output, Reader, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::processor::NodeName;
use datalib_handle::Handle;
use datalib_schema::providers::Provider;

use crate::ids;
use crate::processor::nodes_of_record;
use crate::raw::{Message, Person, Space, ACCOUNT, ATTACHMENTS, MEMBERS, MESSAGES, SPACES, USERS};
use crate::render::{self, People, RENDER_VERSION, SOURCE_LABEL};

static FUNCTIONS: &[Function] = &[
    // Whose card each person's is: a member, a sender, the account.
    Function::new("person", Units::Values(&MEMBERS, "user"))
        .and(Units::Rows(&USERS))
        .and(Units::Rows(&ACCOUNT))
        .writes(&PEOPLE),
    // The message that starts each thread, for its replies to find.
    Function::new("starter", Units::Rows(&MESSAGES)).writes(&SAID),
    Function::new("message", Units::Rows(&MESSAGES)),
    Function::new("space", Units::Values(&MESSAGES, "space")),
    // The place every card is in.
    Function::new("people", Units::One("people")),
    Function::new("card", Units::Values(&PEOPLE, "handle")),
];

pub struct GoogleChat {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
}

#[async_trait]
impl Source for GoogleChat {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        format!("{} files in {}", layout_params(), self.files_in)
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&ACCOUNT, &SPACES, &MEMBERS, &USERS, &MESSAGES, &ATTACHMENTS]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "person" => whose(unit, read).await,
            "starter" => self.starter(unit, read).await,
            "message" => self.message(unit, read).await,
            "space" => self.space(unit, read).await,
            "people" => self.people(),
            "card" => self.card(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        nodes_of_record(&self.source_id, table, record)
    }
}

/// The address the account signs in as, where latchkey names it by one.
async fn account(read: &Reader) -> anyhow::Result<Option<Handle>> {
    let rows = read.whole(&ACCOUNT).await?;
    Ok(rows.first().and_then(|row| Handle::email(row.key())))
}

/// All the store says of `user`; none of someone only mentioned.
async fn person(user: &str, read: &Reader) -> anyhow::Result<Option<Person>> {
    let mut memberships = Vec::new();
    for row in read.list(&MEMBERS, "user", user).await? {
        memberships.extend(read.json(&row, "payload"));
    }
    let sender = read.get(&USERS, user).await?;
    let sender = sender.and_then(|row| read.json(&row, "payload"));
    let person = Person::of(user, &memberships, sender.as_ref());
    let held = !memberships.is_empty() || !person.names.is_empty();
    Ok(held.then_some(person))
}

async fn whose(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let handle = match read.get(&ACCOUNT, unit).await? {
        Some(account) => Handle::email(account.key()),
        None => {
            let person = person(unit, read).await?;
            person.and_then(|p| p.handle().cloned())
        }
    };
    let row = handle.map(|h| PEOPLE.row(unit).set("handle", h.as_str().to_string()));
    Ok(Output::rows(row))
}

/// Whoever the card of `handle` is of: one person, but for an address that
/// went from one account to another.
async fn on_card(handle: &str, read: &Reader) -> anyhow::Result<Person> {
    let mut all = Person {
        handles: Handle::rebuild(handle).into_iter().collect(),
        ..Person::default()
    };
    for row in read.list(&PEOPLE, "handle", handle).await? {
        all.add(person(row.key(), read).await?.unwrap_or_default());
    }
    Ok(all)
}

async fn message(key: &str, read: &Reader) -> anyhow::Result<Option<Message>> {
    let row = read.get(&MESSAGES, key).await?;
    let raw = row.and_then(|row| read.json(&row, "payload"));
    raw.map(|raw| Message::of(key, raw)).transpose()
}

/// The first message of `thread` that is held.
async fn starter_of(thread: &str, read: &Reader) -> anyhow::Result<Option<Message>> {
    let found = read.list(&SAID, "called", thread).await?;
    match found.first() {
        Some(first) => message(first.key(), read).await,
        None => Ok(None),
    }
}

impl GoogleChat {
    async fn starter(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(m) = message(unit, read).await? else {
            return Ok(Output::default());
        };
        let node = ids::message(&self.source_id, m.name(), m.created_ms()).uuid;
        let row = m.starts().map(|thread| {
            let row = SAID.row(unit).set("called", thread.to_string());
            row.set("node_uuid", node)
        });
        Ok(Output::rows(row))
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(m) = message(unit, read).await? else {
            return Ok(Output::default());
        };
        let starter = match m.replies_in() {
            Some(thread) => starter_of(thread, read).await?,
            None => None,
        };
        let mut people = People::default();
        let senders = [Some(&m), starter.as_ref()].into_iter().flatten();
        let senders = senders.filter_map(Message::sender);
        for user in senders.chain(m.mentions()).chain(m.named()) {
            let row = read.get(&PEOPLE, user).await?;
            let card = row.and_then(|r| Handle::rebuild(r.get("handle")?));
            people.cards.extend(card.map(|c| (user.to_string(), c)));
        }
        for user in m.named() {
            let person = person(user, read).await?.unwrap_or_default();
            let name = person.names.into_iter().next();
            people.names.extend(name.map(|n| (user.to_string(), n)));
        }
        let item = render::item(&self.source_id, &m, starter.as_ref(), &people);
        let items = std::slice::from_ref(&item);
        let files = read
            .settle(|known| {
                let id = |file: &str| GoogleChatAttachmentRow::pk_recipe(unit, file);
                Ok(files_of(items, &ATTACHMENTS, id, &self.files_in, known))
            })
            .await?;
        let space = ids::space(&self.source_id, &m.space).uuid;
        let chat = InChat {
            profile: &render::profile(),
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: space.clone(),
            document_uuid: space,
            upstream_account: None,
        };
        let order = OrderKey::default()
            .number(i64::try_from(m.created).unwrap_or(i64::MAX))
            .text(m.name());
        Ok(Output::nodes(chat.message(item, order, &files)?))
    }

    async fn space(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&SPACES, unit).await?;
        let said = row.and_then(|row| read.json(&row, "payload"));
        let space = Space::of(unit, said.as_ref());
        let sum = read
            .adds_up(&ids::space(&self.source_id, unit).uuid)
            .await?;
        let mut people = Vec::new();
        if space.name.is_none() {
            let members = read.list(&MEMBERS, "space", unit).await?;
            for user in members.iter().filter_map(|m| m.get("user")) {
                let person = person(user, read).await?.unwrap_or_default();
                people.push(render::called(user, person));
            }
            // One that lists nobody (a direct message with a deleted
            // account refuses to) is named after who is in its messages.
            if people.is_empty() {
                for handle in &sum.participants {
                    people.push(render::called(handle, on_card(handle, read).await?));
                }
            }
            people = render::others(people, account(read).await?.as_ref());
        }
        let chat = render::space(&self.source_id, &space, people);
        let own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }

    fn people(&self) -> anyhow::Result<Output> {
        let node = render::people(&self.source_id);
        let node = NodeParts::place(&node, Provider::GoogleChat, SOURCE_LABEL)?;
        Ok(Output::nodes([node]))
    }

    async fn card(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let is_me = account(read).await?.is_some_and(|me| me.as_str() == unit);
        let card = render::card(&self.source_id, unit, on_card(unit, read).await?, is_me);
        let profile = render::people_profile();
        let nodes = directory_parts(&profile, &[], &[card], &self.source_id)?;
        Ok(Output::nodes(nodes))
    }
}
