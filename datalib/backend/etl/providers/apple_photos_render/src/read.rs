//! Read a mirrored library at one commit: the albums, keywords and people
//! a photo is filed under, read whole once a pass, then a page of assets
//! at a time with everything render shows of each. Photos keeps one
//! asset's facts in several Core Data tables that name it by `Z_PK`; a
//! page reads each by the index the raw store keeps on that column
//! (`apple_photos/src/schema_raw.rs`). The two join tables' names carry
//! Core Data's entity numbers, which differ between macOS versions, so
//! they are found by their shape ([`JoinTables`]) and read whole.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{bail, Context, Result};
use regex::Regex;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use datalib_etl::doltlite_raw::{changed_column, key_text_sql, keys_by, quote_ident};
use datalib_etl_photo_common::pass::changed_owners;
use datalib_etl_render::inputs::Input;
use datalib_etl_render::pages::KeyColumn;
use datalib_photo_schema::Rect;
use datalib_sql::{sql, sql_id, Sql};

/// The tables the containers are read from, whole: a change to any one
/// emits every container again.
const CONTAINER_TABLES: &[&str] = &["ZGENERICALBUM", "ZKEYWORD", "ZPERSON"];

/// A photo's render unit key, and the index a pass that renders every
/// photo walks it by.
pub const ASSET_KEY: KeyColumn = KeyColumn {
    table: "ZASSET",
    column: "ZUUID",
    index: "zasset_by_uuid",
};

/// `ZGENERICALBUM.ZKIND` values Photos lists in its sidebar. Every other
/// kind (an import, a system album such as Recently Deleted) is Photos'
/// own bookkeeping and files nothing here.
pub mod album_kind {
    /// The untitled folder every top-level album and folder sits in.
    pub const TOP: i64 = 3999;
    pub const FOLDER: i64 = 4000;
    pub const ALBUM: i64 = 2;
    pub const SHARED_ALBUM: i64 = 1505;
    pub const SMART_ALBUM: i64 = 1507;
}

/// `ZASSET.ZKIND` for a video; every other kind is a photo.
const VIDEO_KIND: i64 = 1;

/// What a pass reads once, whole, and the page of assets it is on.
#[derive(Debug, Clone, Default)]
pub struct Library {
    /// By `Z_PK`, the page's assets not in Recently Deleted.
    pub assets: BTreeMap<i64, AssetRow>,
    /// The uuids of the page's assets in Recently Deleted, which Photos no
    /// longer shows.
    pub in_trash: Vec<String>,
    /// By `Z_PK`: the folders and albums Photos lists, empty ones too.
    pub albums: BTreeMap<i64, Album>,
    /// By `Z_PK`.
    pub keywords: BTreeMap<i64, Keyword>,
    /// By `Z_PK`: the people someone has named.
    pub people: BTreeMap<i64, Person>,
    pub joins: JoinTables,
    /// The tables the mirror holds.
    pub(crate) tables: HashSet<String>,
    /// Each attributes row's keyword `Z_PK`s, from the keyword join.
    pub(crate) keywords_of: HashMap<i64, Vec<i64>>,
    /// Each asset's album `Z_PK`s, from the album join.
    pub(crate) albums_of: HashMap<i64, Vec<i64>>,
    /// What a row of `ZKEYWORD`, `ZGENERICALBUM` and `ZPERSON` is declared
    /// by, by its `Z_PK`, every row whether render shows it or not.
    pub(crate) keyword_keys: HashMap<i64, String>,
    pub(crate) album_keys: HashMap<i64, String>,
    pub(crate) person_keys: HashMap<i64, String>,
    /// `ZASSET`'s key as SQL over the alias `t`.
    pub(crate) asset_key: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AssetRow {
    pub z_pk: i64,
    pub uuid: String,
    pub video: bool,
    pub favorite: bool,
    /// Seconds since 2001-01-01 UTC.
    pub created: Option<f64>,
    pub modified: Option<f64>,
    /// Seconds east of UTC on the clock it was taken on.
    pub time_zone_offset: Option<i32>,
    pub duration: Option<f64>,
    /// `-180` in both where Photos has no location.
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    /// The one-character folder under `originals/` its file is in.
    pub directory: String,
    /// The file's name under `originals/`: its uuid and extension.
    pub file_name: String,
    /// The name it had when it was imported.
    pub original_file_name: Option<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
    /// The original file's size.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The size of the picture Photos shows, which its faces are placed on.
    pub shown_size: Option<(f64, f64)>,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens: Option<String>,
    pub iso: Option<f64>,
    pub aperture: Option<f64>,
    pub shutter_seconds: Option<f64>,
    pub focal_length_mm: Option<f64>,
    /// Keyword `Z_PK`s, sorted.
    pub keywords: Vec<i64>,
    /// Album `Z_PK`s of the albums Photos lists, sorted.
    pub albums: Vec<i64>,
    /// The named people in it, by `Z_PK`, each once.
    pub people: BTreeMap<i64, InPhoto>,
    /// The rows it was built from that it declares: its own `ZASSET` row
    /// and each keyword, album and person row it names, shown or not. Its
    /// other rows are found through the column naming it
    /// ([`changed_assets`]).
    pub inputs: Vec<Input>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Album {
    pub uuid: String,
    pub kind: i64,
    pub title: Option<String>,
    /// The folder it is in; `None` for one at the top.
    pub parent: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Keyword {
    pub uuid: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Person {
    pub uuid: String,
    pub name: String,
}

/// Where one person is in one photo.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InPhoto {
    /// `None` where Photos found the person by their body alone.
    pub face: Option<Rect>,
}

/// The join tables, found by shape: `Z_<n>KEYWORDS` pairs an asset's
/// attributes row with a keyword, `Z_<n>ASSETS` an album with an asset.
/// `None` where the mirror holds no such table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JoinTables {
    pub keywords: Option<Join>,
    pub albums: Option<Join>,
}

/// A two-column join table: its name, and the column naming each side.
#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    pub table: String,
    pub left: String,
    pub right: String,
}

impl JoinTables {
    /// The join tables' names, for the render's inputs.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        [&self.keywords, &self.albums]
            .into_iter()
            .flatten()
            .map(|j| j.table.as_str())
    }

