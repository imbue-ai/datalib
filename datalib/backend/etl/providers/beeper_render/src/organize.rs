//! Beeper's cache as nodes: each message, with the reactions on it, each
//! room, the account it is on, and a card for each person.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use async_trait::async_trait;
use datalib_contact_schema::is_drawable_photo;
use datalib_etl_beeper::ingest::MediaFileRow;
use datalib_etl_chat_common::organize::{
    files_of, who as person_called, Who, CHATS as PLACED, PEOPLE, REACTIONS as REACTED,
};
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat};
use datalib_etl_chat_common::types::{NamedPerson, NormalizedReaction, OrphanReactions};
use datalib_etl_contact_common::{directory_parts, people_node};
use datalib_etl_organize::{Function, NodeParts, Output, Reader, Row, Source, Table, Units};
use datalib_etl_render::photo;
use datalib_handle::Handle;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::network::{bridge_of, Network};
use crate::raw::{EVENTS, IDENTIFIERS, MEDIA_FILES, PARTICIPANTS, REACTIONS, THREADS};
use crate::render::{self, is_reaction, media_path, str_at, RENDER_VERSION, SOURCE_LABEL};
use crate::{ids, people};

static FUNCTIONS: &[Function] = &[
    // The account a room is on, and its network: all a message needs of it.
    Function::new("placed", Units::Values(&EVENTS, "roomID"))
        .and(Units::Values(&REACTIONS, "roomID"))
        .writes(&PLACED),
    // Everyone, as each room that is shown has them: one person's handle in
    // a Slack room is another than elsewhere.
    Function::new("person", Units::Rows(&PARTICIPANTS)).writes(&PEOPLE),
    // The message an event reacts to is only in its JSON.
    Function::new("reacted", Units::Rows(&EVENTS)).writes(&REACTED),
    Function::new("message", Units::Rows(&EVENTS)),
    // What stands for a message the store lacks and someone reacted to.
    Function::new("absent", Units::Values(&REACTIONS, "eventID"))
        .and(Units::Values(&REACTED, "on_message")),
    Function::new("room", Units::Rows(&PLACED)),
    // The accounts on a network, which are named to be told apart.
    Function::new("accounts", Units::Values(&PLACED, "place_in")),
    // The place every card is in.
    Function::new("people", Units::One("people")),
    Function::new("card", Units::Values(&PEOPLE, "handle")),
];

pub struct Beeper {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
    /// The networks whose rooms are shown; every one when none are named.
    pub networks: Option<Vec<String>>,
}

