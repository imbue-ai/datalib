//! Read a mirrored catalog at one commit: what Lightroom's Library panel
//! lists photos under, read whole once a pass, then a page of images at a
//! time with everything render shows of each. Lightroom keeps one image's
//! facts in a dozen tables that name it by `id_local`; a page reads each
//! by the index the raw store keeps on that column
//! (`lightroom/src/schema_raw.rs`).

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use datalib_etl::doltlite_raw::{changed_column, key_text_sql, keys_by};
use datalib_etl_lightroom::schema_raw::IMAGE_TABLES;
use datalib_etl_photo_common::pass::changed_owners;
use datalib_etl_render::inputs::Input;
use datalib_etl_render::pages::KeyColumn;
use datalib_handle::Handle;
use datalib_photo_schema::{Crop, Person, Place, Rect};
use datalib_sql::{sql, sql_id, Sql};

/// The tables the containers are read from, whole: a change to any one
/// emits every container again. `Adobe_variablesTable` names the catalog
/// the tree's top is called after.
const CONTAINER_TABLES: &[&str] = &[
    "AgLibraryRootFolder",
    "AgLibraryFolder",
    "AgLibraryKeyword",
    "AgLibraryCollection",
    "AgLibraryPublishedCollection",
    "Adobe_variablesTable",
];

/// A photo's render unit key, and the index a pass that renders every
/// photo walks it by.
pub const IMAGE_KEY: KeyColumn = KeyColumn {
    table: "Adobe_images",
    column: "id_global",
    index: "adobe_images_by_id_global",
};

/// The tables of the values an image's EXIF and IPTC rows name by
/// `id_local`, read whole.
const INTERNED: &[&str] = &[
    "AgInternedExifCameraModel",
    "AgInternedExifLens",
    "AgInternedIptcCity",
    "AgInternedIptcState",
    "AgInternedIptcCountry",
    "AgInternedIptcLocation",
    "AgInternedIptcCreator",
];

/// The variable that says where Lightroom last had the catalog open.
const CATALOG_PATH_VARIABLE: &str = "Adobe_lastScannedCatalogPath";

/// What a pass reads once, whole, and the page of images it is on.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    /// Where Lightroom last had the catalog open.
    pub catalog_path: Option<String>,
    /// Whether the mirror holds the XMP packets, which `skip_xmp` drops.
    pub xmp_mirrored: bool,
    /// Whether the catalog holds any image at all.
    pub any_image: bool,
    /// By `id_local`, the page's images, in catalog order.
    pub images: BTreeMap<i64, ImageRow>,
    /// Every container the catalog lists, a photo in it or not.
    pub containers: Containers,
    /// Each table the mirror holds, with its `CREATE TABLE`.
    pub(crate) tables: HashMap<String, String>,
    /// Each folder by `id_local`: its root's `id_local` and its path from it.
    pub(crate) folder_at: HashMap<i64, (i64, String)>,
    /// Each folder's `id_local` and `id_global`, by its root's and its path.
    pub(crate) folder_local: HashMap<(i64, String), (i64, Option<String>)>,
    /// Each interned value by its table and `id_local`.
    pub(crate) interned: HashMap<&'static str, HashMap<i64, String>>,
    /// What a row of each table read whole is declared by, by `id_local`.
    pub(crate) keys: HashMap<&'static str, HashMap<i64, String>>,
    /// The key of the `Adobe_variablesTable` row naming the catalog.
    pub(crate) catalog_path_key: Option<String>,
    /// `Adobe_images`' key as SQL over the alias `i`, and `AgLibraryFile`'s
    /// over `f`.
    pub(crate) image_key: String,
    pub(crate) file_key: String,
}