    /// Picks each join table out of the mirror's tables and their columns: the one
    /// table named `Z_<n>KEYWORDS` with a `Z_<n>ASSETATTRIBUTES` column,
    /// and the one named `Z_<n>ASSETS` with a `Z_<n>ALBUMS` column. Two
    /// candidates for one, or one missing a side, is refused: the shape
    /// is not one this was written against.
    pub fn find(schema: &HashMap<String, Vec<String>>) -> Result<Self> {
        Ok(JoinTables {
            keywords: Self::one(
                schema,
                r"^Z_\d+KEYWORDS$",
                r"Z_\d+ASSETATTRIBUTES",
                r"Z_\d+KEYWORDS",
            )?,
            albums: Self::one(schema, r"^Z_\d+ASSETS$", r"Z_\d+ALBUMS", r"Z_\d+ASSETS")?,
        })
    }

    fn one(
        schema: &HashMap<String, Vec<String>>,
        table: &str,
        left: &str,
        right: &str,
    ) -> Result<Option<Join>> {
        let table_re = Regex::new(table).expect("a fixed pattern");
        let column = |pattern: &str, columns: &[String]| -> Option<String> {
            let re = Regex::new(&format!("^{pattern}$")).expect("a fixed pattern");
            match columns
                .iter()
                .filter(|c| re.is_match(c))
                .collect::<Vec<_>>()
                .as_slice()
            {
                [one] => Some(one.to_string()),
                _ => None,
            }
        };
        let mut joins: Vec<Join> = Vec::new();
        for (name, columns) in schema.iter().filter(|(n, _)| table_re.is_match(n)) {
            let Some(l) = column(left, columns) else {
                continue;
            };
            let Some(r) = column(right, columns) else {
                bail!("{name} has a {l} column but no one column matching {right}: {columns:?}");
            };
            joins.push(Join {
                table: name.clone(),
                left: l,
                right: r,
            });
        }
        match joins.len() {
            0 | 1 => Ok(joins.pop()),
            _ => bail!(
                "more than one table looks like the join {table}: {:?}",
                joins.iter().map(|j| &j.table).collect::<Vec<_>>()
            ),
        }
    }
}

