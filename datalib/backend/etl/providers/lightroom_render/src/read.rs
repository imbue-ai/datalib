//! Read a mirrored catalog at one commit: every image, with everything
//! render shows of it. Lightroom keeps one image's facts in a dozen
//! tables keyed by `id_local`; each is read once and joined here.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use datalib_photo_schema::{Crop, Person, Place, Rect};
use datalib_sql::{sql, sql_id, Sql};

/// The tables render reads, all of them whole: a change to any one
/// renders the catalog again.
pub const TABLES: &[&str] = &[
    "Adobe_images",
    "Adobe_imageDevelopSettings",
    "Adobe_AdditionalMetadata",
    "Adobe_variablesTable",
    "AgLibraryFile",
    "AgLibraryFolder",
    "AgLibraryRootFolder",
    "AgLibraryIPTC",
    "AgHarvestedExifMetadata",
    "AgHarvestedIptcMetadata",
    "AgInternedExifCameraModel",
    "AgInternedExifLens",
    "AgInternedIptcCity",
    "AgInternedIptcState",
    "AgInternedIptcCountry",
    "AgInternedIptcLocation",
    "AgInternedIptcCreator",
    "AgLibraryKeyword",
    "AgLibraryKeywordImage",
    "AgLibraryFace",
    "AgLibraryKeywordFace",
    "AgLibraryCollection",
    "AgLibraryCollectionImage",
    "AgLibraryPublishedCollection",
    "AgLibraryPublishedCollectionImage",
    "AgVideoInfo",
];

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    /// Where Lightroom last had the catalog open.
    pub catalog_path: Option<String>,
    /// Whether the mirror holds the XMP packets, which `skip_xmp` drops.
    pub xmp_mirrored: bool,
    /// By `id_local`, in catalog order.
    pub images: BTreeMap<i64, ImageRow>,
    /// Every container the catalog lists, a photo in it or not.
    pub containers: Containers,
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
}

pub async fn load(pool: &SqlitePool) -> Result<Catalog> {
    let schema = table_sql(pool).await?;
    let has = |t: &str| schema.contains_key(t);
    let xmp_mirrored = schema
        .get("Adobe_AdditionalMetadata")
        .is_some_and(|sql| sql.contains("\"xmp\""));

    let mut images = load_images(pool).await?;
    let folders = load_folder_ids(pool, &mut images).await?;
    let mut roots = load_root_folders(pool).await?;
    for root in &mut roots {
        root.folder_id = folders
            .iter()
            .find(|f| f.root == root.id_local && f.path.is_empty())
            .map(|f| f.id_global.clone());
    }
    let mut containers = Containers {
        roots,
        folders,
        ..Containers::default()
    };
    if has("AgLibraryIPTC") {
        load_iptc(pool, &mut images).await?;
    }
    if has("AgHarvestedExifMetadata") {
        load_exif(pool, &mut images).await?;
    }
    if has("AgHarvestedIptcMetadata") {
        load_place(pool, &mut images).await?;
    }
    if has("AgLibraryKeyword") {
        containers.keywords = load_keyword_tree(pool).await?;
    }
    if has("AgLibraryKeywordImage") {
        load_keywords(
            pool,
            &mut images,
            &containers.keywords,
            has("AgLibraryFace") && has("AgLibraryKeywordFace"),
        )
        .await?;
    }
    for tables in [COLLECTIONS, PUBLISHED] {
        let Some(sql) = schema.get(tables.collections) else {
            continue;
        };
        let tree = load_collection_tree(pool, tables, sql.contains("creationId")).await?;
        if has(tables.members) {
            load_albums(pool, &mut images, tables, &tree).await?;
        }
        containers.collections.push((tables.collections, tree));
    }
    for image in images.values_mut() {
        image.albums.sort();
        image.albums.dedup();
        image
            .filed
            .sort_by(|a, b| (a.table, &a.path).cmp(&(b.table, &b.path)));
        image.filed.dedup();
    }
    if xmp_mirrored {
        load_xmp(pool, &mut images).await?;
    }
    if has("AgVideoInfo") {
        load_video(pool, &mut images).await?;
    }
    if has("Adobe_imageDevelopSettings") {
        load_crops(pool, &mut images).await?;
    }
    let catalog_path = if has("Adobe_variablesTable") {
        sql!(
            "lightroom_render.read_last_scanned_catalog_path",
            "SELECT CAST(value AS TEXT) FROM Adobe_variablesTable \
              WHERE name = 'Adobe_lastScannedCatalogPath' LIMIT 1"
        )
        .query_scalar()
        .fetch_optional(pool)
        .await
        .context("read where the catalog was last opened")?
        .flatten()
    } else {
        None
    };
    Ok(Catalog {
        catalog_path,
        xmp_mirrored,
        images,
        containers,
    })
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

async fn load_images(pool: &SqlitePool) -> Result<BTreeMap<i64, ImageRow>> {
    let rows = sql!(
        "lightroom_render.list_images",
        "SELECT CAST(i.id_local AS INTEGER) AS id_local, CAST(i.id_global AS TEXT) AS id_global, \
                CAST(i.captureTime AS TEXT) AS capture_time, \
                CAST(i.touchTime AS REAL) AS touch_time, CAST(i.rating AS REAL) AS rating, \
                CAST(i.pick AS REAL) AS pick, CAST(i.colorLabels AS TEXT) AS color_label, \
                CAST(i.fileFormat AS TEXT) AS file_format, \
                CAST(i.fileWidth AS REAL) AS width, CAST(i.fileHeight AS REAL) AS height, \
                CAST(i.orientation AS TEXT) AS orientation, \
                CAST(i.copyName AS TEXT) AS copy_name, \
                CAST(f.id_global AS TEXT) AS file_uuid, CAST(f.baseName AS TEXT) AS base_name, \
                CAST(f.extension AS TEXT) AS extension, \
                CAST(fo.pathFromRoot AS TEXT) AS folder, \
                CAST(fo.rootFolder AS INTEGER) AS root_local, \
                CAST(rf.absolutePath AS TEXT) AS root_absolute, \
                CAST(rf.relativePathFromCatalog AS TEXT) AS root_relative \
           FROM Adobe_images i \
           JOIN AgLibraryFile f ON f.id_local = i.rootFile \
           LEFT JOIN AgLibraryFolder fo ON fo.id_local = f.folder \
           LEFT JOIN AgLibraryRootFolder rf ON rf.id_local = fo.rootFolder"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read Adobe_images")?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let id_local: i64 = r.get("id_local");
            let image = ImageRow {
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
                folder: non_empty(r.get("folder")),
                root_local: r.get("root_local"),
                root_absolute: non_empty(r.get("root_absolute")),
                root_relative: non_empty(r.get("root_relative")),
                ..ImageRow::default()
            };
            (id_local, image)
        })
        .collect())
}