/// What Lightroom's Library panel lists photos under, whole: every root
/// folder and folder, keyword and collection, empty ones too.
#[derive(Debug, Clone, Default)]
pub struct Containers {
    pub roots: Vec<RootFolder>,
    pub folders: Vec<FolderRow>,
    /// By `id_local`; person keywords too, which name people rather than
    /// filing photos, and Lightroom's nameless root.
    pub keywords: HashMap<i64, Keyword>,
    /// Each collection table, by `id_local`: the library's and the publish
    /// services'.
    pub collections: Vec<(&'static str, HashMap<i64, Collection>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RootFolder {
    pub id_local: i64,
    /// The `id_global` of the root's own `AgLibraryFolder` row, the one
    /// whose path is empty. Lightroom keeps that row when it replaces the
    /// `AgLibraryRootFolder` row, as pointing a catalog at a folder does.
    pub folder_id: Option<String>,
    pub absolute: String,
    pub relative: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FolderRow {
    pub root: i64,
    /// From its root, with a trailing `/`; `""` for the root itself.
    pub path: String,
    pub id_global: String,
}

impl Containers {
    /// The named keywords and their parents from the top down to `id`.
    pub fn keyword_path(&self, id: i64) -> Vec<(i64, String)> {
        named_path(id, |id| {
            self.keywords
                .get(&id)
                .map(|k| (k.name.as_deref(), k.parent))
        })
    }

    /// The named collections and sets from the top down to `id` in `table`.
    pub fn collection_path(&self, table: &str, id: i64) -> Vec<(i64, String)> {
        let Some((_, tree)) = self.collections.iter().find(|(t, _)| *t == table) else {
            return Vec::new();
        };
        named_path(id, |id| {
            tree.get(&id).map(|c| (c.name.as_deref(), c.parent))
        })
    }

    /// `id` and every entry above it in `table`'s tree, named or not: the
    /// rows a photo filed under `id` shows.
    fn with_parents(&self, table: &str, id: i64) -> Vec<i64> {
        let parent = |id: i64| match table {
            "AgLibraryKeyword" => self.keywords.get(&id).and_then(|k| k.parent),
            _ => self
                .collections
                .iter()
                .find(|(t, _)| *t == table)
                .and_then(|(_, tree)| tree.get(&id))
                .and_then(|c| c.parent),
        };
        let mut out = vec![id];
        let mut at = parent(id);
        while let Some(p) = at.filter(|p| !out.contains(p)) {
            out.push(p);
            at = parent(p);
        }
        out
    }
}

/// A keyword or a collection a photo is filed under, with the keywords or
/// sets above it, top first: each its table's `id_local` and its name.
#[derive(Debug, Clone, PartialEq)]
pub struct Filed {
    /// The table the ids are in: `AgLibraryKeyword`, `AgLibraryCollection`
    /// or `AgLibraryPublishedCollection`.
    pub table: &'static str,
    pub path: Vec<(i64, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct ImageRow {
    pub id_local: i64,
    pub id_global: String,
    pub capture_time: Option<String>,
    /// Seconds since 2001-01-01 UTC, Apple's reference date.
    pub touch_time: Option<f64>,
    pub rating: Option<f64>,
    pub pick: Option<f64>,
    pub color_label: Option<String>,
    pub file_format: Option<String>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    /// A virtual copy's name; `None` for the master.
    pub copy_name: Option<String>,
    pub file_uuid: String,
    pub base_name: String,
    pub extension: Option<String>,
    pub folder: Option<String>,
    /// The `AgLibraryFolder` id of each level of `folder`, top first, which
    /// a rename or a move inside Lightroom keeps; `None` for a level the
    /// catalog has no row for.
    pub folder_ids: Vec<Option<String>>,
    /// The root folder's [`RootFolder::folder_id`].
    pub root_folder_id: Option<String>,
    /// The root folder's `id_local`, which a level is looked up under.
    pub root_local: Option<i64>,
    pub root_absolute: Option<String>,
    pub root_relative: Option<String>,
    pub caption: Option<String>,
    pub copyright: Option<String>,
    pub gps: Option<(f64, f64)>,
    pub iso: Option<f64>,
    /// APEX values, as Lightroom stores them.
    pub shutter_apex: Option<f64>,
    pub aperture_apex: Option<f64>,
    pub focal_length: Option<f64>,
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub place: Place,
    pub creator: Option<String>,
    pub keywords: Vec<Vec<String>>,
    pub people: Vec<Person>,
    /// The person keywords of the people in it, by `id_local`, each once:
    /// what it is filed under in the catalog's People.
    pub pictured: Vec<i64>,
    /// Each collection it is in, as its path from the top: the sets
    /// above it, then its own name.
    pub albums: Vec<Vec<String>>,
    /// Each keyword and collection it is filed under, by the catalog's
    /// ids, which a rename keeps.
    pub filed: Vec<Filed>,
    pub xmp: Option<Vec<u8>>,
    pub duration: Option<String>,
    /// How Lightroom turns the stored pixels: a code such as `BC`
    /// (`datalib_lightroom_previews::exif_orientation`).
    pub orientation: Option<String>,
    /// The crop of its develop settings; `None` when it keeps every pixel.
    pub crop: Option<Crop>,
    /// The rows it was built from that it declares: its own `Adobe_images`
    /// row, its file, and each folder, keyword, collection and interned
    /// value it names, shown or not. Its other rows are found through the
    /// column naming it ([`changed_images`]).
    pub inputs: Vec<Input>,
}

impl ImageRow {
    /// It was built from the row of `table` whose `id_local` is `id`, when
    /// the table has one.
    fn declare(&mut self, catalog: &Catalog, table: &'static str, id: Option<i64>) {
        if let Some(key) = id.and_then(|id| catalog.keys.get(table)?.get(&id)) {
            self.inputs.push(Input::new(table, key.as_str()));
        }
    }
}

/// What every page reads: the containers, the interned values, and what
/// each of their rows is declared by.
pub async fn load_catalog(pool: &SqlitePool) -> Result<Catalog> {
    let tables = table_sql(pool).await?;
    let has = |t: &str| tables.contains_key(t);
    let xmp_mirrored = tables
        .get("Adobe_AdditionalMetadata")
        .is_some_and(|sql| sql.contains("\"xmp\""));
    let any_image = has("Adobe_images")
        && sql!(
            "lightroom_render.check_any_image",
            "SELECT EXISTS (SELECT 1 FROM Adobe_images)"
        )
        .query_scalar::<bool>()
        .fetch_one(pool)
        .await?;
    let mut catalog = Catalog {
        xmp_mirrored,
        any_image,
        image_key: key_text_sql(pool, "Adobe_images", "i").await?,
        file_key: key_text_sql(pool, "AgLibraryFile", "f").await?,
        ..Catalog::default()
    };
    for table in CONTAINER_TABLES
        .iter()
        .chain(INTERNED)
        .filter(|t| **t != "Adobe_variablesTable" && has(t))
    {
        catalog
            .keys
            .insert(table, keys_by(pool, table, "id_local").await?);
    }
    for table in INTERNED.iter().filter(|t| has(t)) {
        catalog
            .interned
            .insert(table, load_interned(pool, table).await?);
    }
    let folders = if has("AgLibraryFolder") {
        load_folders(pool, &mut catalog).await?
    } else {
        Vec::new()
    };
    let mut roots = if has("AgLibraryRootFolder") {
        load_root_folders(pool).await?
    } else {
        Vec::new()
    };
    for root in &mut roots {
        root.folder_id = folders
            .iter()
            .find(|f| f.root == root.id_local && f.path.is_empty())
            .map(|f| f.id_global.clone());
    }
    catalog.containers = Containers {
        roots,
        folders,
        ..Containers::default()
    };
    if has("AgLibraryKeyword") {
        catalog.containers.keywords = load_keyword_tree(pool).await?;
    }
    for tables_of in [COLLECTIONS, PUBLISHED] {
        let Some(sql) = tables.get(tables_of.collections) else {
            continue;
        };
        let tree = load_collection_tree(pool, tables_of, sql.contains("creationId")).await?;
        catalog
            .containers
            .collections
            .push((tables_of.collections, tree));
    }
    if has("Adobe_variablesTable") {
        let key = key_text_sql(pool, "Adobe_variablesTable", "v").await?;
        // Audited: the key is built from the table's own column names,
        // quoted; the variable's name is bound.
        let row: Option<(String, Option<String>)> = Sql::dynamic(
            sql_id!("lightroom_render.read_last_scanned_catalog_path"),
            format!(
                "SELECT {key}, CAST(v.value AS TEXT) FROM Adobe_variablesTable v \
                  WHERE v.name = ?1 LIMIT 1"
            ),
        )
        .query_as()
        .bind(CATALOG_PATH_VARIABLE)
        .fetch_optional(pool)
        .await
        .context("read where the catalog was last opened")?;
        if let Some((key, path)) = row {
            catalog.catalog_path_key = Some(key);
            catalog.catalog_path = path;
        }
    }
    catalog.tables = tables;
    Ok(catalog)
}

impl Catalog {
    /// The container tables this catalog holds. The driver cannot diff a
    /// table the store lacks, so declaring one makes every render a full
    /// one.
    pub fn container_tables(&self) -> Vec<&'static str> {
        CONTAINER_TABLES
            .iter()
            .copied()
            .filter(|t| self.tables.contains_key(*t))
            .collect()
    }

    fn has(&self, table: &str) -> bool {
        self.tables.contains_key(table)
    }

    /// The `AgLibraryFolder` row of each level of `folder` under `root`,
    /// the root's own (its path empty) first: its `id_local` and
    /// `id_global`, `None` for a level the catalog has no row for.
    fn folder_rows(&self, root: i64, folder: Option<&str>) -> Vec<Option<&(i64, Option<String>)>> {
        std::iter::once(String::new())
            .chain(folder_levels(folder).map(|(_, path)| path))
            .map(|path| self.folder_local.get(&(root, path)))
            .collect()
    }

    fn interned(&self, table: &str, id: Option<i64>) -> Option<String> {
        non_empty(self.interned.get(table)?.get(&id?).cloned())
    }
}

/// The images `ids` names by `id_global`, each with everything render
/// shows of it, in place of the page before. An id no row holds is left
/// out.
pub async fn load_page(pool: &SqlitePool, catalog: &mut Catalog, ids: &[String]) -> Result<()> {
    let mut images = load_images(pool, catalog, ids).await?;
    let locals = serde_json::to_string(&images.keys().collect::<Vec<_>>())?;
    if catalog.has("AgLibraryIPTC") {
        load_iptc(pool, &locals, &mut images).await?;
    }
    if catalog.has("AgHarvestedExifMetadata") {
        load_exif(pool, &locals, catalog, &mut images).await?;
    }
    if catalog.has("AgHarvestedIptcMetadata") {
        load_place(pool, &locals, catalog, &mut images).await?;
    }
    if catalog.has("AgLibraryKeywordImage") {
        let faces = catalog.has("AgLibraryFace") && catalog.has("AgLibraryKeywordFace");
        load_keywords(pool, &locals, catalog, &mut images, faces).await?;
    }
    for tables in [COLLECTIONS, PUBLISHED] {
        if catalog.has(tables.collections) && catalog.has(tables.members) {
            load_albums(pool, &locals, catalog, &mut images, tables).await?;
        }
    }
    if catalog.xmp_mirrored {
        load_xmp(pool, &locals, &mut images).await?;
    }
    if catalog.has("AgVideoInfo") {
        load_video(pool, &locals, &mut images).await?;
    }
    if catalog.has("Adobe_imageDevelopSettings") {
        load_crops(pool, &locals, &mut images).await?;
    }
    for image in images.values_mut() {
        image.keywords.sort();
        image.keywords.dedup();
        image.pictured.sort_unstable();
        image.pictured.dedup();
        image.albums.sort();
        image.albums.dedup();
        image
            .filed
            .sort_by(|a, b| (a.table, &a.path).cmp(&(b.table, &b.path)));
        image.filed.dedup();
        if let Some(key) = &catalog.catalog_path_key {
            image
                .inputs
                .push(Input::new("Adobe_variablesTable", key.as_str()));
        }
        image
            .inputs
            .sort_by(|a, b| (&a.table, &a.id).cmp(&(&b.table, &b.id)));
        image.inputs.dedup();
    }
    catalog.images = images;
    Ok(())
}

/// The `id_global`s of the images a row that moved between `from` and
/// `to` belongs to: their own `Adobe_images` rows, and the rows that name
/// them by `id_local`, directly or through a face. An image `to` no longer
/// holds is named by its own row's diff. `None` when a table cannot be
/// diffed: the pass renders every photo.
pub async fn changed_images(
    pool: &SqlitePool,
    from: Option<&str>,
    to: &str,
) -> Result<Option<HashSet<String>>> {
    let Some(from) = from else {
        return Ok(None);
    };
    let owners: Vec<(&str, &str)> = IMAGE_TABLES.iter().map(|t| (*t, "image")).collect();
    let (Some(mut images), Some(faces)) = (
        changed_owners(pool, Some(from), to, &owners).await?,
        changed_owners(pool, Some(from), to, &[("AgLibraryKeywordFace", "face")]).await?,
    ) else {
        return Ok(None);
    };
    if !faces.is_empty() {
        images.extend(
            by_ids::<i64>(
                pool,
                sql!(
                    "lightroom_render.list_images_of_faces",
                    "SELECT CAST(image AS INTEGER) FROM AgLibraryFace \
                       INDEXED BY aglibraryface_by_id_local \
                      WHERE id_local IN (SELECT value FROM json_each(?1)) AND image IS NOT NULL"
                ),
                &faces,
            )
            .await?,
        );
    }
    let mut ids: HashSet<String> = by_ids::<String>(
        pool,
        sql!(
            "lightroom_render.list_global_ids_of_images",
            "SELECT CAST(id_global AS TEXT) FROM Adobe_images \
               INDEXED BY adobe_images_by_id_local \
              WHERE id_local IN (SELECT value FROM json_each(?1)) AND id_global IS NOT NULL"
        ),
        &images,
    )
    .await?
    .into_iter()
    .collect();
    match changed_column::<String>(pool, "Adobe_images", "id_global", from, to).await {
        Ok(own) => ids.extend(own),
        Err(e) => {
            tracing::warn!(
                from,
                error = %format!("{e:#}"),
                "Adobe_images cannot be diffed; rendering every photo"
            );
            return Ok(None);
        }
    }
    Ok(Some(ids))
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
        .context("map changed rows to their images")
}

/// Each table's `CREATE TABLE`, by name.
async fn table_sql(pool: &SqlitePool) -> Result<HashMap<String, String>> {
    let rows = sql!(
        "lightroom_render.list_table_sql",
        "SELECT name, sql FROM sqlite_master WHERE type = 'table'"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("list the mirror's tables")?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get::<String, _>("name"),
                r.get::<Option<String>, _>("sql").unwrap_or_default(),
            )
        })
        .collect())
}