/// What every page reads: the albums, keywords and people, the two join
/// tables, and what each of their rows is declared by.
pub async fn load_library(pool: &SqlitePool) -> Result<Library> {
    let schema = table_columns(pool).await?;
    for table in ["ZASSET", "ZADDITIONALASSETATTRIBUTES"] {
        if !schema.contains_key(table) {
            bail!("the mirror holds no {table}, which every Photos library has");
        }
    }
    let mut lib = Library {
        joins: JoinTables::find(&schema)?,
        asset_key: key_text_sql(pool, "ZASSET", "t").await?,
        tables: schema.into_keys().collect(),
        ..Library::default()
    };
    if lib.has("ZKEYWORD") {
        lib.keywords = load_keywords(pool).await?;
        lib.keyword_keys = keys_by(pool, "ZKEYWORD", "Z_PK").await?;
        if let Some(join) = &lib.joins.keywords {
            for (attributes, keyword) in join_pairs(pool, join).await? {
                lib.keywords_of.entry(attributes).or_default().push(keyword);
            }
        }
    }
    if lib.has("ZGENERICALBUM") {
        lib.albums = load_albums(pool).await?;
        lib.album_keys = keys_by(pool, "ZGENERICALBUM", "Z_PK").await?;
        if let Some(join) = &lib.joins.albums {
            for (album, asset) in join_pairs(pool, join).await? {
                lib.albums_of.entry(asset).or_default().push(album);
            }
        }
    }
    if lib.has("ZPERSON") {
        lib.people = load_people(pool).await?;
        lib.person_keys = keys_by(pool, "ZPERSON", "Z_PK").await?;
    }
    Ok(lib)
}

impl Library {
    /// The container tables this library holds. The driver cannot diff a
    /// table the store lacks, so declaring one makes every render a full
    /// one.
    pub fn container_tables(&self) -> Vec<&'static str> {
        CONTAINER_TABLES
            .iter()
            .copied()
            .filter(|t| self.tables.contains(*t))
            .collect()
    }

    fn has(&self, table: &str) -> bool {
        self.tables.contains(table)
    }

    /// An album Photos lists as one, not a folder: what a photo is in.
    fn lists(&self, album: i64) -> bool {
        self.albums
            .get(&album)
            .is_some_and(|a| a.kind != album_kind::TOP && a.kind != album_kind::FOLDER)
    }

    /// The albums and folders from `album` up, by `Z_PK`, as far as each
    /// is listed: the rows a photo in it shows.
    fn album_and_folders(&self, album: i64) -> Vec<i64> {
        let mut out = vec![album];
        let mut at = self.albums.get(&album).and_then(|a| a.parent);
        while let Some(pk) = at.filter(|pk| !out.contains(pk)) {
            out.push(pk);
            at = self.albums.get(&pk).and_then(|a| a.parent);
        }
        out
    }
}

/// The assets `uuids` names, each with everything render shows of it,
/// in place of the page before. A uuid no row holds is left out.
pub async fn load_page(pool: &SqlitePool, lib: &mut Library, uuids: &[String]) -> Result<()> {
    let (mut assets, in_trash) = load_assets(pool, &lib.asset_key, uuids).await?;
    let attributes = load_attributes(pool, &mut assets).await?;
    if lib.has("ZASSETDESCRIPTION") {
        load_captions(pool, &mut assets, &attributes).await?;
    }
    if lib.has("ZEXTENDEDATTRIBUTES") {
        load_exif(pool, &mut assets).await?;
    }
    for (attributes, asset) in &attributes {
        let Some(asset) = assets.get_mut(asset) else {
            continue;
        };
        for &keyword in lib.keywords_of.get(attributes).into_iter().flatten() {
            declare(asset, "ZKEYWORD", lib.keyword_keys.get(&keyword));
            if lib.keywords.contains_key(&keyword) {
                asset.keywords.push(keyword);
            }
        }
    }
    for asset in assets.values_mut() {
        for &album in lib.albums_of.get(&asset.z_pk).into_iter().flatten() {
            for pk in lib.album_and_folders(album) {
                declare(asset, "ZGENERICALBUM", lib.album_keys.get(&pk));
            }
            if lib.lists(album) {
                asset.albums.push(album);
            }
        }
    }
    if lib.has("ZPERSON") && lib.has("ZDETECTEDFACE") {
        for found in load_faces(pool, &assets).await? {
            let Some(asset) = assets.get_mut(&found.asset) else {
                continue;
            };
            declare(asset, "ZPERSON", lib.person_keys.get(&found.person));
            if lib.people.contains_key(&found.person) {
                let face = asset.shown_size.and_then(|shown| face_rect(&found, shown));
                let person = asset.people.entry(found.person).or_default();
                person.face = larger(person.face, face);
            }
        }
    }
    for asset in assets.values_mut() {
        for ids in [&mut asset.keywords, &mut asset.albums] {
            ids.sort();
            ids.dedup();
        }
        asset
            .inputs
            .sort_by(|a, b| (&a.table, &a.id).cmp(&(&b.table, &b.id)));
        asset.inputs.dedup();
    }
    lib.assets = assets;
    lib.in_trash = in_trash;
    Ok(())
}

