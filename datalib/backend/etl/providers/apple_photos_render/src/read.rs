//! Read a mirrored library at one commit: every asset, with everything
//! render shows of it, and the albums, keywords and people it is filed
//! under. Photos keeps one asset's facts in several Core Data tables keyed
//! by `Z_PK`; each is read once and joined here. The two join tables'
//! names carry Core Data's entity numbers, which differ between macOS
//! versions, so they are found by their shape ([`JoinTables`]).

use std::collections::{BTreeMap, HashMap};

use anyhow::{bail, Context, Result};
use regex::Regex;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use datalib_sql::{sql, sql_id, Sql};

/// The tables render reads whole, besides the two join tables: a change
/// to any one renders the library again.
pub const TABLES: &[&str] = &[
    "ZASSET",
    "ZADDITIONALASSETATTRIBUTES",
    "ZASSETDESCRIPTION",
    "ZEXTENDEDATTRIBUTES",
    "ZKEYWORD",
    "ZGENERICALBUM",
    "ZPERSON",
    "ZDETECTEDFACE",
];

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

#[derive(Debug, Clone, Default)]
pub struct Library {
    /// By `Z_PK`, every asset not in Recently Deleted.
    pub assets: BTreeMap<i64, AssetRow>,
    /// Assets in Recently Deleted, which Photos no longer shows.
    pub in_trash: usize,
    /// By `Z_PK`: the folders and albums Photos lists, empty ones too.
    pub albums: BTreeMap<i64, Album>,
    /// By `Z_PK`.
    pub keywords: BTreeMap<i64, Keyword>,
    /// By `Z_PK`: the people someone has named.
    pub people: BTreeMap<i64, Person>,
    pub joins: JoinTables,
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
    pub width: Option<u32>,
    pub height: Option<u32>,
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
    /// Named person `Z_PK`s whose face is in it, sorted, each once.
    pub people: Vec<i64>,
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

pub async fn load(pool: &SqlitePool) -> Result<Library> {
    let schema = table_columns(pool).await?;
    let has = |t: &str| schema.contains_key(t);
    for table in ["ZASSET", "ZADDITIONALASSETATTRIBUTES"] {
        if !has(table) {
            bail!("the mirror holds no {table}, which every Photos library has");
        }
    }
    let joins = JoinTables::find(&schema)?;
    let (mut assets, in_trash) = load_assets(pool).await?;
    let attributes = load_attributes(pool, &mut assets).await?;
    if has("ZASSETDESCRIPTION") {
        load_captions(pool, &mut assets, &attributes).await?;
    }
    if has("ZEXTENDEDATTRIBUTES") {
        load_exif(pool, &mut assets).await?;
    }
    let mut library = Library {
        in_trash,
        joins,
        ..Library::default()
    };
    if has("ZKEYWORD") {
        library.keywords = load_keywords(pool).await?;
        if let Some(join) = &library.joins.keywords {
            load_asset_keywords(pool, join, &mut assets, &attributes, &library.keywords).await?;
        }
    }
    if has("ZGENERICALBUM") {
        library.albums = load_albums(pool).await?;
        if let Some(join) = &library.joins.albums {
            load_asset_albums(pool, join, &mut assets, &library.albums).await?;
        }
    }
    if has("ZPERSON") {
        library.people = load_people(pool).await?;
        if has("ZDETECTEDFACE") {
            load_faces(pool, &mut assets, &library.people).await?;
        }
    }
    for asset in assets.values_mut() {
        for ids in [&mut asset.keywords, &mut asset.albums, &mut asset.people] {
            ids.sort();
            ids.dedup();
        }
    }
    library.assets = assets;
    Ok(library)
}

/// Each table's `CREATE TABLE`, by name.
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

async fn load_assets(pool: &SqlitePool) -> Result<(BTreeMap<i64, AssetRow>, usize)> {
    let rows = sql!(
        "apple_photos_render.list_assets",
        "SELECT CAST(Z_PK AS INTEGER) AS pk, CAST(ZUUID AS TEXT) AS uuid, \
                CAST(ZKIND AS INTEGER) AS kind, CAST(ZFAVORITE AS INTEGER) AS favorite, \
                CAST(ZTRASHEDSTATE AS INTEGER) AS trashed, \
                CAST(ZDATECREATED AS REAL) AS created, \
                CAST(ZMODIFICATIONDATE AS REAL) AS modified, \
                CAST(ZDURATION AS REAL) AS duration, \
                CAST(ZLATITUDE AS REAL) AS lat, CAST(ZLONGITUDE AS REAL) AS lng, \
                CAST(ZDIRECTORY AS TEXT) AS directory, CAST(ZFILENAME AS TEXT) AS file_name \
           FROM ZASSET"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read ZASSET")?;
    let mut assets = BTreeMap::new();
    let mut in_trash = 0;
    for r in rows {
        let (Some(uuid), Some(file_name)) =
            (non_empty(r.get("uuid")), non_empty(r.get("file_name")))
        else {
            continue;
        };
        if r.get::<Option<i64>, _>("trashed").unwrap_or(0) != 0 {
            in_trash += 1;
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
                directory: r.get::<Option<String>, _>("directory").unwrap_or_default(),
                file_name,
                ..AssetRow::default()
            },
        );
    }
    Ok((assets, in_trash))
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
           FROM ZADDITIONALASSETATTRIBUTES"
    )
    .query()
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
           FROM ZASSETDESCRIPTION"
    )
    .query()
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
           FROM ZEXTENDEDATTRIBUTES"
    )
    .query()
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
        datalib_etl::doltlite_raw::quote_ident(&join.left),
        datalib_etl::doltlite_raw::quote_ident(&join.right),
        datalib_etl::doltlite_raw::quote_ident(&join.table),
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

