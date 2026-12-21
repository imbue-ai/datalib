//! The files of the export no feed draws, as a page each: every record of
//! the file is a node on it, its fields beside their names (`facts`), under
//! the folder of the export the file is in.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::bulk::BulkUpsertable as _;
use datalib_etl_doc_common::record_page::{self, Node, Page, PageSource};
use datalib_etl_doc_common::{Block, Inline, Marks};
use datalib_etl_facebook::ingest::schema_raw::{MediaBlobRow, CHUNK_SCOPE};
use datalib_etl_render::blocks;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{Inputs, RenderUnit, RenderUnits};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::kinds::Kind;
use datalib_schema::providers::Provider;
use datalib_schema::row_images::RowImage;
use datalib_sql::sql;
use datalib_time::record_stamp_from_unix_millis_at;
use serde_json::Value;
use sqlx::SqlitePool;

use crate::common::{
    first_line, label_value, mime_for, str_field, strip_mentions, truncate, ts_ms, RENDER_VERSION,
    SOURCE_LABEL,
};
use crate::facts::{in_words, media_uri, Facts};
use crate::ids;
use crate::kinds;
use crate::processor::Owner;

/// What a page is made of: every file in these folders, and the named ones
/// of the folder that also holds what signs in to the account. A file in
/// neither has no page, and the render's list of unread tables names it.
const FOLDERS: &[&str] = &[
    "ads_information",
    "apps_and_websites_off_of_facebook",
    "connections",
    "logged_information",
    "personal_information",
    "preferences",
    YOUR_ACTIVITY,
];
const SECURITY_FOLDER: &str = "security_and_login_information";
const SECURITY_FILES: &[&str] = &[
    "account_activity",
    "email_address_verifications",
    "information_about_your_last_login",
    "ip_address_activity",
    "logins_and_logouts",
    "record_details",
    "registration_information",
    "two-factor_authentication",
    "where_you're_logged_in",
    "your_facebook_activity_history",
    "your_profile_confirmation_information",
];

/// What is in this folder is the account's own doing.
const YOUR_ACTIVITY: &str = "your_facebook_activity";

/// What a file holds, where its name does not say.
const EXPLAINED: &[(&str, &str)] = &[
    ("account_activity", "What was done on this account, and the device and address it was done from."),
    ("ad_preferences", "What Facebook lets this account choose about the ads it is shown."),
    ("ads_viewed", "Ads this account was shown."),
    ("advertisers_using_your_activity_or_information", "Advertisers who gave Facebook a list of people, or a page's visitors, that this account is on."),
    ("age_group_prediction", "The age Facebook guesses the account's owner to be."),
    ("cities_you_have_checked_into", "Cities this account has checked in to."),
    ("consent_history", "Each time this account was asked to agree to something, and what it answered."),
    ("detected_hardware", "What Facebook read of the computers this account was used on."),
    ("device_navigation_bar_information", "The tabs of the app's navigation bar on each device."),
    ("emails_we_sent_you", "Emails Facebook sent to this account."),
    ("locations_of_interest", "Places Facebook guesses this account is interested in."),
    ("notifications", "Notifications Facebook sent to this account."),
    ("people_you_may_know", "People Facebook suggests as friends."),
    ("places_you_have_been_tagged_in", "Places this account's posts and photos are tagged with."),
    ("predicted_languages", "Languages Facebook guesses this account reads."),
    ("primary_location", "Where Facebook takes this account to be."),
    ("profile_information", "What the profile says of the account's owner."),
    ("profile_update_history", "Each change to the profile."),
    ("profile_visits", "Profiles this account looked at."),
    ("record_details", "Checks and changes made to the account, and the session each was made in."),
    ("reduce", "What this account asked to see less of."),
    ("suggested_friends", "Friend suggestions, and when each was sent."),
    ("time_spent_on_facebook", "When this account had Facebook open."),
    ("travel", "Places the profile lists as visited."),
    ("unfollowed_profiles", "People this account stopped following."),
    ("where_you're_logged_in", "Devices signed in to this account when the export was made."),
    ("your_activity_off_meta_technologies", "What other businesses' sites and apps told Meta this account did there."),
    ("your_information_download_requests", "Each time a copy of this account's information was asked for."),
    ("your_post_audiences", "Lists of people a post can be shown to."),
    ("your_search_history", "What this account searched Facebook for."),
    ("your_uncategorized_photos", "Photos in no album."),
    ("your_videos", "Videos this account posted."),
];