/// `asset` was built from the row of `table` whose key is `key`, when the
/// table has one by that `Z_PK`.
fn declare(asset: &mut AssetRow, table: &str, key: Option<&String>) {
    if let Some(key) = key {
        asset.inputs.push(Input::new(table, key.as_str()));
    }
}

/// The uuids of the assets a row that moved between `from` and `to`
/// belongs to: their own `ZASSET` rows, and the rows that name them by
/// `Z_PK`, directly or through their attributes row. An asset `to` no
/// longer holds is named by its own row's diff. `None` when a table
/// cannot be diffed: the pass renders every photo.
pub async fn changed_assets(
    pool: &SqlitePool,
    lib: &Library,
    from: Option<&str>,
    to: &str,
) -> Result<Option<HashSet<String>>> {
    let Some(from) = from else {
        return Ok(None);
    };
    let mut owners: Vec<(&str, &str)> = vec![
        ("ZADDITIONALASSETATTRIBUTES", "ZASSET"),
        ("ZEXTENDEDATTRIBUTES", "ZASSET"),
        ("ZDETECTEDFACE", "ZASSETFORFACE"),
    ];
    if let Some(join) = &lib.joins.albums {
        owners.push((&join.table, &join.right));
    }
    let mut attributes: Vec<(&str, &str)> = vec![("ZASSETDESCRIPTION", "ZASSETATTRIBUTES")];
    if let Some(join) = &lib.joins.keywords {
        attributes.push((&join.table, &join.left));
    }
    let (Some(mut assets), Some(attributes)) = (
        changed_owners(pool, Some(from), to, &owners).await?,
        changed_owners(pool, Some(from), to, &attributes).await?,
    ) else {
        return Ok(None);
    };
    assets.extend(
        by_ids::<i64>(
            pool,
            sql!(
                "apple_photos_render.list_assets_of_attributes",
                "SELECT CAST(ZASSET AS INTEGER) FROM ZADDITIONALASSETATTRIBUTES \
                   INDEXED BY zadditionalassetattributes_by_pk \
                  WHERE Z_PK IN (SELECT value FROM json_each(?1)) AND ZASSET IS NOT NULL"
            ),
            &attributes,
        )
        .await?,
    );
    let mut uuids: HashSet<String> = by_ids::<String>(
        pool,
        sql!(
            "apple_photos_render.list_uuids_of_assets",
            "SELECT CAST(ZUUID AS TEXT) FROM ZASSET INDEXED BY zasset_by_pk \
              WHERE Z_PK IN (SELECT value FROM json_each(?1)) AND ZUUID IS NOT NULL"
        ),
        &assets,
    )
    .await?
    .into_iter()
    .collect();
    match changed_column::<String>(pool, "ZASSET", "ZUUID", from, to).await {
        Ok(own) => uuids.extend(own),
        Err(e) => {
            tracing::warn!(from, error = %format!("{e:#}"), "ZASSET cannot be diffed; rendering every photo");
            return Ok(None);
        }
    }
    Ok(Some(uuids))
}

/// `query` with `ids` bound as one JSON array.
async fn by_ids<T>(pool: &SqlitePool, query: Sql, ids: &HashSet<i64>) -> Result<Vec<T>>
where
    T: for<'r> sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite> + Send + Unpin,
{
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = ids.iter().copied().collect();
    query
        .query_scalar::<T>()
        .bind(serde_json::to_string(&ids)?)
        .fetch_all(pool)
        .await
        .context("map changed rows to their assets")
}