/// Every root folder, a photo under it or not.
async fn load_root_folders(pool: &SqlitePool) -> Result<Vec<RootFolder>> {
    let rows = sql!(
        "lightroom_render.list_root_folders",
        "SELECT CAST(id_local AS INTEGER) AS id, CAST(absolutePath AS TEXT) AS absolute \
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
            })
        })
        .collect())
}

/// Each level of each photo's folder, by its `AgLibraryFolder` row: the
/// catalog keeps one per folder it knows, keyed by its root and its path
/// under it (`2369/`, `2369/Risa/`). Returns every such row, a photo in
/// it or not.
async fn load_folder_ids(
    pool: &SqlitePool,
    images: &mut BTreeMap<i64, ImageRow>,
) -> Result<Vec<FolderRow>> {
    let rows = sql!(
        "lightroom_render.list_folder_ids",
        "SELECT CAST(rootFolder AS INTEGER) AS root, CAST(pathFromRoot AS TEXT) AS path, \
                CAST(id_global AS TEXT) AS id \
           FROM AgLibraryFolder"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read AgLibraryFolder")?;
    let ids: HashMap<(i64, String), String> = rows
        .into_iter()
        .filter_map(|r| {
            let root: Option<i64> = r.get("root");
            let path: Option<String> = r.get("path");
            let id: Option<String> = r.get("id");
            Some((
                (root?, path.unwrap_or_default()),
                id.filter(|i| !i.is_empty())?,
            ))
        })
        .collect();
    for image in images.values_mut() {
        let Some(root) = image.root_local else {
            continue;
        };
        image.root_folder_id = ids.get(&(root, String::new())).cloned();
        image.folder_ids = folder_levels(image.folder.as_deref())
            .map(|(_, path)| ids.get(&(root, path)).cloned())
            .collect();
    }
    let mut folders: Vec<FolderRow> = ids
        .into_iter()
        .map(|((root, path), id_global)| FolderRow {
            root,
            path,
            id_global,
        })
        .collect();
    folders.sort_by(|a, b| (a.root, &a.path).cmp(&(b.root, &b.path)));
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

async fn load_iptc(pool: &SqlitePool, images: &mut BTreeMap<i64, ImageRow>) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_iptc_captions",
        "SELECT CAST(image AS INTEGER) AS image, CAST(caption AS TEXT) AS caption, \
                CAST(copyright AS TEXT) AS copyright \
           FROM AgLibraryIPTC"
    )
    .query()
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

async fn load_exif(pool: &SqlitePool, images: &mut BTreeMap<i64, ImageRow>) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_exif",
        "SELECT CAST(e.image AS INTEGER) AS image, CAST(e.hasGPS AS INTEGER) AS has_gps, \
                CAST(e.gpsLatitude AS REAL) AS lat, CAST(e.gpsLongitude AS REAL) AS lng, \
                CAST(e.isoSpeedRating AS REAL) AS iso, CAST(e.shutterSpeed AS REAL) AS shutter, \
                CAST(e.aperture AS REAL) AS aperture, CAST(e.focalLength AS REAL) AS focal, \
                CAST(cm.value AS TEXT) AS camera, CAST(l.value AS TEXT) AS lens \
           FROM AgHarvestedExifMetadata e \
           LEFT JOIN AgInternedExifCameraModel cm ON cm.id_local = e.cameraModelRef \
           LEFT JOIN AgInternedExifLens l ON l.id_local = e.lensRef"
    )
    .query()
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
            image.camera = non_empty(r.get("camera"));
            image.lens = non_empty(r.get("lens"));
        }
    }
    Ok(())
}