/// A file a page is made of: its table, and its path in the export without
/// the number of a part and the extension.
#[derive(Debug, Clone, PartialEq)]
pub struct PageFile {
    pub table: String,
    folder: String,
    path: String,
}

impl PageFile {
    /// `None` for a file no page is made of.
    fn of(table: &str, rel: &str) -> Option<Self> {
        let path = rel.strip_suffix(".json").unwrap_or(rel);
        let path = match path.rsplit_once('_') {
            Some((head, part)) if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) => {
                head
            }
            _ => path,
        };
        let (folder, _) = path.split_once('/')?;
        let file = PageFile {
            table: table.to_string(),
            folder: folder.to_string(),
            path: path.to_string(),
        };
        let allowed = FOLDERS.contains(&folder)
            || (folder == SECURITY_FOLDER && SECURITY_FILES.contains(&file.stem()));
        allowed.then_some(file)
    }

    fn stem(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub fn unit_key(&self) -> String {
        format!("page:{}", self.table)
    }
}

/// The files a page is made of, of every file the store was read from but
/// those of the `drawn` tables.
pub async fn page_files(pool: &SqlitePool, drawn: &[&str]) -> Result<Vec<PageFile>> {
    let files: Vec<(String, String)> = sql!(
        "facebook_render.list_export_files",
        "SELECT scope, min(rel_path) FROM ingested_files GROUP BY scope ORDER BY scope"
    )
    .query_as()
    .fetch_all(pool)
    .await
    .context("list the export's files")?;
    let tables = files
        .iter()
        .filter_map(|(scope, rel)| Some((scope.strip_prefix(CHUNK_SCOPE)?, rel)));
    Ok(tables
        .filter(|(table, _)| !drawn.contains(table))
        .filter_map(|(table, rel)| PageFile::of(table, rel))
        .collect())
}

/// The folders of the export `files` are in, each a node.
pub fn folders(source_id: &str, files: &[PageFile]) -> Vec<DataNodeRow> {
    let mut names: Vec<&str> = files.iter().map(|f| f.folder.as_str()).collect();
    names.sort();
    names.dedup();
    names.into_iter().map(|n| folder(source_id, n)).collect()
}

fn folder(source_id: &str, name: &str) -> DataNodeRow {
    let id = ids::folder(source_id, name);
    DataNodeRow::new(id.uuid, source_id, kinds::FACEBOOK_EXPORT_FOLDER)
        .named(Some(in_words(name)))
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
}

/// A page and the rows it reads, before its media is looked up.
pub struct Unread<'a> {
    file: &'a PageFile,
    rows: &'a [(String, Value)],
}

impl<'a> Unread<'a> {
    pub fn of(
        files: &'a [PageFile],
        rows: &'a HashMap<String, Vec<(String, Value)>>,
    ) -> Vec<Unread<'a>> {
        let with_rows = files.iter().filter_map(|file| {
            let rows = rows.get(&file.table)?.as_slice();
            (!rows.is_empty()).then_some(Unread { file, rows })
        });
        with_rows.collect()
    }

    /// What the page reads: its records, the owner it is written under, and
    /// each file its records name, there or not.
    pub fn unit(&self, owner: &Owner) -> RenderUnit {
        let inputs = Inputs::default();
        for input in &owner.inputs {
            inputs.read(&input.table, &input.id);
        }
        for (row_id, v) in self.rows {
            inputs.read(&self.file.table, row_id);
            for uri in uris_of(v) {
                inputs.read(MediaBlobRow::TABLE, &MediaBlobRow::pk_recipe(row_id, uri));
            }
        }
        RenderUnit {
            key: self.file.unit_key(),
            inputs: inputs.declared(),
        }
    }

    fn uris(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.rows.iter().flat_map(|(_, v)| uris_of(v))
    }
}

fn uris_of(record: &Value) -> Vec<&str> {
    let media = Facts::of(record, &[]).media;
    media.into_iter().filter_map(media_uri).collect()
}

/// The BLAKE3 of every held file `pages` name, by its path in the export.
pub async fn held_media(
    pool: &SqlitePool,
    pages: &[Unread<'_>],
) -> Result<HashMap<String, String>> {
    let uris: HashSet<&str> = pages.iter().flat_map(|p| p.uris()).collect();
    let rows: Vec<(String, String)> = sql!(
        "facebook_render.find_media_of_pages",
        "SELECT DISTINCT name, blake3 FROM media_blobs INDEXED BY media_blobs_by_name \
         WHERE name IN (SELECT value FROM json_each(?)) AND blake3 IS NOT NULL"
    )
    .query_as()
    .bind(serde_json::to_string(&uris)?)
    .fetch_all(pool)
    .await
    .context("find the media of the pages")?;
    Ok(rows.into_iter().collect())
}

/// The files the pages show, and the step whose blob store keeps them.
pub struct Media<'a> {
    pub step: &'a str,
    pub held: HashMap<String, String>,
}