/// Every value of one interned table, by `id_local`.
async fn load_interned(pool: &SqlitePool, table: &'static str) -> Result<HashMap<i64, String>> {
    // Audited: `table` is one of `INTERNED`'s constants.
    let rows: Vec<(i64, Option<String>)> = Sql::dynamic(
        sql_id!("lightroom_render.list_interned_values"),
        format!("SELECT CAST(id_local AS INTEGER), CAST(value AS TEXT) FROM {table}"),
    )
    .query_as()
    .fetch_all(pool)
    .await
    .with_context(|| format!("read {table}"))?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, value)| Some((id, value?)))
        .collect())
}

/// The images `ids` names, by `id_local`, each with its file's name and
/// where its folder is.
async fn load_images(
    pool: &SqlitePool,
    catalog: &Catalog,
    ids: &[String],
) -> Result<BTreeMap<i64, ImageRow>> {
    let (image_key, file_key) = (&catalog.image_key, &catalog.file_key);
    // Audited: the keys are built from each table's own column names,
    // quoted (`key_text_sql`); the ids are bound.
    let rows = Sql::dynamic(
        sql_id!("lightroom_render.list_images_of_page"),
        format!(
            "SELECT {image_key} AS image_key, {file_key} AS file_key, \
                    CAST(i.id_local AS INTEGER) AS id_local, \
                    CAST(i.id_global AS TEXT) AS id_global, \
                    CAST(i.captureTime AS TEXT) AS capture_time, \
                    CAST(i.touchTime AS REAL) AS touch_time, CAST(i.rating AS REAL) AS rating, \
                    CAST(i.pick AS REAL) AS pick, CAST(i.colorLabels AS TEXT) AS color_label, \
                    CAST(i.fileFormat AS TEXT) AS file_format, \
                    CAST(i.fileWidth AS REAL) AS width, CAST(i.fileHeight AS REAL) AS height, \
                    CAST(i.orientation AS TEXT) AS orientation, \
                    CAST(i.copyName AS TEXT) AS copy_name, \
                    CAST(f.id_global AS TEXT) AS file_uuid, \
                    CAST(f.baseName AS TEXT) AS base_name, \
                    CAST(f.extension AS TEXT) AS extension, \
                    CAST(f.folder AS INTEGER) AS folder \
               FROM Adobe_images i INDEXED BY adobe_images_by_id_global \
               JOIN AgLibraryFile f INDEXED BY aglibraryfile_by_id_local \
                 ON f.id_local = i.rootFile \
              WHERE i.id_global IN (SELECT value FROM json_each(?1))"
        ),
    )
    .query()
    .bind(serde_json::to_string(ids)?)
    .fetch_all(pool)
    .await
    .context("read Adobe_images")?;
    let mut images = BTreeMap::new();
    for r in rows {
        let id_local: i64 = r.get("id_local");
        let folder: Option<i64> = r.get("folder");
        let at = folder.and_then(|f| catalog.folder_at.get(&f));
        let root_local = at.map(|(root, _)| *root);
        let root = root_local.and_then(|id| {
            catalog
                .containers
                .roots
                .iter()
                .find(|root| root.id_local == id)
        });
        let mut image = ImageRow {
            id_local,
            id_global: r.get("id_global"),
            capture_time: non_empty(r.get("capture_time")),
            touch_time: r.get("touch_time"),
            rating: r.get("rating"),
            pick: r.get("pick"),
            color_label: non_empty(r.get("color_label")),
            file_format: non_empty(r.get("file_format")),
            width: r.get("width"),
            height: r.get("height"),
            orientation: non_empty(r.get("orientation")),
            copy_name: non_empty(r.get("copy_name")),
            file_uuid: r.get("file_uuid"),
            base_name: r.get("base_name"),
            extension: non_empty(r.get("extension")),
            folder: at.and_then(|(_, path)| non_empty(Some(path.clone()))),
            root_local,
            root_absolute: root.map(|r| r.absolute.clone()),
            root_relative: root.and_then(|r| r.relative.clone()),
            root_folder_id: root.and_then(|r| r.folder_id.clone()),
            inputs: vec![
                Input::new("Adobe_images", r.get::<String, _>("image_key")),
                Input::new("AgLibraryFile", r.get::<String, _>("file_key")),
            ],
            ..ImageRow::default()
        };
        image.declare(catalog, "AgLibraryRootFolder", root_local);
        if let Some(root) = root_local {
            let levels = catalog.folder_rows(root, image.folder.as_deref());
            image.folder_ids = levels[1..]
                .iter()
                .map(|level| level.and_then(|(_, id_global)| id_global.clone()))
                .collect();
            for level in levels {
                image.declare(catalog, "AgLibraryFolder", level.map(|(id, _)| *id));
            }
        }
        images.insert(id_local, image);
    }
    Ok(images)
}