async fn load_place(pool: &SqlitePool, images: &mut BTreeMap<i64, ImageRow>) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_iptc_places",
        "SELECT CAST(h.image AS INTEGER) AS image, \
                CAST(ci.value AS TEXT) AS city, CAST(st.value AS TEXT) AS state, \
                CAST(co.value AS TEXT) AS country, CAST(lo.value AS TEXT) AS location, \
                CAST(cr.value AS TEXT) AS creator \
           FROM AgHarvestedIptcMetadata h \
           LEFT JOIN AgInternedIptcCity ci ON ci.id_local = h.cityRef \
           LEFT JOIN AgInternedIptcState st ON st.id_local = h.stateRef \
           LEFT JOIN AgInternedIptcCountry co ON co.id_local = h.countryRef \
           LEFT JOIN AgInternedIptcLocation lo ON lo.id_local = h.locationRef \
           LEFT JOIN AgInternedIptcCreator cr ON cr.id_local = h.creatorRef"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read AgHarvestedIptcMetadata")?;
    for r in rows {
        if let Some(image) = images.get_mut(&r.get::<i64, _>("image")) {
            image.place = Place {
                location: non_empty(r.get("location")),
                city: non_empty(r.get("city")),
                state: non_empty(r.get("state")),
                country: non_empty(r.get("country")),
            };
            image.creator = non_empty(r.get("creator"));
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
}

async fn load_keyword_tree(pool: &SqlitePool) -> Result<HashMap<i64, Keyword>> {
    Ok(sql!(
        "lightroom_render.list_keywords",
        "SELECT CAST(id_local AS INTEGER) AS id, CAST(name AS TEXT) AS name, \
                CAST(parent AS INTEGER) AS parent, CAST(keywordType AS TEXT) AS kind \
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
            },
        )
    })
    .collect())
}

