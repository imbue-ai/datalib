//! A Lightroom catalog as nodes: each photo, the folder it sits in, the
//! keywords, people and collections it is filed under, and the catalog
//! itself.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl::doltlite_raw;
use datalib_etl_lightroom::schema_raw::FOLDER_BY_ROOT_AND_PATH as AT;
use datalib_etl_organize::{
    blob, text, value, Column, Function, Output, Reader, Row, Source, Table, Units,
};
use datalib_etl_photo_common::rows::{self, said};
use datalib_etl_photo_common::{PhotoSource, Section};
use datalib_etl_render::indexed_markdown::blocking;
use datalib_id::IdNamespace;
use datalib_schema::problems::{Problem, Severity};
use datalib_schema::providers::Provider;
use datalib_sql::sql;
use datalib_time::NamedZone;

use crate::folders;
use crate::kinds;
use crate::photo::{self, Facts, Folder, Root};
use crate::trees::{Tree, COLLECTION_TREE, KEYWORD_TREE, PUBLISHED_TREE};
use crate::xmp;

/// Bump when what this crate writes changes, so that everything stored is
/// built again.
pub const RENDER_VERSION: u32 = 22;

pub static IMAGES: Table = Table {
    name: "Adobe_images",
    key: "id_global",
    columns: &[
        text("id_local"),
        text("rootFile"),
        text("captureTime"),
        text("touchTime"),
        text("rating"),
        text("pick"),
        text("colorLabels"),
        text("fileFormat"),
        text("fileWidth"),
        text("fileHeight"),
        text("orientation"),
        text("copyName"),
    ],
};

/// A row that a photo, or a row of its own, names by `id_local`.
const fn named(name: &'static str, columns: &'static [Column]) -> Table {
    Table {
        name,
        key: "id_local",
        columns,
    }
}

/// The rows of one photo, by its `id_local`.
const fn of_photo(name: &'static str, columns: &'static [Column]) -> Table {
    Table {
        name,
        key: "image",
        columns,
    }
}

pub static FILES: Table = named(
    "AgLibraryFile",
    &[
        text("id_global"),
        text("baseName"),
        text("extension"),
        text("folder"),
    ],
);
pub static FOLDERS: Table = named(
    "AgLibraryFolder",
    &[
        text("id_global"),
        text("rootFolder"),
        text("pathFromRoot"),
        value(&AT),
    ],
);
pub static ROOTS: Table = named(
    "AgLibraryRootFolder",
    &[text("absolutePath"), text("relativePathFromCatalog")],
);

pub static IPTC: Table = of_photo("AgLibraryIPTC", &[text("caption"), text("copyright")]);
pub static EXIF: Table = of_photo(
    "AgHarvestedExifMetadata",
    &[
        text("hasGPS"),
        text("gpsLatitude"),
        text("gpsLongitude"),
        text("isoSpeedRating"),
        text("shutterSpeed"),
        text("aperture"),
        text("focalLength"),
        text("cameraModelRef"),
        text("lensRef"),
    ],
);
/// Where a photo is of, and who made it.
pub static PLACES: Table = of_photo(
    "AgHarvestedIptcMetadata",
    &[
        text("locationRef"),
        text("cityRef"),
        text("stateRef"),
        text("countryRef"),
        text("creatorRef"),
    ],
);
/// A mirror made with `skip_xmp` lacks the column.
pub static XMP: Table = of_photo("Adobe_AdditionalMetadata", &[blob("xmp").optional()]);
pub static VIDEOS: Table = of_photo("AgVideoInfo", &[text("duration")]);
pub static DEVELOP: Table = of_photo("Adobe_imageDevelopSettings", &[text("text")]);
pub static FACES: Table = of_photo(
    "AgLibraryFace",
    &[
        text("id_local"),
        text("tl_x"),
        text("tl_y"),
        text("br_x"),
        text("br_y"),
    ],
);
/// Whom a face is or might be, by the face.
pub static FACE_KEYWORDS: Table = Table {
    name: "AgLibraryKeywordFace",
    key: "face",
    columns: &[text("tag"), text("userPick"), text("userReject")],
};
pub static KEYWORD_IMAGES: Table = of_photo("AgLibraryKeywordImage", &[text("tag")]);
pub static COLLECTION_IMAGES: Table = of_photo("AgLibraryCollectionImage", &[text("collection")]);
pub static PUBLISHED_IMAGES: Table =
    of_photo("AgLibraryPublishedCollectionImage", &[text("collection")]);

pub static KEYWORDS: Table = named(
    "AgLibraryKeyword",
    &[
        text("id_global"),
        text("name"),
        text("parent"),
        text("keywordType"),
    ],
);
const COLLECTION: &[Column] = &[
    text("name"),
    text("parent"),
    text("systemOnly"),
    text("creationId").optional(),
];
pub static COLLECTIONS: Table = named("AgLibraryCollection", COLLECTION);
/// Each publish service's.
pub static PUBLISHED: Table = named("AgLibraryPublishedCollection", COLLECTION);