/// Every root folder, a photo under it or not.
async fn load_root_folders(pool: &SqlitePool) -> Result<Vec<RootFolder>> {
    let rows = sql!(
        "lightroom_render.list_root_folders",
        "SELECT CAST(id_local AS INTEGER) AS id, CAST(absolutePath AS TEXT) AS absolute, \
                CAST(relativePathFromCatalog AS TEXT) AS relative \
           FROM AgLibraryRootFolder ORDER BY id_local"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read AgLibraryRootFolder")?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(RootFolder {
                id_local: r.get("id"),
                folder_id: None,
                absolute: non_empty(r.get("absolute"))?,
                relative: non_empty(r.get("relative")),
            })
        })
        .collect())
}

/// Every `AgLibraryFolder` row, a photo in it or not: the catalog keeps
/// one per folder it knows, keyed by its root and its path under it
/// (`2369/`, `2369/Risa/`). Fills the catalog's lookups of a folder by its
/// `id_local` and by its root and path.
async fn load_folders(pool: &SqlitePool, catalog: &mut Catalog) -> Result<Vec<FolderRow>> {
    let rows = sql!(
        "lightroom_render.list_folders",
        "SELECT CAST(id_local AS INTEGER) AS id_local, CAST(rootFolder AS INTEGER) AS root, \
                CAST(pathFromRoot AS TEXT) AS path, CAST(id_global AS TEXT) AS id \
           FROM AgLibraryFolder"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read AgLibraryFolder")?;
    let mut folders = Vec::new();
    for r in rows {
        let (Some(id_local), Some(root)) = (
            r.get::<Option<i64>, _>("id_local"),
            r.get::<Option<i64>, _>("root"),
        ) else {
            continue;
        };
        let path = r.get::<Option<String>, _>("path").unwrap_or_default();
        let id_global = r.get::<Option<String>, _>("id").filter(|i| !i.is_empty());
        catalog.folder_at.insert(id_local, (root, path.clone()));
        catalog
            .folder_local
            .insert((root, path.clone()), (id_local, id_global.clone()));
        if let Some(id_global) = id_global {
            folders.push(FolderRow {
                root,
                path,
                id_global,
            });
        }
    }
    folders.sort_by(|a, b| (a.root, &a.path).cmp(&(b.root, &b.path)));
    folders.dedup_by(|a, b| a.root == b.root && a.path == b.path);
    Ok(folders)
}

/// Each level of a folder path under its root, top first: its name, and
/// its path from the root as Lightroom writes it, with a trailing `/`.
pub fn folder_levels(folder: Option<&str>) -> impl Iterator<Item = (&str, String)> {
    let mut path = String::new();
    folder
        .unwrap_or("")
        .split('/')
        .filter(|p| !p.is_empty())
        .map(move |part| {
            path.push_str(part);
            path.push('/');
            (part, path.clone())
        })
}

async fn load_iptc(
    pool: &SqlitePool,
    locals: &str,
    images: &mut BTreeMap<i64, ImageRow>,
) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_iptc_captions",
        "SELECT CAST(image AS INTEGER) AS image, CAST(caption AS TEXT) AS caption, \
                CAST(copyright AS TEXT) AS copyright \
           FROM AgLibraryIPTC INDEXED BY aglibraryiptc_by_image \
          WHERE image IN (SELECT value FROM json_each(?1))"
    )
    .query()
    .bind(locals)
    .fetch_all(pool)
    .await
    .context("read AgLibraryIPTC")?;
    for r in rows {
        if let Some(image) = images.get_mut(&r.get::<i64, _>("image")) {
            image.caption = non_empty(r.get("caption"));
            image.copyright = non_empty(r.get("copyright"));
        }
    }
    Ok(())
}