#[async_trait]
impl Source for Beeper {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        let (layout, networks) = (layout_params(), &self.networks);
        format!("{layout} files in {} networks {networks:?}", self.files_in)
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![
            &THREADS,
            &PARTICIPANTS,
            &IDENTIFIERS,
            &EVENTS,
            &REACTIONS,
            &MEDIA_FILES,
        ]
    }
    /// An older app has no `participant_identifiers`; the files are the
    /// download's own, there before any cache is mirrored.
    fn optional(&self) -> Vec<&'static Table> {
        vec![&IDENTIFIERS, &MEDIA_FILES]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "placed" => self.placed(unit, read).await,
            "person" => person(unit, read).await,
            "reacted" => {
                let event = event(unit, read).await?;
                let on = is_reaction(&event).then(|| {
                    let said = read.json(&event, "message").unwrap_or_default();
                    let on = str_at(&said, "/extra/partialReactionContent/relatedEventID");
                    // One that does not say is on no message there is.
                    on.unwrap_or_else(|| unit.to_string())
                });
                Ok(Output::rows(
                    on.map(|on| REACTED.row(unit).set("on_message", on)),
                ))
            }
            "message" => self.message(unit, read).await,
            "absent" => self.absent(unit, read).await,
            "room" => self.room(unit, read).await,
            "accounts" => self.accounts(unit, read).await,
            "people" => {
                let people = people_node(&self.source_id, ids::people(&self.source_id).uuid);
                let people = NodeParts::place(&people, Provider::Beeper, SOURCE_LABEL)?;
                Ok(Output::nodes([people]))
            }
            "card" => self.card(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

async fn event(unit: &str, read: &Reader) -> anyhow::Result<Row> {
    let row = read.get(&EVENTS, unit).await?;
    row.context("a unit is a row that is there")
}

/// Where a room is, for a room that is shown.
struct Place {
    account: String,
    network: Network,
}

impl Place {
    fn of(room: &Row) -> Option<Self> {
        let account = room.get("place")?.to_string();
        let network = Network::of_account(&account)?;
        Some(Place { account, network })
    }
}

async fn place(room: &str, read: &Reader) -> anyhow::Result<Option<Place>> {
    let room = read.get(&PLACED, room).await?;
    Ok(room.as_ref().and_then(Place::of))
}

/// Whoever the room of `row` calls what its `column` says. One who is not in
/// it, having left, is their Matrix id.
async fn who(row: &Row, column: &str, read: &Reader) -> anyhow::Result<Who> {
    let room = row.get("roomID").context("no roomID")?;
    let mxid = row.get(column).with_context(|| format!("no {column}"))?;
    let known = person_called(&format!("{mxid}|{room}"), read).await?;
    Ok(known.unwrap_or_else(|| Who::new(people::slack_user(mxid), || mxid.to_string())))
}

/// A row for each room that is shown and `mxid` is in.
async fn person(mxid: &str, read: &Reader) -> anyhow::Result<Output> {
    let listed = read.list(&IDENTIFIERS, "participant_id", mxid).await?;
    let listed = listed.iter().filter_map(people::reach);
    let listed = listed.filter_map(|reach| reach.handle).next();
    let participant = read.list(&PARTICIPANTS, "id", mxid).await?;
    let rows = read.settle(|known| {
        let mut rows = Vec::new();
        for at in &participant {
            let room = at.get("room_id").context("no room_id")?;
            let Some(place) = known.get(&PLACED, room).and_then(Place::of) else {
                continue;
            };
            let slack = people::slack_user(mxid).or_else(|| {
                let own = people::is_self(at) && place.network == Network::Slack;
                let thread = own.then(|| known.json(&THREADS, room, "thread"))??;
                people::bridged_for(&thread)
            });
            let handle = slack.or_else(|| listed.clone());
            let name = handle.is_none().then(|| people::label(at));
            let row = PEOPLE.row(format!("{mxid}|{room}"));
            let handle = handle.map(|h| h.as_str().to_string());
            rows.push(row.set("handle", handle).set("name", name));
        }
        Ok(rows)
    });
    Ok(Output::rows(rows.await?))
}

impl Beeper {
    async fn placed(&self, room: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(thread) = read.get(&THREADS, room).await? else {
            let what = Problem::explained(
                Reason::NoIdentity,
                None,
                "it has messages and no threads row, so nothing says which network it is on",
            );
            read.report_row(&THREADS, room, Severity::Error, what);
            return Ok(Output::default());
        };
        let account = thread.get("accountID").unwrap_or_default();
        let on = Network::of_account(account).map(Network::as_str);
        let shown = match (on, &self.networks) {
            (Some(on), Some(networks)) => networks.iter().any(|n| n == on),
            _ => true,
        };
        let row = PLACED.row(room).set("place", account.to_string());
        let row = row.set("place_in", on.unwrap_or(bridge_of(account)).to_string());
        Ok(Output::rows(shown.then_some(row)))
    }

    fn in_room<'a>(
        &'a self,
        room: &str,
        place: &Place,
        profile: &'a datalib_etl_chat_common::RenderProfile,
    ) -> InChat<'a> {
        InChat {
            profile,
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: ids::account(&self.source_id, &place.account).uuid,
            document_uuid: ids::room(&self.source_id, room).uuid,
            upstream_account: None,
        }
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let event = event(unit, read).await?;
        if is_reaction(&event) {
            return Ok(Output::default());
        }
        let room = event.get("roomID").context("no roomID")?;
        let Some(place) = place(room, read).await? else {
            return Ok(Output::default());
        };
        let said = read.json(&event, "message").unwrap_or_default();
        let answered = match event.get("inReplyToID") {
            Some(id) => read.get(&EVENTS, id).await?,
            None => None,
        };
        let answered = answered.filter(|a| a.get("roomID") == Some(room) && !is_reaction(a));
        let answered = answered
            .map(|a| anyhow::Ok(ids::event(&self.source_id, a.key(), render::sent_at(&a)?).uuid))
            .transpose()?;
        let from = who(&event, "senderContactID", read).await?;
        let source = &self.source_id;
        let mut item = render::item(source, place.network, &event, &said, from, answered)?;
        item.reactions = self.reactions(unit, read).await?.1;
        let items = std::slice::from_ref(&item);
        let bundle = read.settle(|known| {
            let id_of = MediaFileRow::id_of;
            Ok(files_of(items, &MEDIA_FILES, id_of, &self.files_in, known))
        });
        let bundle = bundle.await?;
        let profile = render::profile(place.network);
        let chat = self.in_room(room, &place, &profile);
        let order = render::order(&event)?;
        Ok(Output::nodes(chat.message(item, order, &bundle)?))
    }

    /// The reactions on the message `on`, by when they were sent, and the
    /// room they are in. A bridge sends them as messages or has them in the
    /// table for them.
    async fn reactions(
        &self,
        on: &str,
        read: &Reader,
    ) -> anyhow::Result<(Option<String>, Vec<NormalizedReaction>)> {
        let mut found: BTreeMap<(i64, String), NormalizedReaction> = BTreeMap::new();
        let mut room = None;
        let mut keep = |row: &Row, id: &str, emoji, who| {
            let at = render::sent_at(row)?;
            room = row.get("roomID").map(String::from);
            let reaction = render::reaction(&self.source_id, id, at, emoji, who);
            found.insert((at, id.to_string()), reaction);
            anyhow::Ok(())
        };
        for row in read.list(&REACTIONS, "eventID", on).await? {
            let id = row.get("reactionID").context("no reactionID")?;
            let emoji = row.get("description").map(String::from);
            keep(&row, id, emoji, who(&row, "senderID", read).await?)?;
        }
        for reacted in read.list(&REACTED, "on_message", on).await? {
            let row = event(reacted.key(), read).await?;
            let said = read.json(&row, "message").unwrap_or_default();
            let emoji = str_at(&said, "/action/reactionKey");
            keep(
                &row,
                row.key(),
                emoji,
                who(&row, "senderContactID", read).await?,
            )?;
        }
        Ok((room, found.into_values().collect()))
    }

    async fn absent(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let held = read.get(&EVENTS, unit).await?;
        if held.is_some_and(|event| !is_reaction(&event)) {
            return Ok(Output::default());
        }
        let (room, reactions) = self.reactions(unit, read).await?;
        let room = room.context("a unit is what a reaction is on")?;
        let Some(place) = place(&room, read).await? else {
            return Ok(Output::default());
        };
        let group = OrphanReactions {
            target_uuid: ids::absent_event(&self.source_id, unit).uuid,
            target_native_id: unit.to_string(),
            reactions,
        };
        let profile = render::profile(place.network);
        let chat = self.in_room(&room, &place, &profile);
        Ok(Output::nodes(chat.absent(group)?))
    }

    async fn room(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(place) = place(unit, read).await? else {
            return Ok(Output::default());
        };
        let thread = read.get(&THREADS, unit).await?;
        let thread = thread.context("only a room with a row is placed")?;
        let thread: Value = read.json(&thread, "thread").unwrap_or_default();
        let mut others = Vec::new();
        if str_at(&thread, "/title").is_none() {
            for at in read.list(&PARTICIPANTS, "room_id", unit).await? {
                if people::is_self(&at) {
                    continue;
                }
                let known = person_called(&format!("{}|{unit}", at.key()), read).await?;
                others.push(NamedPerson {
                    shown: people::label(&at),
                    handle: known.and_then(|who| who.handle().cloned()),
                });
            }
        }
        let mut chat = render::room(&self.source_id, place.network, unit, &thread, others);
        // It says where the room is; `accounts` says what the account is called.
        let account = render::account(&self.source_id, place.network, &place.account, true);
        chat.containers = vec![account];
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let own = chat_part(&render::profile(place.network), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }

    async fn accounts(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let rooms = read.list(&PLACED, "place_in", unit).await?;
        let unknown = rooms
            .iter()
            .filter(|room| Place::of(room).is_none())
            .count();
        if unknown > 0 {
            // With no login in it, which the account's id has.
            let what =
                format!("{unknown} chat(s) on {unit}, which this render does not know, not shown");
            read.report(ProblemRow::new(
                &self.source_id,
                Stage::Parse,
                Scope::Entity(&format!("unlisted_bridges:{unit}")),
                None,
                Severity::Warning,
                Problem::explained(Reason::UncoveredType, None, &what),
            ));
        }
        let places = rooms.iter().filter_map(Place::of);
        let accounts: BTreeMap<String, Network> =
            places.map(|place| (place.account, place.network)).collect();
        let alone = accounts.len() == 1;
        let nodes = accounts.iter().map(|(id, network)| {
            let node = render::account(&self.source_id, *network, id, alone);
            NodeParts::place(&node, Provider::Beeper, SOURCE_LABEL)
        });
        Ok(Output::nodes(nodes.collect::<anyhow::Result<Vec<_>>>()?))
    }

    async fn card(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut rooms_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for row in read.list(&PEOPLE, "handle", unit).await? {
            let (mxid, room) = row.key().split_once('|').context("a person in a room")?;
            rooms_of.entry(mxid.into()).or_default().insert(room.into());
        }
        let (mut rooms, mut reached_by) = (Vec::new(), Vec::new());
        for (mxid, by_handle) in &rooms_of {
            let every = read.list(&PARTICIPANTS, "id", mxid).await?;
            let named = |at: &Row| {
                at.get("room_id")
                    .is_some_and(|room| by_handle.contains(room))
            };
            rooms.extend(every.into_iter().filter(named));
            let listed = read.list(&IDENTIFIERS, "participant_id", mxid).await?;
            reached_by.extend(listed.iter().filter_map(people::reach));
        }
        let handle = Handle::rebuild(unit).context("a handle this wrote")?;
        let mut card = people::card(&self.source_id, handle, &rooms, reached_by);
        let avatars = rooms.iter().filter_map(|at| media_path(at.get("img_url")?));
        let avatars: Vec<String> = avatars.collect();
        // One the store lacks is left out, so that no page draws it. Its type
        // is the store's: the app's names for its files have no extension.
        let photo = read.settle(|known| {
            Ok(avatars.iter().find_map(|path| {
                let file = known.get(&MEDIA_FILES, &MediaFileRow::id_of(path))?;
                let held = known.blob(file.get("blake3")?)?;
                let drawable = held.content_type.as_deref().is_some_and(is_drawable_photo);
                drawable.then(|| photo::keyed(&self.files_in, MEDIA_FILES.name, path, &held))
            }))
        });
        card.contact.photo = photo.await?;
        let nodes = directory_parts(&people::people_profile(), &[], &[card], &self.source_id)?;
        Ok(Output::nodes(nodes))
    }
}