/// Each value Lightroom keeps once, for the rows above to name.
const VALUE: &[Column] = &[text("value")];
pub static CAMERAS: Table = named("AgInternedExifCameraModel", VALUE);
pub static LENSES: Table = named("AgInternedExifLens", VALUE);
pub static LOCATIONS: Table = named("AgInternedIptcLocation", VALUE);
pub static CITIES: Table = named("AgInternedIptcCity", VALUE);
pub static STATES: Table = named("AgInternedIptcState", VALUE);
pub static COUNTRIES: Table = named("AgInternedIptcCountry", VALUE);
pub static CREATORS: Table = named("AgInternedIptcCreator", VALUE);

pub static VARIABLES: Table = Table {
    name: "Adobe_variablesTable",
    key: "name",
    columns: VALUE,
};
/// The variable that says where Lightroom last had the catalog open.
const CATALOG_PATH: &str = "Adobe_lastScannedCatalogPath";

/// Every level of every folder, as [`AT`] writes it: the catalog may have a
/// row for `1/Enterprise/Bridge/` and none for `1/Enterprise/`.
static LEVELS: Table = Table {
    name: "organize_lightroom_levels",
    key: "folder_and_depth",
    columns: &[text("level").indexed()],
};

static FUNCTIONS: &[Function] = &[
    Function::new("levels", Units::Rows(&FOLDERS)).writes(&LEVELS),
    // A root folder by its id, and any other by its level.
    Function::new("folder", Units::Rows(&ROOTS)).and(Units::Values(&LEVELS, "level")),
    // A person is a keyword.
    Function::new("keyword", Units::Rows(&KEYWORDS)),
    Function::new("collection", Units::Rows(&COLLECTIONS)),
    Function::new("published", Units::Rows(&PUBLISHED)),
    Function::new("photo", Units::Rows(&IMAGES)),
    // The catalog and the four sections it lists the others under.
    Function::new("catalog", Units::One("catalog")),
];

const fn section(key: &'static str, name: &'static str) -> Section {
    Section { key, name }
}
const IN_FOLDERS: Section = section("folders", "Folders");
pub const IN_KEYWORDS: Section = section("keywords", "Keywords");
const IN_PEOPLE: Section = section("people", "People");
pub const IN_COLLECTIONS: Section = section("collections", "Collections");

pub struct Lightroom {
    pub(crate) source: PhotoSource,
    /// The zone of a photo that records none.
    capture_time_zone: Option<String>,
    /// Where the catalog is, over where it says it was.
    catalog_path: Option<String>,
    /// Whether the mirror has the XMP packets.
    has_xmp: bool,
}

impl Lightroom {
    pub fn new(
        source_id: String,
        capture_time_zone: Option<String>,
        catalog_path: Option<String>,
        has_xmp: bool,
    ) -> Self {
        Lightroom {
            source: PhotoSource {
                source_id,
                provider: Provider::Lightroom,
                label: "Lightroom",
                ids: IdNamespace::Lightroom,
                photo: "image",
                library: ("catalog", kinds::LIGHTROOM_CATALOG),
                section: kinds::LIGHTROOM_SECTION,
                no_time_zone: " and the source names none (`capture_time_zone`)",
            },
            capture_time_zone,
            catalog_path,
            has_xmp,
        }
    }

    /// One over the store `raw_db`, which alone says whether it was made
    /// with `skip_xmp`.
    pub fn of_store(
        source_id: String,
        capture_time_zone: Option<String>,
        catalog_path: Option<String>,
        raw_db: &Path,
    ) -> Result<Self> {
        let has_xmp = blocking(has_xmp(raw_db))?;
        Ok(Lightroom::new(
            source_id,
            capture_time_zone,
            catalog_path,
            has_xmp,
        ))
    }
}

async fn has_xmp(raw_db: &Path) -> Result<bool> {
    if !raw_db.exists() {
        return Ok(false);
    }
    let Some(store) = doltlite_raw::open_reader(raw_db, None).await? else {
        return Ok(false);
    };
    let found = sql!(
        "lightroom_render.check_xmp_is_mirrored",
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('Adobe_AdditionalMetadata') \
          WHERE name = 'xmp')"
    );
    let found = found.query_scalar().fetch_one(store.pool()).await;
    store.close().await;
    Ok(found?)
}