async fn load_exif(
    pool: &SqlitePool,
    locals: &str,
    catalog: &Catalog,
    images: &mut BTreeMap<i64, ImageRow>,
) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_exif",
        "SELECT CAST(image AS INTEGER) AS image, CAST(hasGPS AS INTEGER) AS has_gps, \
                CAST(gpsLatitude AS REAL) AS lat, CAST(gpsLongitude AS REAL) AS lng, \
                CAST(isoSpeedRating AS REAL) AS iso, CAST(shutterSpeed AS REAL) AS shutter, \
                CAST(aperture AS REAL) AS aperture, CAST(focalLength AS REAL) AS focal, \
                CAST(cameraModelRef AS INTEGER) AS camera, CAST(lensRef AS INTEGER) AS lens \
           FROM AgHarvestedExifMetadata INDEXED BY agharvestedexifmetadata_by_image \
          WHERE image IN (SELECT value FROM json_each(?1))"
    )
    .query()
    .bind(locals)
    .fetch_all(pool)
    .await
    .context("read AgHarvestedExifMetadata")?;
    for r in rows {
        if let Some(image) = images.get_mut(&r.get::<i64, _>("image")) {
            let has_gps = r.get::<Option<i64>, _>("has_gps") == Some(1);
            let lat: Option<f64> = r.get("lat");
            let lng: Option<f64> = r.get("lng");
            image.gps = match (has_gps, lat, lng) {
                (true, Some(lat), Some(lng)) => Some((lat, lng)),
                _ => None,
            };
            image.iso = r.get("iso");
            image.shutter_apex = r.get("shutter");
            image.aperture_apex = r.get("aperture");
            image.focal_length = r.get("focal");
            let (camera, lens): (Option<i64>, Option<i64>) = (r.get("camera"), r.get("lens"));
            image.declare(catalog, "AgInternedExifCameraModel", camera);
            image.declare(catalog, "AgInternedExifLens", lens);
            image.camera = catalog.interned("AgInternedExifCameraModel", camera);
            image.lens = catalog.interned("AgInternedExifLens", lens);
        }
    }
    Ok(())
}

