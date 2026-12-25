//! The render step for the `facebook` source: one read of the raw store,
//! then six feeds — posts, albums, comments, reactions, Messenger,
//! friends — each rendered through the shared chat or contact renderer,
//! and a page for each file no feed draws (`pages.rs`).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl::processor::PlanContext;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::render::ChatRenderer;
use datalib_etl_chat_common::types::{AuthorKind, NormalizedChat};
use datalib_etl_chat_common::{render_batched, ChatBlobs};
use datalib_etl_contact_common::{
    people_node, render_all as contact_render_all, ContactDoc, PEOPLE_RENDER_UNIT,
};
use datalib_etl_facebook::ingest::schema_raw::{
    MediaBlobRow, ALBUMS_TABLE, COMMENTS_TABLE, COMMENT_EDITS_TABLE, FRIENDS_TABLE,
    GROUPS_JOINED_TABLE, GROUP_COMMENTS_TABLE, GROUP_POSTS_TABLE, MESSENGER_MESSAGES_TABLE,
    MESSENGER_THREADS_TABLE, OTHER_POSTS_TABLE, POSTS_TABLE, POST_EDITS_TABLE, PROFILE_TABLE,
    REACTIONS_TABLE,
};
use datalib_etl_facebook::ingest::{db_path_for, RawDb};
use datalib_etl_facebook_config::FacebookRenderConfig;
use datalib_etl_files::file_checkpoint::INGESTED_FILES_TABLE;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{changed_rows, Input, RawRange, RenderUnit, RenderUnits};
use datalib_etl_render::not_read::{self, tables_not_read, tables_not_read_row};
use datalib_etl_render::processor::{
    plan_source_render, Containers, NodeName, ReadScope, RenderCtx, RenderProcessor, SourceRender,
};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::activity::{build_comments, build_reactions, comments_profile, reactions_profile};
use crate::albums::{albums_profile, build_albums};
use crate::common::{str_field, RENDER_VERSION};
use crate::friends::{build_friends, friends_profile};
use crate::messenger::{build_conversations, messenger_profile};
use crate::pages::{self, PageFile};
use crate::posts::{build_posts, posts_profile, PostRows};

pub fn plan_render(
    ctx: PlanContext,
    config: FacebookRenderConfig,
) -> Result<Vec<Box<dyn RenderProcessor>>> {
    Ok(plan_source_render(
        ctx,
        config.common.raw_path(),
        FacebookRender,
    ))
}

/// Whose export this is: the configured source it renders under, the
/// name every item is written under, the `account` its documents' front
/// matter names, and the profile rows both came from, which every
/// document therefore declares.
#[derive(Debug, Clone, Default)]
pub struct Owner {
    /// The source's group id — a component of every id minted here.
    pub source_id: String,
    pub name: String,
    /// `Account` where `name` is the "Me" a store with no profile shows.
    pub name_kind: AuthorKind,
    /// The owner by name, as Messenger writes them; none for a store
    /// with no profile, whose owner is only "Me".
    pub handle: Option<Handle>,
    pub account: Option<String>,
    pub inputs: Vec<Input>,
}