#[async_trait]
impl Source for Lightroom {
    fn id(&self) -> &str {
        &self.source.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        let params = serde_json::json!({
            "capture_time_zone": self.capture_time_zone,
            "catalog_path": self.catalog_path,
            "has_xmp": self.has_xmp,
        });
        params.to_string()
    }
    fn raw(&self) -> Vec<&'static Table> {
        [vec![&IMAGES, &FILES], self.optional()].concat()
    }
    fn optional(&self) -> Vec<&'static Table> {
        vec![
            &FOLDERS,
            &ROOTS,
            &IPTC,
            &EXIF,
            &PLACES,
            &XMP,
            &VIDEOS,
            &DEVELOP,
            &FACES,
            &FACE_KEYWORDS,
            &KEYWORD_IMAGES,
            &COLLECTION_IMAGES,
            &PUBLISHED_IMAGES,
            &KEYWORDS,
            &COLLECTIONS,
            &PUBLISHED,
            &CAMERAS,
            &LENSES,
            &LOCATIONS,
            &CITIES,
            &STATES,
            &COUNTRIES,
            &CREATORS,
            &VARIABLES,
        ]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        match name {
            "levels" => levels(unit, read).await,
            "folder" => self.folder(unit, read).await,
            "keyword" => self.listed(&KEYWORD_TREE, unit, read).await,
            "collection" => self.listed(&COLLECTION_TREE, unit, read).await,
            "published" => self.listed(&PUBLISHED_TREE, unit, read).await,
            "photo" => self.photo(unit, read).await,
            "catalog" => self.catalog(read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

async fn levels(folder: &str, read: &Reader) -> Result<Output> {
    let Some(row) = read.get(&FOLDERS, folder).await? else {
        return Ok(Output::default());
    };
    let (Some(root), Some(path)) = (row.get("rootFolder"), row.get("pathFromRoot")) else {
        return Ok(Output::default());
    };
    let levels = folders::levels(path).into_iter().enumerate();
    let rows = levels.map(|(depth, level)| {
        let row = LEVELS.row(format!("{folder} {depth}"));
        row.set("level", format!("{root}/{level}"))
    });
    Ok(Output::rows(rows))
}

impl Lightroom {
    /// The uuid of the folder at `path` of `root`, and its catalog id, which
    /// a rename or a move inside Lightroom keeps; one the catalog has no row
    /// for is named by where it is. A root folder is its own
    /// `AgLibraryFolder` row, the one with no path: Lightroom replaces its
    /// `AgLibraryRootFolder` row when a catalog is pointed at a folder.
    async fn folder_uuid(
        &self,
        root: &Row,
        path: &str,
        read: &Reader,
    ) -> Result<(String, Option<String>)> {
        let at = format!("{}/{path}", root.key());
        let rows = read.list(&FOLDERS, AT.name, &at).await?;
        let id = rows.iter().find_map(|row| said(row, "id_global"));
        let uuid = match &id {
            Some(id) => self.source.uuid(FOLDERS.name, id),
            None => {
                let absolute = said(root, "absolutePath").unwrap_or_default();
                self.source.uuid("folder", format!("{absolute}\0{path}"))
            }
        };
        Ok((uuid, id))
    }

    async fn folder(&self, unit: &str, read: &Reader) -> Result<Output> {
        let (root, path) = unit.split_once('/').unwrap_or((unit, ""));
        let Some((root, absolute)) = root_of(root, read).await? else {
            return Ok(Output::default());
        };
        let (uuid, id) = self.folder_uuid(&root, path, read).await?;
        let (name, within) = match folders::split(path) {
            Some((above, name)) => (name, self.folder_uuid(&root, above, read).await?.0),
            None => (
                folders::root_name(&absolute),
                self.source.section_uuid(IN_FOLDERS),
            ),
        };
        let upstream = id.as_deref().map(|id| (FOLDERS.name, id));
        let kind = kinds::LIGHTROOM_FOLDER;
        let node = self.source.place(kind, uuid, name, upstream, &within)?;
        Ok(Output::nodes([node]))
    }

    /// An entry of `tree`, under the nearest one above it that has a name. A
    /// person is under People, whatever their keyword is under.
    async fn listed(&self, tree: &Tree, unit: &str, read: &Reader) -> Result<Output> {
        let id = unit.parse()?;
        let path = read.settle(|known| Ok(tree.path(known, id))).await?;
        let mut path = path.unwrap_or_default();
        let Some(it) = path.pop() else {
            return Ok(Output::default());
        };
        let within = match path.last() {
            _ if it.kind == kinds::LIGHTROOM_PERSON => self.source.section_uuid(IN_PEOPLE),
            Some(above) => self.source.uuid(tree.table.name, above.id.to_string()),
            None => self.source.section_uuid(tree.section),
        };
        let uuid = self.source.uuid(tree.table.name, unit);
        let upstream = Some((tree.table.name, unit));
        let node = self
            .source
            .place(it.kind, uuid, &it.name, upstream, &within)?;
        Ok(Output::nodes([node]))
    }

    /// Where the catalog is, as the source says, else where Lightroom last
    /// had it open.
    async fn catalog_path(&self, read: &Reader) -> Result<Option<String>> {
        if self.catalog_path.is_some() {
            return Ok(self.catalog_path.clone());
        }
        let row = read.get(&VARIABLES, CATALOG_PATH).await?;
        Ok(row.and_then(|row| said(&row, "value")))
    }

    async fn catalog(&self, read: &Reader) -> Result<Output> {
        if !self.has_xmp {
            let what = Problem::lossy_explained(
                "skip_xmp",
                Some("xmp".to_string()),
                "the mirror leaves out each photo's XMP (`skip_xmp`), which is the only place \
                 Lightroom keeps a title and the time zone a photo was taken in",
            );
            read.report_row(&XMP, "xmp", Severity::Warning, what);
        }
        let path = self.catalog_path(read).await?;
        let sections = [IN_FOLDERS, IN_KEYWORDS, IN_PEOPLE, IN_COLLECTIONS];
        let name = path.as_deref().and_then(catalog_name);
        Ok(Output::nodes(self.source.library(name, &sections)?))
    }

    async fn photo(&self, id_global: &str, read: &Reader) -> Result<Output> {
        let Some(image) = read.get(&IMAGES, id_global).await? else {
            return Ok(Output::default());
        };
        let file = image.get("rootFile").unwrap_or_default();
        let Some(file) = read.get(&FILES, file).await? else {
            return Ok(Output::default());
        };
        let folder = self.folder_of(&file, read).await?;
        let id = image.get("id_local").unwrap_or_default();
        let mut faces = Vec::new();
        for face in read.list(&FACES, FACES.key, id).await? {
            let id = face.get("id_local").unwrap_or_default();
            let named = read.list(&FACE_KEYWORDS, FACE_KEYWORDS.key, id).await?;
            faces.push((face, named));
        }
        faces.sort_by_key(|(face, _)| rows::id(face, "id_local"));
        let mut filed = Vec::new();
        for tree in [&KEYWORD_TREE, &COLLECTION_TREE, &PUBLISHED_TREE] {
            filed.push((tree, entries(tree, id, read).await?));
        }
        let xmp = read.get(&XMP, id).await?;
        let facts = Facts {
            folder,
            faces,
            iptc: read.get(&IPTC, id).await?,
            exif: read.get(&EXIF, id).await?,
            place: read.get(&PLACES, id).await?,
            video: read.get(&VIDEOS, id).await?,
            develop: read.get(&DEVELOP, id).await?,
            filed,
            catalog: self.catalog_path(read).await?,
            xmp: xmp
                .and_then(|row| row.bytes("xmp"))
                .and_then(|packet| xmp::decompress(&packet))
                .map(|packet| xmp::fields(&packet))
                .unwrap_or_default(),
            image,
            file,
        };
        let zone = self.capture_time_zone.as_deref().and_then(NamedZone::get);
        let doc = read.settle(|known| Ok(photo::doc(&self.source, zone.as_ref(), &facts, known)));
        Ok(Output::nodes([self.source.photo(doc.await?)?]))
    }

    async fn folder_of(&self, file: &Row, read: &Reader) -> Result<Option<Folder>> {
        let folder = file.get("folder").unwrap_or_default();
        let Some(folder) = read.get(&FOLDERS, folder).await? else {
            return Ok(None);
        };
        let path = said(&folder, "pathFromRoot").unwrap_or_default();
        let root = folder.get("rootFolder").unwrap_or_default();
        let root = match root_of(root, read).await? {
            Some((root, absolute)) => {
                let level = folders::levels(&path).pop().unwrap_or_default();
                Some(Root {
                    folder: self.folder_uuid(&root, &level, read).await?.0,
                    absolute,
                    relative: said(&root, "relativePathFromCatalog"),
                })
            }
            None => None,
        };
        Ok(Some(Folder { path, root }))
    }
}

/// The root folder `id` and where it is; none for one that says nowhere.
async fn root_of(id: &str, read: &Reader) -> Result<Option<(Row, String)>> {
    let row = read.get(&ROOTS, id).await?;
    Ok(row.and_then(|row| said(&row, "absolutePath").map(|at| (row, at))))
}

/// The entries of `tree` the photo `id` is in, in order.
async fn entries(tree: &Tree, id: &str, read: &Reader) -> Result<BTreeSet<i64>> {
    let rows = read.list(tree.photos, tree.photos.key, id).await?;
    Ok(rows
        .iter()
        .filter_map(|row| rows::id(row, tree.entry))
        .collect())
}

/// The catalog file's name without its folder or `.lrcat`.
fn catalog_name(path: &str) -> Option<String> {
    let file = path.rsplit(['/', '\\']).next()?;
    let name = file.strip_suffix(".lrcat").unwrap_or(file);
    (!name.is_empty()).then(|| name.to_string())
}