/// Every table the mirror holds, with its columns in order.
async fn table_columns(pool: &SqlitePool) -> Result<HashMap<String, Vec<String>>> {
    let rows = sql!(
        "apple_photos_render.list_table_columns",
        "SELECT m.name AS tbl, c.name AS col \
           FROM sqlite_master m, pragma_table_info(m.name) c \
          WHERE m.type = 'table' \
          ORDER BY m.name, c.cid"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("list the mirror's tables")?;
    let mut tables: HashMap<String, Vec<String>> = HashMap::new();
    for r in rows {
        tables.entry(r.get("tbl")).or_default().push(r.get("col"));
    }
    Ok(tables)
}

/// The assets `uuids` names, by `Z_PK`, and the uuids of those in the
/// trash.
async fn load_assets(
    pool: &SqlitePool,
    asset_key: &str,
    uuids: &[String],
) -> Result<(BTreeMap<i64, AssetRow>, Vec<String>)> {
    // Audited: `asset_key` is built from ZASSET's own column names,
    // quoted (`key_text_sql`); the uuids are bound.
    let rows = Sql::dynamic(
        sql_id!("apple_photos_render.list_assets_of_page"),
        format!(
            "SELECT {asset_key} AS input_id, \
                    CAST(Z_PK AS INTEGER) AS pk, CAST(ZUUID AS TEXT) AS uuid, \
                    CAST(ZKIND AS INTEGER) AS kind, CAST(ZFAVORITE AS INTEGER) AS favorite, \
                    CAST(ZTRASHEDSTATE AS INTEGER) AS trashed, \
                    CAST(ZDATECREATED AS REAL) AS created, \
                    CAST(ZMODIFICATIONDATE AS REAL) AS modified, \
                    CAST(ZDURATION AS REAL) AS duration, \
                    CAST(ZLATITUDE AS REAL) AS lat, CAST(ZLONGITUDE AS REAL) AS lng, \
                    CAST(ZWIDTH AS REAL) AS shown_width, \
                    CAST(ZHEIGHT AS REAL) AS shown_height, \
                    CAST(ZDIRECTORY AS TEXT) AS directory, CAST(ZFILENAME AS TEXT) AS file_name \
               FROM ZASSET t INDEXED BY zasset_by_uuid \
              WHERE ZUUID IN (SELECT value FROM json_each(?1))"
        ),
    )
    .query()
    .bind(serde_json::to_string(uuids)?)
    .fetch_all(pool)
    .await
    .context("read ZASSET")?;
    let mut assets = BTreeMap::new();
    let mut in_trash = Vec::new();
    for r in rows {
        // The uuid as the walk hands it out, untrimmed: it is the render
        // unit's key.
        let uuid: Option<String> = r.get("uuid");
        let (Some(uuid), Some(file_name)) = (
            uuid.filter(|u| !u.trim().is_empty()),
            non_empty(r.get("file_name")),
        ) else {
            continue;
        };
        if r.get::<Option<i64>, _>("trashed").unwrap_or(0) != 0 {
            in_trash.push(uuid);
            continue;
        }
        let z_pk: i64 = r.get("pk");
        let video = r.get::<Option<i64>, _>("kind") == Some(VIDEO_KIND);
        assets.insert(
            z_pk,
            AssetRow {
                z_pk,
                uuid,
                video,
                favorite: r.get::<Option<i64>, _>("favorite").unwrap_or(0) != 0,
                created: r.get("created"),
                modified: r.get("modified"),
                duration: r
                    .get::<Option<f64>, _>("duration")
                    .filter(|d| video && *d > 0.0),
                latitude: r.get("lat"),
                longitude: r.get("lng"),
                shown_size: Option::zip(r.get("shown_width"), r.get("shown_height"))
                    .filter(|(w, h): &(f64, f64)| *w > 0.0 && *h > 0.0),
                directory: r.get::<Option<String>, _>("directory").unwrap_or_default(),
                file_name,
                inputs: vec![Input::new("ZASSET", r.get::<String, _>("input_id"))],
                ..AssetRow::default()
            },
        );
    }
    Ok((assets, in_trash))
}

/// The `Z_PK`s of `assets`, as one JSON array to bind.
fn asset_pks(assets: &BTreeMap<i64, AssetRow>) -> Result<String> {
    Ok(serde_json::to_string(&assets.keys().collect::<Vec<_>>())?)
}

/// Each asset's attributes row: its name, title, zone and size. Returns
/// the attributes row's `Z_PK` → the asset's, which the keyword join and
/// the captions are keyed by.
async fn load_attributes(
    pool: &SqlitePool,
    assets: &mut BTreeMap<i64, AssetRow>,
) -> Result<HashMap<i64, i64>> {
    let rows = sql!(
        "apple_photos_render.list_asset_attributes",
        "SELECT CAST(Z_PK AS INTEGER) AS pk, CAST(ZASSET AS INTEGER) AS asset, \
                CAST(ZORIGINALFILENAME AS TEXT) AS original_file_name, \
                CAST(ZTITLE AS TEXT) AS title, \
                CAST(ZTIMEZONEOFFSET AS INTEGER) AS offset, \
                CAST(ZORIGINALWIDTH AS INTEGER) AS width, \
                CAST(ZORIGINALHEIGHT AS INTEGER) AS height \
           FROM ZADDITIONALASSETATTRIBUTES INDEXED BY zadditionalassetattributes_by_asset \
          WHERE ZASSET IN (SELECT value FROM json_each(?1))"
    )
    .query()
    .bind(asset_pks(assets)?)
    .fetch_all(pool)
    .await
    .context("read ZADDITIONALASSETATTRIBUTES")?;
    let mut by_attributes = HashMap::new();
    for r in rows {
        let Some(asset_pk) = r.get::<Option<i64>, _>("asset") else {
            continue;
        };
        by_attributes.insert(r.get::<i64, _>("pk"), asset_pk);
        let Some(asset) = assets.get_mut(&asset_pk) else {
            continue;
        };
        asset.original_file_name = non_empty(r.get("original_file_name"));
        asset.title = non_empty(r.get("title"));
        asset.time_zone_offset = r
            .get::<Option<i64>, _>("offset")
            .and_then(|o| i32::try_from(o).ok());
        asset.width = r
            .get::<Option<i64>, _>("width")
            .and_then(|w| u32::try_from(w).ok())
            .filter(|w| *w > 0);
        asset.height = r
            .get::<Option<i64>, _>("height")
            .and_then(|h| u32::try_from(h).ok())
            .filter(|h| *h > 0);
    }
    Ok(by_attributes)
}

async fn load_captions(
    pool: &SqlitePool,
    assets: &mut BTreeMap<i64, AssetRow>,
    attributes: &HashMap<i64, i64>,
) -> Result<()> {
    let rows = sql!(
        "apple_photos_render.list_captions",
        "SELECT CAST(ZASSETATTRIBUTES AS INTEGER) AS attributes, \
                CAST(ZLONGDESCRIPTION AS TEXT) AS caption \
           FROM ZASSETDESCRIPTION INDEXED BY zassetdescription_by_attributes \
          WHERE ZASSETATTRIBUTES IN (SELECT value FROM json_each(?1))"
    )
    .query()
    .bind(serde_json::to_string(
        &attributes.keys().collect::<Vec<_>>(),
    )?)
    .fetch_all(pool)
    .await
    .context("read ZASSETDESCRIPTION")?;
    for r in rows {
        let asset = r
            .get::<Option<i64>, _>("attributes")
            .and_then(|a| attributes.get(&a))
            .and_then(|pk| assets.get_mut(pk));
        if let Some(asset) = asset {
            asset.caption = non_empty(r.get("caption"));
        }
    }
    Ok(())
}

async fn load_exif(pool: &SqlitePool, assets: &mut BTreeMap<i64, AssetRow>) -> Result<()> {
    let rows = sql!(
        "apple_photos_render.list_exif",
        "SELECT CAST(ZASSET AS INTEGER) AS asset, CAST(ZISO AS REAL) AS iso, \
                CAST(ZAPERTURE AS REAL) AS aperture, \
                CAST(ZSHUTTERSPEED AS REAL) AS shutter, \
                CAST(ZFOCALLENGTH AS REAL) AS focal, \
                CAST(ZCAMERAMAKE AS TEXT) AS make, CAST(ZCAMERAMODEL AS TEXT) AS model, \
                CAST(ZLENSMODEL AS TEXT) AS lens \
           FROM ZEXTENDEDATTRIBUTES INDEXED BY zextendedattributes_by_asset \
          WHERE ZASSET IN (SELECT value FROM json_each(?1))"
    )
    .query()
    .bind(asset_pks(assets)?)
    .fetch_all(pool)
    .await
    .context("read ZEXTENDEDATTRIBUTES")?;
    let positive = |v: Option<f64>| v.filter(|v| *v > 0.0);
    for r in rows {
        let Some(asset) = r
            .get::<Option<i64>, _>("asset")
            .and_then(|pk| assets.get_mut(&pk))
        else {
            continue;
        };
        asset.iso = positive(r.get("iso"));
        asset.aperture = positive(r.get("aperture"));
        asset.shutter_seconds = positive(r.get("shutter"));
        asset.focal_length_mm = positive(r.get("focal"));
        asset.camera_make = non_empty(r.get("make"));
        asset.camera_model = non_empty(r.get("model"));
        asset.lens = non_empty(r.get("lens"));
    }
    Ok(())
}

async fn load_keywords(pool: &SqlitePool) -> Result<BTreeMap<i64, Keyword>> {
    let rows = sql!(
        "apple_photos_render.list_keywords",
        "SELECT CAST(Z_PK AS INTEGER) AS pk, CAST(ZUUID AS TEXT) AS uuid, \
                CAST(ZTITLE AS TEXT) AS title \
           FROM ZKEYWORD"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read ZKEYWORD")?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some((
                r.get::<i64, _>("pk"),
                Keyword {
                    uuid: non_empty(r.get("uuid"))?,
                    title: non_empty(r.get("title"))?,
                },
            ))
        })
        .collect())
}