async fn load_place(
    pool: &SqlitePool,
    locals: &str,
    catalog: &Catalog,
    images: &mut BTreeMap<i64, ImageRow>,
) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_iptc_places",
        "SELECT CAST(image AS INTEGER) AS image, \
                CAST(cityRef AS INTEGER) AS city, CAST(stateRef AS INTEGER) AS state, \
                CAST(countryRef AS INTEGER) AS country, \
                CAST(locationRef AS INTEGER) AS location, \
                CAST(creatorRef AS INTEGER) AS creator \
           FROM AgHarvestedIptcMetadata INDEXED BY agharvestediptcmetadata_by_image \
          WHERE image IN (SELECT value FROM json_each(?1))"
    )
    .query()
    .bind(locals)
    .fetch_all(pool)
    .await
    .context("read AgHarvestedIptcMetadata")?;
    for r in rows {
        if let Some(image) = images.get_mut(&r.get::<i64, _>("image")) {
            let mut value = |table: &'static str, column: &str| {
                let id: Option<i64> = r.get(column);
                image.declare(catalog, table, id);
                catalog.interned(table, id)
            };
            let place = Place {
                location: value("AgInternedIptcLocation", "location"),
                city: value("AgInternedIptcCity", "city"),
                state: value("AgInternedIptcState", "state"),
                country: value("AgInternedIptcCountry", "country"),
            };
            let creator = value("AgInternedIptcCreator", "creator");
            image.place = place;
            image.creator = creator;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Keyword {
    pub name: Option<String>,
    pub parent: Option<i64>,
    /// It names a person, so it files no photo: its photos show the person.
    pub person: bool,
    /// Whom it names, if it names a person, by the `id_global` Lightroom
    /// keeps for it through a rename and in a copy of the catalog.
    pub handle: Option<Handle>,
}

async fn load_keyword_tree(pool: &SqlitePool) -> Result<HashMap<i64, Keyword>> {
    Ok(sql!(
        "lightroom_render.list_keywords",
        "SELECT CAST(id_local AS INTEGER) AS id, CAST(name AS TEXT) AS name, \
                CAST(parent AS INTEGER) AS parent, CAST(keywordType AS TEXT) AS kind, \
                CAST(id_global AS TEXT) AS id_global \
           FROM AgLibraryKeyword"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read AgLibraryKeyword")?
    .into_iter()
    .map(|r| {
        (
            r.get::<i64, _>("id"),
            Keyword {
                name: non_empty(r.get("name")),
                parent: r.get("parent"),
                person: r.get::<Option<String>, _>("kind").as_deref() == Some("person"),
                handle: r
                    .get::<Option<String>, _>("id_global")
                    .and_then(|id| Handle::lightroom_person(&id)),
            },
        )
    })
    .collect())
}

/// Keywords as paths from the top of the tree, and people: a face named
/// with a person keyword, or the keyword alone where no face was drawn.
async fn load_keywords(
    pool: &SqlitePool,
    locals: &str,
    catalog: &Catalog,
    images: &mut BTreeMap<i64, ImageRow>,
    faces: bool,
) -> Result<()> {
    let containers = &catalog.containers;
    let tree = &containers.keywords;
    let named = |image: &mut ImageRow, tag: i64| {
        for id in containers.with_parents("AgLibraryKeyword", tag) {
            image.declare(catalog, "AgLibraryKeyword", Some(id));
        }
        tree.get(&tag)
    };

    if faces {
        let rows = sql!(
            "lightroom_render.list_face_regions",
            "SELECT CAST(f.image AS INTEGER) AS image, CAST(kf.tag AS INTEGER) AS tag, \
                    CAST(f.tl_x AS REAL) AS left_, CAST(f.tl_y AS REAL) AS top, \
                    CAST(f.br_x AS REAL) AS right_, CAST(f.br_y AS REAL) AS bottom \
               FROM AgLibraryFace f INDEXED BY aglibraryface_by_image \
               JOIN AgLibraryKeywordFace kf INDEXED BY aglibrarykeywordface_by_face \
                 ON kf.face = f.id_local \
              WHERE f.image IN (SELECT value FROM json_each(?1)) \
                AND COALESCE(CAST(kf.userPick AS REAL), 0) = 1 \
                AND COALESCE(CAST(kf.userReject AS REAL), 0) = 0 \
              ORDER BY f.image, f.id_local"
        )
        .query()
        .bind(locals)
        .fetch_all(pool)
        .await
        .context("read AgLibraryFace")?;
        for r in rows {
            let Some(image) = images.get_mut(&r.get::<i64, _>("image")) else {
                continue;
            };
            let tag: i64 = r.get("tag");
            let Some((name, handle)) =
                named(image, tag).and_then(|k| Some((k.name.clone()?, k.handle.clone())))
            else {
                continue;
            };
            image.pictured.push(tag);
            let corners: [Option<f64>; 4] = [
                r.get("left_"),
                r.get("top"),
                r.get("right_"),
                r.get("bottom"),
            ];
            let face = match corners {
                [Some(left), Some(top), Some(right), Some(bottom)] => Some(Rect {
                    left,
                    top,
                    right,
                    bottom,
                }),
                _ => None,
            };
            image.people.push(Person { name, handle, face });
        }
    }

    let rows = sql!(
        "lightroom_render.list_image_keywords",
        "SELECT CAST(image AS INTEGER) AS image, CAST(tag AS INTEGER) AS tag \
           FROM AgLibraryKeywordImage INDEXED BY aglibrarykeywordimage_by_image \
          WHERE image IN (SELECT value FROM json_each(?1)) \
          ORDER BY image, tag"
    )
    .query()
    .bind(locals)
    .fetch_all(pool)
    .await
    .context("read AgLibraryKeywordImage")?;
    for r in rows {
        let Some(image) = images.get_mut(&r.get::<i64, _>("image")) else {
            continue;
        };
        let tag: i64 = r.get("tag");
        let Some(keyword) = named(image, tag) else {
            continue;
        };
        match (&keyword.name, keyword.person) {
            (Some(name), true) => {
                if !image.pictured.contains(&tag) {
                    image.people.push(Person {
                        name: name.clone(),
                        handle: keyword.handle.clone(),
                        face: None,
                    });
                    image.pictured.push(tag);
                }
            }
            (Some(_), false) => {
                let path = containers.keyword_path(tag);
                image
                    .keywords
                    .push(path.iter().map(|(_, n)| n.clone()).collect());
                image.filed.push(Filed {
                    table: "AgLibraryKeyword",
                    path,
                });
            }
            (None, _) => {}
        }
    }
    Ok(())
}

/// A tree of collections and the table of their members. Lightroom keeps
/// two with the same shape: the library's collections (with their sets,
/// the quick collection and saved books, slideshows, prints and web
/// galleries) and the publish services' (Flickr, Hard Drive, …).
#[derive(Clone, Copy)]
struct CollectionTables {
    collections: &'static str,
    members: &'static str,
    members_by_image: &'static str,
}

const COLLECTIONS: CollectionTables = CollectionTables {
    collections: "AgLibraryCollection",
    members: "AgLibraryCollectionImage",
    members_by_image: "aglibrarycollectionimage_by_image",
};

const PUBLISHED: CollectionTables = CollectionTables {
    collections: "AgLibraryPublishedCollection",
    members: "AgLibraryPublishedCollectionImage",
    members_by_image: "aglibrarypublishedcollectionimage_by_image",
};

/// What Lightroom names the quick collection, a system collection; it
/// shows it as "Quick Collection".
const QUICK_COLLECTION: &str = "quick collection";

#[derive(Debug, Clone, PartialEq)]
pub struct Collection {
    pub name: Option<String>,
    pub parent: Option<i64>,
    /// A saved search: the catalog keeps its rules and no members.
    pub smart: bool,
}

/// What a smart collection's `creationId` names it.
const SMART_COLLECTION: &str = "com.adobe.ag.library.smart_collection";

/// Every collection and set of one table but the system ones (the quick
/// collection excepted).
async fn load_collection_tree(
    pool: &SqlitePool,
    tables: CollectionTables,
    has_creation_id: bool,
) -> Result<HashMap<i64, Collection>> {
    let creation = if has_creation_id {
        "CAST(creationId AS TEXT)"
    } else {
        "NULL"
    };
    // The table name is one of the constants above, and `creation` one of
    // the two literals.
    Ok(Sql::dynamic(
        sql_id!("lightroom_render.list_collections"),
        format!(
            "SELECT CAST(id_local AS INTEGER) AS id, CAST(name AS TEXT) AS name, \
                CAST(parent AS INTEGER) AS parent, \
                COALESCE(CAST(systemOnly AS REAL), 0.0) AS system, {creation} AS creation \
           FROM {}",
            tables.collections
        ),
    )
    .query()
    .fetch_all(pool)
    .await
    .with_context(|| format!("read {}", tables.collections))?
    .into_iter()
    .filter_map(|r| {
        let smart = r.get::<Option<String>, _>("creation").as_deref() == Some(SMART_COLLECTION);
        let name = non_empty(r.get("name"));
        let name = if r.get::<f64, _>("system") == 0.0 {
            name
        } else if name.as_deref() == Some(QUICK_COLLECTION) {
            Some("Quick Collection".to_string())
        } else {
            return None;
        };
        Some((
            r.get::<i64, _>("id"),
            Collection {
                name,
                parent: r.get("parent"),
                smart,
            },
        ))
    })
    .collect())
}

/// Every collection an image of the page is a member of, by its path.
async fn load_albums(
    pool: &SqlitePool,
    locals: &str,
    catalog: &Catalog,
    images: &mut BTreeMap<i64, ImageRow>,
    tables: CollectionTables,
) -> Result<()> {
    let containers = &catalog.containers;
    let Some((_, tree)) = containers
        .collections
        .iter()
        .find(|(t, _)| *t == tables.collections)
    else {
        return Ok(());
    };
    let rows = Sql::dynamic(
        sql_id!("lightroom_render.list_collection_members"),
        format!(
            "SELECT DISTINCT CAST(image AS INTEGER) AS image, \
                CAST(collection AS INTEGER) AS collection \
               FROM {} INDEXED BY {} \
              WHERE image IN (SELECT value FROM json_each(?1))",
            tables.members, tables.members_by_image
        ),
    )
    .query()
    .bind(locals)
    .fetch_all(pool)
    .await
    .with_context(|| format!("read {}", tables.members))?;
    for r in rows {
        let collection: i64 = r.get("collection");
        let Some(image) = images.get_mut(&r.get::<i64, _>("image")) else {
            continue;
        };
        for id in containers.with_parents(tables.collections, collection) {
            image.declare(catalog, tables.collections, Some(id));
        }
        if !tree.get(&collection).is_some_and(|c| !c.smart) {
            continue;
        }
        let path = containers.collection_path(tables.collections, collection);
        if path.is_empty() {
            continue;
        }
        image
            .albums
            .push(path.iter().map(|(_, n)| n.clone()).collect());
        if !image
            .filed
            .iter()
            .any(|f| f.table == tables.collections && f.path == path)
        {
            image.filed.push(Filed {
                table: tables.collections,
                path,
            });
        }
    }
    Ok(())
}

/// The named entries from the top of a tree down to `id`, by following
/// each entry's parent. One with no name (Lightroom's hidden root
/// keyword) is walked through; a loop stops the walk.
fn named_path<'t>(
    mut id: i64,
    entry: impl Fn(i64) -> Option<(Option<&'t str>, Option<i64>)>,
) -> Vec<(i64, String)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    while let Some((name, parent)) = entry(id) {
        if !seen.insert(id) {
            break;
        }
        if let Some(name) = name {
            out.push((id, name.to_string()));
        }
        match parent {
            Some(p) => id = p,
            None => break,
        }
    }
    out.reverse();
    out
}

async fn load_xmp(
    pool: &SqlitePool,
    locals: &str,
    images: &mut BTreeMap<i64, ImageRow>,
) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_xmp",
        "SELECT CAST(image AS INTEGER) AS image, xmp \
           FROM Adobe_AdditionalMetadata INDEXED BY adobe_additionalmetadata_by_image \
          WHERE image IN (SELECT value FROM json_each(?1)) AND xmp IS NOT NULL"
    )
    .query()
    .bind(locals)
    .fetch_all(pool)
    .await
    .context("read Adobe_AdditionalMetadata")?;
    for r in rows {
        if let Some(image) = images.get_mut(&r.get::<i64, _>("image")) {
            image.xmp = r
                .try_get::<Option<Vec<u8>>, _>("xmp")
                .context("read an XMP packet")?;
        }
    }
    Ok(())
}