impl Owner {
    /// From the `profile_v2` record: the first listed email is the
    /// account, the full name is the author. An export always has one;
    /// a store without it falls back to "Me".
    pub fn from_profile(source_id: &str, rows: &[(String, Value)]) -> Owner {
        let inputs = rows
            .iter()
            .map(|(id, _)| Input::new(PROFILE_TABLE, id))
            .collect();
        let profile = rows.first().and_then(|(_, v)| v.get("profile_v2"));
        let name = profile
            .and_then(|p| p.get("name"))
            .and_then(|n| str_field(n, "full_name"))
            .map(str::to_string);
        let email = profile
            .and_then(|p| p.pointer("/emails/emails/0"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Owner {
            source_id: source_id.to_string(),
            handle: name.as_deref().and_then(Handle::facebook_name),
            name: name.clone().unwrap_or_else(|| "Me".to_string()),
            name_kind: match name {
                Some(_) => AuthorKind::Named,
                None => AuthorKind::Account,
            },
            account: datalib_etl_chat_common::account_label("", email, name.as_deref()),
            inputs,
        }
    }

    /// The owner's handles: their name's (`me:self` when the store names
    /// nobody) and the profile's address, so search reads both as `me`.
    pub fn account_handles(&self) -> Vec<Handle> {
        let shown = match self.name_kind {
            AuthorKind::Account => Some(Handle::me()),
            _ => self.handle.clone(),
        };
        let address = self.account.as_deref().and_then(Handle::email);
        shown.into_iter().chain(address).collect()
    }

    /// The owner as the author of what they posted, commented or reacted.
    pub fn author(&self) -> (String, Option<Handle>, AuthorKind) {
        (self.name.clone(), self.handle.clone(), self.name_kind)
    }
}

/// What every feed's render needs to know about the source it is
/// rendering.
pub struct Source<'a> {
    pub raw_dir: &'a Path,
    pub name: &'a str,
    pub range: RawRange<'a>,
    /// How many bytes of media a render loads at once.
    pub blob_bytes: u64,
}

/// What one render run did: every render unit it looked at, and the commit
/// it read.
#[derive(Debug, Default)]
pub struct Outcome {
    pub render_units: RenderUnits,
    pub new_head: Option<String>,
    /// Stored tables no feed reads, with their rows.
    pub not_read: Vec<(String, i64)>,
    /// The store holds a friend, so the source has a `People` place.
    pub lists_people: bool,
    /// Every inbox a conversation is in and every group a post is in.
    pub places: Vec<DataNodeRow>,
    /// Every folder of the export a page is in.
    pub folders: Vec<DataNodeRow>,
}

/// The bundle key a chat's media is looked up under.
const MEDIA_PROJECTION: &str = "SELECT DISTINCT name AS ref_id, blake3, \
            NULL AS content_type, name AS upstream_name \
     FROM media_blobs INDEXED BY media_blobs_by_name \
     WHERE name IN (SELECT value FROM json_each(?)) AND blake3 IS NOT NULL";

/// What a render reads besides [`ALL_TABLES`], and what the download keeps
/// for itself.
const READ_ALONGSIDE: &[&str] = &["media_blobs"];

const ALL_TABLES: &[&str] = &[
    POSTS_TABLE,
    OTHER_POSTS_TABLE,
    ALBUMS_TABLE,
    COMMENTS_TABLE,
    REACTIONS_TABLE,
    FRIENDS_TABLE,
    PROFILE_TABLE,
    MESSENGER_THREADS_TABLE,
    MESSENGER_MESSAGES_TABLE,
    POST_EDITS_TABLE,
    COMMENT_EDITS_TABLE,
    GROUP_POSTS_TABLE,
    GROUP_COMMENTS_TABLE,
    GROUPS_JOINED_TABLE,
];

/// The feeds' tables that a page draws too: a feed reads them for a name.
const READ_FOR_NAMES: &[&str] = &[PROFILE_TABLE, GROUPS_JOINED_TABLE];

/// Everything one render run reads off the store, built and narrowed. Media
/// bytes are not among it: render reads those a batch at a time.
struct Loaded {
    posts: Vec<NormalizedChat>,
    albums: Vec<NormalizedChat>,
    comments: Vec<NormalizedChat>,
    reactions: Vec<NormalizedChat>,
    conversations: Vec<NormalizedChat>,
    friends: Vec<ContactDoc>,
    lists_people: bool,
    places: Vec<DataNodeRow>,
    owner: Owner,
    page_files: Vec<PageFile>,
    /// The rows of each page to render, by table.
    page_rows: HashMap<String, Vec<(String, Value)>>,
    render_units: RenderUnits,
    head: String,
}

/// Every inbox and group above a post or a conversation, once, over every
/// row the store holds, whichever this pass renders.
fn places(posts: &[NormalizedChat], conversations: &[NormalizedChat]) -> Vec<DataNodeRow> {
    let mut places: Vec<DataNodeRow> = posts
        .iter()
        .chain(conversations)
        .flat_map(|chat| chat.containers.iter().cloned())
        .collect();
    places.sort_by(|a, b| a.uuid.cmp(&b.uuid));
    places.dedup_by(|a, b| a.uuid == b.uuid);
    places
}

/// The render unit the inboxes and groups are emitted under.
const PLACES_RENDER_UNIT: &str = "inboxes and groups";

/// The render unit the export's folders are emitted under.
const FOLDERS_RENDER_UNIT: &str = "export folders";

pub fn render_source(
    source: &Source<'_>,
    progress: &Progress,
    on_doc: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<Outcome> {
    let db_path = db_path_for(source.raw_dir);
    if !db_path.exists() {
        return Ok(Outcome::default());
    }
    // One open for every table and every blob: reopening a doltlite store
    // while the last connection is still closing is what makes a later
    // `dolt_commit` fail. Read at a commit: this store belongs to the
    // download step, and nothing committed means nothing to render from.
    let Some(db) = block_on(RawDb::open_reader(&db_path, source.range.pin))? else {
        return Ok(Outcome::default());
    };
    let rendered = block_on(load(&db, source))
        .and_then(|loaded| {
            let paged: Vec<String> = loaded.page_files.iter().map(|f| f.table.clone()).collect();
            Ok((paged, render_loaded(&db, loaded, source, progress, on_doc)?))
        })
        .and_then(|(paged, outcome)| {
            let read: Vec<&str> = ALL_TABLES
                .iter()
                .chain(READ_ALONGSIDE)
                .copied()
                .chain(paged.iter().map(String::as_str))
                .collect();
            let not_read = block_on(tables_not_read(db.pool(), &read))?;
            Ok(Outcome {
                not_read,
                ..outcome
            })
        });
    block_on(db.close());
    rendered
}

async fn load(db: &RawDb, source: &Source<'_>) -> Result<Loaded> {
    let range = source.range;
    let pin = db.pin().expect("a reader is pinned at open").clone();
    let drawn: Vec<&str> = ALL_TABLES
        .iter()
        .copied()
        .filter(|t| !READ_FOR_NAMES.contains(t))
        .collect();
    let page_files = pages::page_files(db.pool(), &drawn).await?;
    let mut names: Vec<&str> = ALL_TABLES.to_vec();
    names.extend(page_files.iter().map(|f| f.table.as_str()));
    names.sort();
    names.dedup();
    let mut tables: HashMap<String, Vec<(String, Value)>> = HashMap::new();
    for table in &names {
        let rows = datalib_etl::doltlite_raw::load_payloads_with_id_if_present(db.pool(), table)
            .await
            .with_context(|| format!("load {table}"))?;
        tables.insert(table.to_string(), rows);
    }
    let changed = changed_rows(db.pool(), range, &pin, &names).await?;
    let rows = |t: &str| tables.get(t).map(Vec::as_slice).unwrap_or(&[]);

    let owner = Owner::from_profile(source.name, rows(PROFILE_TABLE));
    let mut posts = build_posts(
        &PostRows {
            posts: rows(POSTS_TABLE),
            other_posts: rows(OTHER_POSTS_TABLE),
            group_posts: rows(GROUP_POSTS_TABLE),
            edits: rows(POST_EDITS_TABLE),
            groups_joined: rows(GROUPS_JOINED_TABLE),
        },
        &owner,
    );
    let mut albums = build_albums(rows(ALBUMS_TABLE), &owner);
    let mut comments = build_comments(
        rows(COMMENTS_TABLE),
        rows(GROUP_COMMENTS_TABLE),
        rows(COMMENT_EDITS_TABLE),
        &owner,
    );
    let mut reactions = build_reactions(rows(REACTIONS_TABLE), &owner);
    let mut conversations = build_conversations(
        rows(MESSENGER_THREADS_TABLE),
        rows(MESSENGER_MESSAGES_TABLE),
        &owner,
    );
    let mut friends = build_friends(rows(FRIENDS_TABLE), &owner);
    let lists_people = !friends.is_empty();
    let places = places(&posts, &conversations);

    let mut render_units = RenderUnits::new();
    // Which post an edit is of is decided over every post and every
    // edit, so where there are edits, a change to any of them can
    // move a version — to another post, or to a document of its
    // own no row of which changed — and every post renders again.
    let edited = !rows(POST_EDITS_TABLE).is_empty()
        || changed
            .as_ref()
            .is_some_and(|c| c.contains_key(POST_EDITS_TABLE));
    let as_one: &[&str] = if edited {
        &[
            POSTS_TABLE,
            OTHER_POSTS_TABLE,
            GROUP_POSTS_TABLE,
            POST_EDITS_TABLE,
        ]
    } else {
        &[]
    };
    render_units.extend(narrow_chats(&mut posts, changed.as_ref(), range, as_one));
    for chats in [
        &mut albums,
        &mut comments,
        &mut reactions,
        &mut conversations,
    ] {
        render_units.extend(narrow_chats(chats, changed.as_ref(), range, &[]));
    }
    render_units.extend(narrow_contacts(&mut friends, changed.as_ref(), range));
    let page_units: RenderUnits = pages::Unread::of(&page_files, &tables)
        .iter()
        .map(|p| p.unit(&owner))
        .collect();
    let (wanted, emptied) = narrow_units(&page_units, changed.as_ref(), range);
    render_units.extend(emptied);
    let page_rows = page_files
        .iter()
        .filter(|f| wanted.as_ref().is_none_or(|w| w.contains(&f.unit_key())))
        .filter_map(|f| Some((f.table.clone(), tables.get(&f.table)?.clone())))
        .collect();
    Ok(Loaded {
        posts,
        albums,
        comments,
        reactions,
        conversations,
        friends,
        lists_people,
        places,
        owner,
        page_files,
        page_rows,
        render_units,
        head: pin.commit().to_string(),
    })
}

fn render_loaded(
    db: &RawDb,
    loaded: Loaded,
    source: &Source<'_>,
    progress: &Progress,
    on_doc: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<Outcome> {
    let mut outcome = Outcome {
        render_units: loaded.render_units,
        new_head: Some(loaded.head),
        not_read: Vec::new(),
        lists_people: loaded.lists_people,
        places: loaded.places,
        folders: pages::folders(source.name, &loaded.page_files),
    };
    let projection = |_: &NormalizedChat| MEDIA_PROJECTION;
    let blobs = ChatBlobs::new(db.pool(), db.cas(), &projection);
    let blob_step = datalib_etl::blob_cas::step_of_tree(source.raw_dir);
    for (profile, chats) in [
        (posts_profile(), &loaded.posts),
        (albums_profile(), &loaded.albums),
        (comments_profile(), &loaded.comments),
        (reactions_profile(), &loaded.reactions),
        (messenger_profile(), &loaded.conversations),
    ] {
        let mut renderer = ChatRenderer::new(
            &profile,
            source.name,
            &blob_step,
            chats.iter().map(|c| c.render_units.len()).sum(),
            progress,
            &mut *on_doc,
        );
        render_batched(&mut renderer, chats, &blobs, source.blob_bytes)
            .with_context(|| format!("render {}", profile.chat_kind))?;
        outcome.render_units.extend(renderer.finish().render_units);
    }
    let s = contact_render_all(
        &friends_profile(),
        &loaded.friends,
        source.name,
        progress,
        on_doc,
    )
    .context("render friends")?;
    outcome.render_units.extend(s.render_units);

    let unread = pages::Unread::of(&loaded.page_files, &loaded.page_rows);
    let media = pages::Media {
        step: &blob_step,
        held: block_on(pages::held_media(db.pool(), &unread))?,
    };
    for document in pages::documents(&loaded.owner, &unread, &media, &mut outcome.render_units) {
        on_doc(document)?;
    }
    Ok(outcome)
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}

/// Keep the chats this run has to render — the driver's stale set plus
/// every chat a changed row maps to — and name each of those keys with
/// nothing first, so a stale chat whose rows are gone loses its
/// documents. `None` from either side renders everything.
/// A change to a row of any `as_one` table renders every chat again:
/// those tables decide something across all of them.
fn narrow_chats(
    chats: &mut Vec<NormalizedChat>,
    changed: Option<&HashMap<String, HashSet<String>>>,
    range: RawRange<'_>,
    as_one: &[&str],
) -> RenderUnits {
    let forward = changed.map(|changed| {
        let all = as_one
            .iter()
            .any(|t| changed.get(*t).is_some_and(|ids| !ids.is_empty()));
        chats
            .iter()
            .filter(|c| all || touched(&c.inputs, changed))
            .map(|c| c.id.clone())
            .collect::<HashSet<String>>()
    });
    let render = range.narrow(forward.as_ref());
    if let Some(render) = &render {
        chats.retain(|c| render.contains(&c.id));
    }
    empty_render_units(render)
}

fn narrow_contacts(
    contacts: &mut Vec<ContactDoc>,
    changed: Option<&HashMap<String, HashSet<String>>>,
    range: RawRange<'_>,
) -> RenderUnits {
    let forward = changed.map(|changed| {
        contacts
            .iter()
            .filter(|c| touched(&c.inputs, changed))
            .map(|c| c.doc_uuid.clone())
            .collect::<HashSet<String>>()
    });
    let render = range.narrow(forward.as_ref());
    if let Some(render) = &render {
        contacts.retain(|c| render.contains(&c.doc_uuid));
    }
    empty_render_units(render)
}

/// The keys of the `units` this run has to render, every one of them for
/// `None`, and each named with nothing first, as `narrow_chats` does.
fn narrow_units(
    units: &[RenderUnit],
    changed: Option<&HashMap<String, HashSet<String>>>,
    range: RawRange<'_>,
) -> (Option<HashSet<String>>, RenderUnits) {
    let forward = changed.map(|changed| {
        let changed = units.iter().filter(|u| touched(&u.inputs, changed));
        changed.map(|u| u.key.clone()).collect::<HashSet<String>>()
    });
    let render = range.narrow(forward.as_ref());
    (render.clone(), empty_render_units(render))
}

fn touched(inputs: &[Input], changed: &HashMap<String, HashSet<String>>) -> bool {
    inputs
        .iter()
        .any(|i| changed.get(&i.table).is_some_and(|ids| ids.contains(&i.id)))
}

fn empty_render_units(render: Option<HashSet<String>>) -> RenderUnits {
    let mut keys: Vec<String> = render.into_iter().flatten().collect();
    keys.sort();
    keys.into_iter()
        .map(|key| RenderUnit {
            key,
            inputs: Vec::new(),
        })
        .collect()
}

struct FacebookRender;

#[async_trait]
impl SourceRender for FacebookRender {
    const PROVIDER: &'static str = "facebook";

    fn render_version(&self) -> u32 {
        RENDER_VERSION
    }

    fn render_params(&self) -> serde_json::Value {
        datalib_etl_chat_common::render::layout_params()
    }

    fn nodes_of_record(&self, source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
        if table != MediaBlobRow::TABLE {
            return Vec::new();
        }
        let Some(record) = MediaBlobRow::owner_id_of(id) else {
            return Vec::new();
        };
        vec![
            crate::ids::post(source_id, record).into(),
            crate::ids::album(source_id, record).into(),
            NodeName::Upstream(crate::ids::KIND_MESSAGE, record.to_string()),
            NodeName::Upstream(crate::ids::KIND_COMMENT, record.to_string()),
        ]
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String> {
        let mut on_doc = |md| ctx.emit_doc(md);
        let source = Source {
            raw_dir: raw_path,
            name: ctx.name,
            range: ctx.raw_range(),
            blob_bytes: ctx.page_size.bytes,
        };
        let outcome =
            render_source(&source, ctx.progress, &mut on_doc).context("facebook render")?;
        ctx.emit_containers(
            &Containers {
                render_unit_key: PEOPLE_RENDER_UNIT,
                reads: &[FRIENDS_TABLE],
                provider: Provider::Facebook,
                source_label: crate::common::SOURCE_LABEL,
                render_version: RENDER_VERSION,
            },
            || {
                Ok(outcome
                    .lists_people
                    .then(|| people_node(ctx.name, crate::ids::people(ctx.name).uuid))
                    .into_iter()
                    .collect())
            },
        )?;
        ctx.emit_containers(
            &Containers {
                render_unit_key: PLACES_RENDER_UNIT,
                reads: &[
                    MESSENGER_THREADS_TABLE,
                    GROUP_POSTS_TABLE,
                    GROUPS_JOINED_TABLE,
                ],
                provider: Provider::Facebook,
                source_label: crate::common::SOURCE_LABEL,
                render_version: RENDER_VERSION,
            },
            || Ok(outcome.places.clone()),
        )?;
        ctx.emit_containers(
            &Containers {
                render_unit_key: FOLDERS_RENDER_UNIT,
                reads: &[INGESTED_FILES_TABLE],
                provider: Provider::Facebook,
                source_label: crate::common::SOURCE_LABEL,
                render_version: RENDER_VERSION,
            },
            || Ok(outcome.folders.clone()),
        )?;
        // Every render unit looked at, named first with nothing and then, for
        // the rendered ones, with what they read — in that order, so a
        // render unit no feed rendered ends declared with nothing and its
        // documents go.
        let not_read: Vec<_> = tables_not_read_row(ctx.name, &outcome.not_read)
            .into_iter()
            .collect();
        ctx.report_entity_problems(&ReadScope::Whole(vec![not_read::SCOPE]), &not_read)?;
        ctx.finish(&outcome.render_units, outcome.new_head.as_deref())?;
        Ok("rendered".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use datalib_sql::{test_sql_id, Sql};
    fn render(raw: &Path) -> Result<Outcome> {
        let source = Source {
            raw_dir: raw,
            name: "facebook",
            range: RawRange {
                cursor: None,
                pin: None,
                stale: None,
            },
            blob_bytes: 1,
        };
        render_source(&source, &Progress::noop(), &mut |_| Ok(()))
    }

    /// A table that fails to load must not read as one the export did not
    /// carry: its documents would be rendered from nothing and the
    /// render's sweep would delete them, with the step reporting success.
    /// Only a table that does not exist is "no rows".
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_table_that_will_not_load_fails_the_render() {
        let d = tempfile::tempdir().unwrap();
        let raw = d.path();
        let db = RawDb::open(&db_path_for(raw)).await.unwrap();
        datalib_etl::doltlite_raw::commit_run(db.pool(), "an export with no posts")
            .await
            .unwrap();
        db.close().await;
        assert!(
            render(raw).is_ok(),
            "a table the export did not carry is no rows"
        );

        let db = RawDb::open(&db_path_for(raw)).await.unwrap();
        Sql::dynamic(
            test_sql_id!(),
            format!("CREATE TABLE {POSTS_TABLE} (id TEXT PRIMARY KEY)"),
        )
        .query()
        .execute(db.pool())
        .await
        .unwrap();
        Sql::dynamic(
            test_sql_id!(),
            format!("INSERT INTO {POSTS_TABLE} (id) VALUES ('p1')"),
        )
        .query()
        .execute(db.pool())
        .await
        .unwrap();
        datalib_etl::doltlite_raw::commit_run(db.pool(), "a posts table it cannot read")
            .await
            .unwrap();
        db.close().await;
        assert!(render(raw).is_err());
    }

    #[test]
    fn owner_is_the_email_then_the_name() {
        let rows = vec![(
            "p1".to_string(),
            json!({"profile_v2": {
                "name": {"full_name": "Jean-Luc Picard"},
                "emails": {"emails": ["picard@enterprise.starfleet"]},
            }}),
        )];
        let owner = Owner::from_profile("fb", &rows);
        assert_eq!(owner.name, "Jean-Luc Picard");
        assert_eq!(
            owner.account.as_deref(),
            Some("picard@enterprise.starfleet")
        );
        assert_eq!(owner.inputs.len(), 1);
        assert_eq!(owner.inputs[0].table, PROFILE_TABLE);

        let no_email = vec![(
            "p1".to_string(),
            json!({"profile_v2": {"name": {"full_name": "Data"}, "emails": {"emails": []}}}),
        )];
        assert_eq!(
            Owner::from_profile("fb", &no_email).account.as_deref(),
            Some("Data")
        );
        let none = Owner::from_profile("fb", &[]);
        assert_eq!(none.name, "Me");
        assert_eq!(none.account, None);
    }
}