/// The pairs of a join table, as its two columns' integers.
async fn join_pairs(pool: &SqlitePool, join: &Join) -> Result<Vec<(i64, i64)>> {
    let text = format!(
        "SELECT CAST({} AS INTEGER) AS l, CAST({} AS INTEGER) AS r FROM {}",
        quote_ident(&join.left),
        quote_ident(&join.right),
        quote_ident(&join.table),
    );
    // The names are the mirror's own, matched against `Z_<digits><WORD>`
    // by `JoinTables::find`, and quoted.
    let rows = Sql::dynamic(sql_id!("apple_photos_render.list_join_pairs"), text)
        .query()
        .fetch_all(pool)
        .await
        .with_context(|| format!("read {}", join.table))?;
    Ok(rows
        .into_iter()
        .filter_map(|r| Some((r.get::<Option<i64>, _>("l")?, r.get::<Option<i64>, _>("r")?)))
        .collect())
}

async fn load_albums(pool: &SqlitePool) -> Result<BTreeMap<i64, Album>> {
    let rows = sql!(
        "apple_photos_render.list_albums",
        "SELECT CAST(Z_PK AS INTEGER) AS pk, CAST(ZUUID AS TEXT) AS uuid, \
                CAST(ZKIND AS INTEGER) AS kind, CAST(ZTRASHEDSTATE AS INTEGER) AS trashed, \
                CAST(ZPARENTFOLDER AS INTEGER) AS parent, CAST(ZTITLE AS TEXT) AS title \
           FROM ZGENERICALBUM"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read ZGENERICALBUM")?;
    use album_kind::*;
    Ok(rows
        .into_iter()
        .filter(|r| r.get::<Option<i64>, _>("trashed").unwrap_or(0) == 0)
        .filter_map(|r| {
            let kind = r.get::<Option<i64>, _>("kind")?;
            [TOP, FOLDER, ALBUM, SHARED_ALBUM, SMART_ALBUM]
                .contains(&kind)
                .then(|| {
                    Some((
                        r.get::<i64, _>("pk"),
                        Album {
                            uuid: non_empty(r.get("uuid"))?,
                            kind,
                            title: non_empty(r.get("title")),
                            parent: r.get("parent"),
                        },
                    ))
                })?
        })
        .collect())
}

/// The people someone named: by their full name, else the name Photos
/// shows. A person Photos grouped faces into but nobody named is not
/// here, and their faces name no one.
async fn load_people(pool: &SqlitePool) -> Result<BTreeMap<i64, Person>> {
    let rows = sql!(
        "apple_photos_render.list_people",
        "SELECT CAST(Z_PK AS INTEGER) AS pk, CAST(ZPERSONUUID AS TEXT) AS uuid, \
                CAST(ZFULLNAME AS TEXT) AS full_name, \
                CAST(ZDISPLAYNAME AS TEXT) AS display_name \
           FROM ZPERSON"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read ZPERSON")?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let name =
                non_empty(r.get("full_name")).or_else(|| non_empty(r.get("display_name")))?;
            Some((
                r.get::<i64, _>("pk"),
                Person {
                    uuid: non_empty(r.get("uuid"))?,
                    name,
                },
            ))
        })
        .collect())
}