async fn load_video(
    pool: &SqlitePool,
    locals: &str,
    images: &mut BTreeMap<i64, ImageRow>,
) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_video_durations",
        "SELECT CAST(image AS INTEGER) AS image, CAST(duration AS TEXT) AS duration \
           FROM AgVideoInfo INDEXED BY agvideoinfo_by_image \
          WHERE image IN (SELECT value FROM json_each(?1))"
    )
    .query()
    .bind(locals)
    .fetch_all(pool)
    .await
    .context("read AgVideoInfo")?;
    for r in rows {
        if let Some(image) = images.get_mut(&r.get::<i64, _>("image")) {
            image.duration = non_empty(r.get("duration"));
        }
    }
    Ok(())
}

async fn load_crops(
    pool: &SqlitePool,
    locals: &str,
    images: &mut BTreeMap<i64, ImageRow>,
) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_develop_settings",
        "SELECT CAST(image AS INTEGER) AS image, CAST(text AS TEXT) AS text \
           FROM Adobe_imageDevelopSettings INDEXED BY adobe_imagedevelopsettings_by_image \
          WHERE image IN (SELECT value FROM json_each(?1))"
    )
    .query()
    .bind(locals)
    .fetch_all(pool)
    .await
    .context("read Adobe_imageDevelopSettings")?;
    for r in rows {
        let text: Option<String> = r.get("text");
        if let (Some(image), Some(text)) = (images.get_mut(&r.get::<i64, _>("image")), text) {
            image.crop = crop_of(&text);
        }
    }
    Ok(())
}