/// Keywords as paths from the top of the tree, and people: a face named
/// with a person keyword, or the keyword alone where no face was drawn.
async fn load_keywords(
    pool: &SqlitePool,
    images: &mut BTreeMap<i64, ImageRow>,
    tree: &HashMap<i64, Keyword>,
    faces: bool,
) -> Result<()> {
    let path = |id: i64| {
        named_path(id, |id| {
            tree.get(&id).map(|k| (k.name.as_deref(), k.parent))
        })
    };

    if faces {
        let rows = sql!(
            "lightroom_render.list_face_regions",
            "SELECT CAST(f.image AS INTEGER) AS image, CAST(kf.tag AS INTEGER) AS tag, \
                    CAST(f.tl_x AS REAL) AS left_, CAST(f.tl_y AS REAL) AS top, \
                    CAST(f.br_x AS REAL) AS right_, CAST(f.br_y AS REAL) AS bottom \
               FROM AgLibraryFace f JOIN AgLibraryKeywordFace kf ON kf.face = f.id_local \
              WHERE COALESCE(CAST(kf.userPick AS REAL), 0) = 1 \
                AND COALESCE(CAST(kf.userReject AS REAL), 0) = 0 \
              ORDER BY f.image, f.id_local"
        )
        .query()
        .fetch_all(pool)
        .await
        .context("read AgLibraryFace")?;
        for r in rows {
            let Some(image) = images.get_mut(&r.get::<i64, _>("image")) else {
                continue;
            };
            let tag: i64 = r.get("tag");
            let Some(name) = tree.get(&tag).and_then(|k| k.name.clone()) else {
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
            image.people.push(Person { name, face });
        }
    }

    let rows = sql!(
        "lightroom_render.list_image_keywords",
        "SELECT CAST(image AS INTEGER) AS image, CAST(tag AS INTEGER) AS tag \
           FROM AgLibraryKeywordImage ORDER BY image, tag"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read AgLibraryKeywordImage")?;
    for r in rows {
        let Some(image) = images.get_mut(&r.get::<i64, _>("image")) else {
            continue;
        };
        let tag: i64 = r.get("tag");
        let Some(keyword) = tree.get(&tag) else {
            continue;
        };
        match (&keyword.name, keyword.person) {
            (Some(name), true) => {
                image.pictured.push(tag);
                if !image.people.iter().any(|p| &p.name == name) {
                    image.people.push(Person {
                        name: name.clone(),
                        face: None,
                    });
                }
            }
            (Some(_), false) => {
                let path = path(tag);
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
    for image in images.values_mut() {
        image.keywords.sort();
        image.keywords.dedup();
        image.pictured.sort_unstable();
        image.pictured.dedup();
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
}

const COLLECTIONS: CollectionTables = CollectionTables {
    collections: "AgLibraryCollection",
    members: "AgLibraryCollectionImage",
};

const PUBLISHED: CollectionTables = CollectionTables {
    collections: "AgLibraryPublishedCollection",
    members: "AgLibraryPublishedCollectionImage",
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

/// Every collection an image is a member of, by its path.
async fn load_albums(
    pool: &SqlitePool,
    images: &mut BTreeMap<i64, ImageRow>,
    tables: CollectionTables,
    tree: &HashMap<i64, Collection>,
) -> Result<()> {
    let path = |id: i64| {
        named_path(id, |id| {
            tree.get(&id).map(|c| (c.name.as_deref(), c.parent))
        })
    };
    let rows = Sql::dynamic(
        sql_id!("lightroom_render.list_collection_members"),
        format!(
            "SELECT DISTINCT CAST(image AS INTEGER) AS image, \
                CAST(collection AS INTEGER) AS collection FROM {}",
            tables.members
        ),
    )
    .query()
    .fetch_all(pool)
    .await
    .with_context(|| format!("read {}", tables.members))?;
    for r in rows {
        let collection: i64 = r.get("collection");
        if !tree.get(&collection).is_some_and(|c| !c.smart) {
            continue;
        }
        let path = path(collection);
        if let (Some(image), false) = (images.get_mut(&r.get::<i64, _>("image")), path.is_empty()) {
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

async fn load_xmp(pool: &SqlitePool, images: &mut BTreeMap<i64, ImageRow>) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_xmp",
        "SELECT CAST(image AS INTEGER) AS image, xmp FROM Adobe_AdditionalMetadata \
          WHERE xmp IS NOT NULL"
    )
    .query()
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

async fn load_video(pool: &SqlitePool, images: &mut BTreeMap<i64, ImageRow>) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_video_durations",
        "SELECT CAST(image AS INTEGER) AS image, CAST(duration AS TEXT) AS duration \
           FROM AgVideoInfo"
    )
    .query()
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

async fn load_crops(pool: &SqlitePool, images: &mut BTreeMap<i64, ImageRow>) -> Result<()> {
    let rows = sql!(
        "lightroom_render.list_develop_settings",
        "SELECT CAST(image AS INTEGER) AS image, CAST(text AS TEXT) AS text \
           FROM Adobe_imageDevelopSettings"
    )
    .query()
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
        load_albums(&pool, &mut images, COLLECTIONS, &library)
            .await
            .unwrap();
        load_albums(&pool, &mut images, PUBLISHED, &published)
            .await
            .unwrap();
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
        let image = |folder: &str| ImageRow {
            root_local: Some(10),
            folder: Some(folder.into()),
            ..ImageRow::default()
        };
        let mut images = BTreeMap::from([(1, image("2369/Risa/")), (2, image("2369/Vulcan/"))]);
        load_folder_ids(&pool, &mut images).await.unwrap();
        let id = |s: &str| Some(s.to_string());
        assert_eq!(images[&1].folder_ids, vec![id("F-2369"), id("F-RISA")]);
        assert_eq!(images[&2].folder_ids, vec![id("F-2369"), None]);
        assert_eq!(images[&1].root_folder_id, id("F-ROOT"));
        pool.close().await;
    }
}