/// A row of `ZDETECTEDFACE` that is someone's.
struct DetectedFace {
    asset: i64,
    person: i64,
    center_x: Option<f64>,
    center_y: Option<f64>,
    size: Option<f64>,
}

/// Each face in `assets` that is someone's, in the order Photos found them.
async fn load_faces(
    pool: &SqlitePool,
    assets: &BTreeMap<i64, AssetRow>,
) -> Result<Vec<DetectedFace>> {
    let rows = sql!(
        "apple_photos_render.list_faces",
        "SELECT CAST(ZASSETFORFACE AS INTEGER) AS asset, \
                CAST(ZPERSONFORFACE AS INTEGER) AS person, \
                CAST(ZCENTERX AS REAL) AS center_x, CAST(ZCENTERY AS REAL) AS center_y, \
                CAST(ZSIZE AS REAL) AS size \
           FROM ZDETECTEDFACE INDEXED BY zdetectedface_by_asset \
          WHERE ZASSETFORFACE IN (SELECT value FROM json_each(?1)) \
          ORDER BY Z_PK"
    )
    .query()
    .bind(asset_pks(assets)?)
    .fetch_all(pool)
    .await
    .context("read ZDETECTEDFACE")?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(DetectedFace {
                asset: r.get::<Option<i64>, _>("asset")?,
                person: r.get::<Option<i64>, _>("person")?,
                center_x: r.get("center_x"),
                center_y: r.get("center_y"),
                size: r.get("size"),
            })
        })
        .collect())
}