/// The crop in a photo's develop settings, the Lua table Lightroom keeps
/// them in (`s = { … CropLeft = 0.19, … }`, one setting a line); `None`
/// when it keeps every pixel unturned. Lightroom leaves out an edge at
/// its default (`CropTop` at 0, `CropRight` at 1), so a missing one is
/// that.
pub fn crop_of(settings: &str) -> Option<Crop> {
    let value = |name: &str, default: f64| -> f64 {
        settings
            .lines()
            .find_map(|line| {
                let (key, value) = line.trim().split_once(" = ")?;
                (key == name).then(|| value.trim_end_matches(',').parse().ok())?
            })
            .unwrap_or(default)
    };
    let crop = Crop {
        left: value("CropLeft", 0.0),
        top: value("CropTop", 0.0),
        right: value("CropRight", 1.0),
        bottom: value("CropBottom", 1.0),
        angle_degrees: value("CropAngle", 0.0),
    };
    let whole = Crop {
        left: 0.0,
        top: 0.0,
        right: 1.0,
        bottom: 1.0,
        angle_degrees: 0.0,
    };
    (crop != whole).then_some(crop)
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real catalog's settings leave out an edge at its default: this
    /// crop's top is 0 and its bottom 1. Settings with no crop, or the
    /// whole picture, keep every pixel.
    #[test]
    fn a_crop_is_read_with_its_missing_edges_at_their_defaults() {
        let settings = "s = { AILook = {  },\n\tCropLeft = 0.191265,\n\tCropRight = 0.804775,\n\tExposure2012 = 0.35,\n}\n";
        assert_eq!(
            crop_of(settings),
            Some(Crop {
                left: 0.191265,
                top: 0.0,
                right: 0.804775,
                bottom: 1.0,
                angle_degrees: 0.0,
            })
        );
        assert_eq!(
            crop_of("s = { AILook = {  },\n\tExposure2012 = 0.35,\n}\n"),
            None
        );
        assert_eq!(
            crop_of("s = {\n\tCropAngle = 0,\n\tCropBottom = 1,\n\tCropLeft = 0,\n}\n"),
            None
        );
        assert_eq!(
            crop_of("s = {\n\tCropAngle = -2.5,\n}\n").map(|c| c.angle_degrees),
            Some(-2.5),
            "a straightened picture with no crop is a crop"
        );
    }

    use datalib_sql::{test_sql, test_sql_id, Sql};
    /// A collection inside a set is named by its path; the quick
    /// collection is one; a smart collection, with no members, and any
    /// other system collection are not; a publish service's collections
    /// are read the same way from their own tables.
    #[tokio::test]
    async fn every_collection_with_members_is_an_album_by_its_path() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for table in ["AgLibraryCollection", "AgLibraryPublishedCollection"] {
            Sql::dynamic(
                test_sql_id!(),
                format!(
                    "CREATE TABLE {table} (id_local INTEGER PRIMARY KEY, creationId, \
                 name, parent INTEGER, systemOnly)"
                ),
            )
            .query()
            .execute(&pool)
            .await
            .unwrap();
            Sql::dynamic(
                test_sql_id!(),
                format!(
                    "CREATE TABLE {table}Image (id_local INTEGER PRIMARY KEY, \
                 collection INTEGER, image INTEGER)"
                ),
            )
            .query()
            .execute(&pool)
            .await
            .unwrap();
        }
        test_sql!(
            "INSERT INTO AgLibraryCollection VALUES \
               (1, 'com.adobe.ag.library.group', 'Shore leave', NULL, '0.0'), \
               (2, 'com.adobe.ag.library.collection', 'Risa', 1, '0.0'), \
               (3, 'com.adobe.ag.library.collection', 'quick collection', NULL, '1.0'), \
               (4, 'com.adobe.ag.library.smart_collection', 'Five Stars', NULL, '0.0'), \
               (5, 'com.adobe.ag.library.collection', 'hidden', NULL, '1.0'); \
             INSERT INTO AgLibraryCollectionImage VALUES (1, 2, 10), (2, 3, 10), (3, 5, 10); \
             INSERT INTO AgLibraryPublishedCollection VALUES \
               (1, 'com.adobe.ag.library.group', 'Flickr', NULL, '0.0'), \
               (2, 'com.adobe.ag.library.collection', 'Photostream', 1, '0.0'); \
             INSERT INTO AgLibraryPublishedCollectionImage VALUES (1, 2, 10), (2, 2, 10);"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        for table in [
            "AgLibraryCollectionImage",
            "AgLibraryPublishedCollectionImage",
        ] {
            let index = datalib_etl_lightroom::schema_raw::CATALOG_INDEXES
                .iter()
                .find(|ix| ix.table == table)
                .unwrap();
            Sql::dynamic(test_sql_id!(), index.create_sql())
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        let mut images: BTreeMap<i64, ImageRow> = [(10, ImageRow::default())].into();
        let library = load_collection_tree(&pool, COLLECTIONS, true)
            .await
            .unwrap();
        let published = load_collection_tree(&pool, PUBLISHED, true).await.unwrap();
        let mut listed: Vec<i64> = library.keys().copied().collect();
        listed.sort();
        assert_eq!(
            listed,
            [1, 2, 3, 4],
            "a system collection but the quick collection is hidden"
        );
        assert!(library[&4].smart && !library[&2].smart);
        let catalog = Catalog {
            containers: Containers {
                collections: vec![
                    ("AgLibraryCollection", library),
                    ("AgLibraryPublishedCollection", published),
                ],
                ..Containers::default()
            },
            ..Catalog::default()
        };
        for tables in [COLLECTIONS, PUBLISHED] {
            load_albums(&pool, "[10]", &catalog, &mut images, tables)
                .await
                .unwrap();
        }
        let filed: Vec<(&str, Vec<i64>)> = images[&10]
            .filed
            .iter()
            .map(|f| (f.table, f.path.iter().map(|(id, _)| *id).collect()))
            .collect();
        assert_eq!(
            filed,
            [
                ("AgLibraryCollection", vec![1, 2]),
                ("AgLibraryCollection", vec![3]),
                ("AgLibraryPublishedCollection", vec![1, 2]),
            ],
            "each collection by its ids, the set above it first"
        );
        let mut albums = images[&10].albums.clone();
        albums.sort();
        assert_eq!(
            albums,
            [
                vec!["Flickr".to_string(), "Photostream".to_string()],
                vec!["Quick Collection".to_string()],
                vec!["Shore leave".to_string(), "Risa".to_string()],
            ]
        );
    }
}

#[cfg(test)]
mod folder_tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    use datalib_sql::test_sql;
    /// Each level of a photo's folder is found by its root and its path
    /// from it, and a level with no row is none; the root itself is its
    /// row whose path is empty.
    #[tokio::test]
    async fn each_level_of_a_folder_is_found_by_its_root_and_path() {
        // One connection: each connection to `:memory:` is a database of its own.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        test_sql!(
            "CREATE TABLE AgLibraryFolder (id_local INTEGER, id_global TEXT, \
             pathFromRoot TEXT, rootFolder INTEGER)"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        test_sql!(
            "INSERT INTO AgLibraryFolder VALUES \
             (1, 'F-ROOT', '', 10), (2, 'F-2369', '2369/', 10), \
             (3, 'F-RISA', '2369/Risa/', 10), (4, 'F-ELSEWHERE', '2369/', 11)"
        )
        .query()
        .execute(&pool)
        .await
        .unwrap();
        let mut catalog = Catalog::default();
        load_folders(&pool, &mut catalog).await.unwrap();
        let ids = |folder: &str| -> Vec<Option<String>> {
            catalog
                .folder_rows(10, Some(folder))
                .into_iter()
                .map(|row| row.and_then(|(_, id)| id.clone()))
                .collect()
        };
        let id = |s: &str| Some(s.to_string());
        assert_eq!(
            ids("2369/Risa/"),
            vec![id("F-ROOT"), id("F-2369"), id("F-RISA")]
        );
        assert_eq!(ids("2369/Vulcan/"), vec![id("F-ROOT"), id("F-2369"), None]);
        pool.close().await;
    }
}