pub fn documents(
    owner: &Owner,
    pages: &[Unread<'_>],
    media: &Media<'_>,
    units: &mut RenderUnits,
) -> Vec<RenderedDocument> {
    let source = PageSource {
        source_id: &owner.source_id,
        provider: Provider::Facebook,
        source_label: SOURCE_LABEL,
        render_version: RENDER_VERSION,
    };
    pages
        .iter()
        .map(|unread| {
            let unit = unread.unit(owner);
            let folder = folder(&owner.source_id, &unread.file.folder);
            let page = page(owner, unread, media);
            let document = record_page::rendered(source, &folder, &unit.key, page);
            units.push(unit);
            document
        })
        .collect()
}

fn page(owner: &Owner, unread: &Unread<'_>, media: &Media<'_>) -> Page {
    let file = unread.file;
    let mut records: Vec<Record<'_>> = unread.rows.iter().map(|(_, v)| Record::of(v)).collect();
    // The export's own order is not kept, and the rows come by an id that
    // is a hash: newest first, then by name.
    records.sort_by_cached_key(|r| {
        let newest = std::cmp::Reverse(r.at_ms);
        (newest, r.name.clone(), r.v.to_string())
    });
    let mut alike: BTreeMap<(Option<i64>, String), usize> = BTreeMap::new();
    let leaves_out = records.iter().any(|r| Facts::of(r.v, &[]).leaves_out);
    let mut parts: Vec<Node> = Vec::with_capacity(records.len());
    for record in records {
        let name = record.name.clone().unwrap_or_default();
        let nth = alike.entry((record.at_ms, name.clone())).or_default();
        let id = ids::page_record(&owner.source_id, &file.table, &name, *nth, record.at_ms);
        *nth += 1;
        parts.push(Node {
            by: (file.folder == YOUR_ACTIVITY).then(|| {
                let (name, handle, _) = owner.author();
                (name, handle)
            }),
            ..record.node(id, media)
        });
    }
    let stem = file.stem();
    let explained = EXPLAINED.iter().find(|(name, _)| *name == stem);
    let mut line = vec![Inline::plain(&match explained {
        Some((_, says)) => format!("{says} "),
        None => String::new(),
    })];
    line.push(Inline::plain(&match parts.len() {
        1 => "From ".to_string(),
        n => format!("{n} entries, newest first, from "),
    }));
    let code = Marks {
        code: true,
        ..Marks::default()
    };
    line.push(Inline::Text(format!("{}.json", file.path), code));
    line.push(Inline::plain(" in the export."));
    if leaves_out {
        line.push(Inline::plain(" Fields it leaves empty are not listed."));
    }

    let dates = || parts.iter().filter_map(|p| p.created_at.clone());
    let itself = Node {
        name: Some(in_words(stem)),
        created_at: dates().next_back(),
        modified_at: dates().next(),
        says: vec![Block::Para(line)],
        ..Node::new(
            ids::page(&owner.source_id, &file.table),
            kinds::FACEBOOK_EXPORT_PAGE,
        )
    };
    Page { itself, parts }
}

struct Record<'a> {
    v: &'a Value,
    at_ms: Option<i64>,
    /// The label that says its time, if one does.
    at_label: Option<&'static str>,
    name: Option<String>,
}

/// When a record was made, most telling first: a field, else a label.
const WHEN_FIELDS: &[&str] = &[
    "timestamp",
    "creation_timestamp",
    "created_timestamp",
    "verification_time",
];
const WHEN_LABELS: &[&str] = &["Time", "Visit time", "Creation time", "Created time"];

/// What a record is called: a field, else a label, else the one thing it
/// names under a section (`Place: Name`).
const NAME_FIELDS: &[&str] = &["title", "name", "text", "action", "event", "contact", "ip"];
const NAME_LABELS: &[&str] = &["Name", "Title"];
/// The sections whose `Name` is what the record is about.
const NAMED_SECTIONS: &[&str] = &["Place", "User", "Name"];

const NAME_CHARS: usize = 120;