/// The box round a face. Photos keeps its centre as shares of the picture
/// it shows, measured from the bottom left, and one size: the side of a
/// square, as a share of the picture's longer side. A person found by
/// their body alone has size 0.
fn face_rect(face: &DetectedFace, (width, height): (f64, f64)) -> Option<Rect> {
    let (x, y) = (face.center_x?, 1.0 - face.center_y?);
    let half = face.size.filter(|s| *s > 0.0)? * width.max(height) / 2.0;
    let share = |v: f64| v.clamp(0.0, 1.0);
    Some(Rect {
        left: share(x - half / width),
        top: share(y - half / height),
        right: share(x + half / width),
        bottom: share(y + half / height),
    })
}

/// The larger of two faces Photos gave one person in one photo: a second
/// is a reflection, or a picture of them on the wall.
fn larger(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    let area = |r: &Rect| (r.right - r.left) * (r.bottom - r.top);
    match (a, b) {
        (Some(a), Some(b)) => Some(if area(&b) > area(&a) { b } else { a }),
        (a, b) => a.or(b),
    }
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(tables: &[(&str, &[&str])]) -> HashMap<String, Vec<String>> {
        tables
            .iter()
            .map(|(n, cols)| (n.to_string(), cols.iter().map(|c| c.to_string()).collect()))
            .collect()
    }

    /// Photos measures from the bottom, and by the longer side, so a
    /// face's box is as many pixels wide as tall in either shape of
    /// picture; one at the edge stops there, and a body has none.
    #[test]
    fn a_face_is_a_square_placed_from_the_bottom_left() {
        let at = |x, y, size| DetectedFace {
            asset: 1,
            person: 1,
            center_x: Some(x),
            center_y: Some(y),
            size: Some(size),
        };
        let pixels = |face: &DetectedFace, (w, h): (f64, f64)| {
            let r = face_rect(face, (w, h)).unwrap();
            [r.left * w, r.top * h, r.right * w, r.bottom * h].map(f64::round)
        };
        let high_on_the_left = at(0.25, 0.75, 0.1);
        assert_eq!(
            pixels(&high_on_the_left, (6000.0, 4000.0)),
            [1200.0, 700.0, 1800.0, 1300.0]
        );
        assert_eq!(
            pixels(&high_on_the_left, (4000.0, 6000.0)),
            [700.0, 1200.0, 1300.0, 1800.0]
        );
        assert_eq!(
            pixels(&at(0.0, 1.0, 0.1), (1000.0, 1000.0)),
            [0.0, 0.0, 50.0, 50.0]
        );
        assert_eq!(face_rect(&at(0.5, 0.5, 0.0), (1000.0, 1000.0)), None);
    }

    /// The join tables are found by their columns, whatever entity numbers
    /// this macOS gave them, and a table that only looks like one by name
    /// (`Z_32KEYASSETS`, `Z_3MEMORIESBEINGCURATEDASSETS`) is not taken.
    #[test]
    fn the_join_tables_are_found_by_shape() {
        let found = JoinTables::find(&schema(&[
            ("Z_1KEYWORDS", &["Z_1ASSETATTRIBUTES", "Z_52KEYWORDS"]),
            ("Z_33ASSETS", &["Z_33ALBUMS", "Z_3ASSETS", "Z_FOK_3ASSETS"]),
            ("Z_32KEYASSETS", &["Z_32ALBUMS", "Z_3KEYASSETS"]),
            ("ZASSET", &["Z_PK"]),
        ]))
        .unwrap();
        assert_eq!(
            found.keywords,
            Some(Join {
                table: "Z_1KEYWORDS".into(),
                left: "Z_1ASSETATTRIBUTES".into(),
                right: "Z_52KEYWORDS".into(),
            })
        );
        assert_eq!(
            found.albums,
            Some(Join {
                table: "Z_33ASSETS".into(),
                left: "Z_33ALBUMS".into(),
                right: "Z_3ASSETS".into(),
            })
        );
        assert_eq!(
            JoinTables::find(&HashMap::new()).unwrap(),
            JoinTables::default()
        );
    }

    /// Two tables that both look like the album join are refused rather
    /// than one picked.
    #[test]
    fn two_candidates_for_one_join_are_refused() {
        let err = JoinTables::find(&schema(&[
            ("Z_33ASSETS", &["Z_33ALBUMS", "Z_3ASSETS"]),
            ("Z_34ASSETS", &["Z_34ALBUMS", "Z_3ASSETS"]),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("more than one table"), "{err}");
    }
}