async fn load_asset_keywords(
    pool: &SqlitePool,
    join: &Join,
    assets: &mut BTreeMap<i64, AssetRow>,
    attributes: &HashMap<i64, i64>,
    keywords: &BTreeMap<i64, Keyword>,
) -> Result<()> {
    for (attrs, keyword) in join_pairs(pool, join).await? {
        if !keywords.contains_key(&keyword) {
            continue;
        }
        if let Some(asset) = attributes.get(&attrs).and_then(|pk| assets.get_mut(pk)) {
            asset.keywords.push(keyword);
        }
    }
    Ok(())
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

async fn load_asset_albums(
    pool: &SqlitePool,
    join: &Join,
    assets: &mut BTreeMap<i64, AssetRow>,
    albums: &BTreeMap<i64, Album>,
) -> Result<()> {
    for (album, asset) in join_pairs(pool, join).await? {
        let listed = albums
            .get(&album)
            .is_some_and(|a| a.kind != album_kind::TOP && a.kind != album_kind::FOLDER);
        if let (true, Some(asset)) = (listed, assets.get_mut(&asset)) {
            asset.albums.push(album);
        }
    }
    Ok(())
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

async fn load_faces(
    pool: &SqlitePool,
    assets: &mut BTreeMap<i64, AssetRow>,
    people: &BTreeMap<i64, Person>,
) -> Result<()> {
    let rows = sql!(
        "apple_photos_render.list_faces",
        "SELECT CAST(ZASSETFORFACE AS INTEGER) AS asset, \
                CAST(ZPERSONFORFACE AS INTEGER) AS person \
           FROM ZDETECTEDFACE"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read ZDETECTEDFACE")?;
    for r in rows {
        let (Some(asset), Some(person)) = (
            r.get::<Option<i64>, _>("asset"),
            r.get::<Option<i64>, _>("person"),
        ) else {
            continue;
        };
        if let (true, Some(asset)) = (people.contains_key(&person), assets.get_mut(&asset)) {
            asset.people.push(person);
        }
    }
    Ok(())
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