impl<'a> Record<'a> {
    fn of(v: &'a Value) -> Self {
        let by_field = WHEN_FIELDS.iter().find_map(|key| ts_ms(v, key));
        let labelled = |l: &&'static str| Some((*l, ts_ms(label_value(v, l)?, "timestamp_value")?));
        let by_label = WHEN_LABELS.iter().find_map(labelled);
        Record {
            v,
            at_ms: by_field.or(by_label.map(|(_, at)| at)),
            at_label: by_label
                .filter(|(_, at)| by_field.is_none_or(|f| f == *at))
                .map(|(l, _)| l),
            name: name_of(v),
        }
    }

    fn node(&self, id: datalib_id::Identity, media: &Media<'_>) -> Node {
        let at = record_stamp_from_unix_millis_at(self.at_ms, None, ids::STAMP_PRECISION);
        let url = str_field(self.v, "href");
        let mut drawn = vec!["href"];
        drawn.extend(WHEN_FIELDS.iter().find(|key| ts_ms(self.v, key).is_some()));
        let mut facts = Facts::of(self.v, &drawn);
        // What the heading and the time under it say already.
        facts.facts.retain(|f| match f.said.as_slice() {
            [Inline::Text(said, _)] => Some(said) != self.name.as_ref(),
            [Inline::Time(_)] => Some(f.name.as_str()) != self.at_label,
            _ => true,
        });
        let mut says: Vec<Block> = Vec::new();
        says.extend(at.clone().map(|at| Block::Para(vec![Inline::Time(at)])));
        let mut images = Vec::new();
        for file in std::mem::take(&mut facts.media) {
            says.extend(file_drawn(file, &id.uuid, media, &mut images));
        }
        says.extend(facts.drawn());
        Node {
            name: self.name.clone(),
            url: url.map(str::to_string),
            created_at: at,
            says,
            images,
            ..Node::new(id, self.kind())
        }
    }

    /// A photo or a video, where that is what the record is.
    fn kind(&self) -> Kind {
        let mime = media_uri(self.v).and_then(mime_for).unwrap_or_default();
        match mime.split('/').next() {
            Some("image") => kinds::FACEBOOK_PHOTO,
            Some("video") => kinds::FACEBOOK_VIDEO,
            _ => kinds::FACEBOOK_EXPORT_RECORD,
        }
    }
}

fn name_of(v: &Value) -> Option<String> {
    let field = NAME_FIELDS.iter().find_map(|key| str_field(v, key));
    let label = || {
        let entries = NAME_LABELS.iter().filter_map(|l| label_value(v, l));
        entries.filter_map(|lv| str_field(lv, "value")).next()
    };
    let named = field.or_else(label).map(str::to_string);
    let named = named.or_else(|| {
        let facts = Facts::of(v, &[]).facts;
        let about = facts
            .into_iter()
            .find(|f| NAMED_SECTIONS.contains(&f.name.as_str()))?;
        match about.said.as_slice() {
            [Inline::Text(said, _)] => Some(said.clone()),
            _ => None,
        }
    });
    named.map(|name| shortened(&name))
}

fn shortened(name: &str) -> String {
    truncate(first_line(&strip_mentions(name)), NAME_CHARS)
}

/// A picture, a player for a video, or a link to any other file.
fn file_drawn(
    file: &Value,
    row_uuid: &str,
    media: &Media<'_>,
    images: &mut Vec<RowImage>,
) -> Vec<Block> {
    let Some(uri) = media_uri(file) else {
        return Vec::new();
    };
    let name = uri.rsplit('/').next().unwrap_or(uri);
    let Some(blake3) = media.held.get(uri) else {
        return vec![Block::Para(vec![Inline::plain(&format!(
            "{name} (not in the export)"
        ))])];
    };
    let src = datalib_blob_store::ref_address(media.step, MediaBlobRow::TABLE, uri);
    let mime = mime_for(uri).unwrap_or_default();
    let link = Block::Para(vec![record_page::linked(name, &src)]);
    match mime.split('/').next() {
        Some("image") => {
            images.push(RowImage {
                row_uuid: row_uuid.to_string(),
                blake3: blake3.clone(),
                blob_step: media.step.to_string(),
                part_of: None,
            });
            let alt = str_field(file, "description").unwrap_or(name);
            vec![Block::Para(vec![Inline::Image {
                alt: strip_mentions(alt),
                src: Some(src),
            }])]
        }
        Some(tag @ ("video" | "audio")) => {
            let player = blocks::element(tag, &[("controls", ""), ("src", &src)], Vec::new());
            vec![Block::Page(player), link]
        }
        _ => vec![link],
    }
}
