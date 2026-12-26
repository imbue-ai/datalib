//! An Apple Photos library as nodes: each photo, the albums and folders,
//! the keywords and the people it is filed under, and the library itself.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl::doltlite_raw;
use datalib_etl_apple_photos::joins::{Join, JoinTables};
use datalib_etl_organize::{text, Function, Output, Reader, Source, Table, Units};
use datalib_etl_photo_common::rows::{id, is_set};
use datalib_etl_photo_common::{PhotoSource, Section};
use datalib_etl_render::indexed_markdown::blocking;
use datalib_id::IdNamespace;
use datalib_schema::providers::Provider;

use crate::filed::{self, album_path, Listed};
use crate::kinds;
use crate::photo::{self, Facts};

/// Bump when what this crate writes changes, so that everything stored is
/// built again.
pub const RENDER_VERSION: u32 = 7;

pub static ASSETS: Table = Table {
    name: "ZASSET",
    key: "ZUUID",
    columns: &[
        text("Z_PK"),
        text("ZTRASHEDSTATE"),
        text("ZKIND"),
        text("ZFAVORITE"),
        text("ZDATECREATED"),
        text("ZMODIFICATIONDATE"),
        text("ZDURATION"),
        text("ZLATITUDE"),
        text("ZLONGITUDE"),
        text("ZWIDTH"),
        text("ZHEIGHT"),
        text("ZDIRECTORY"),
        text("ZFILENAME"),
    ],
};
/// More of one photo.
pub static ATTRIBUTES: Table = Table {
    name: "ZADDITIONALASSETATTRIBUTES",
    key: "ZASSET",
    columns: &[
        text("Z_PK"),
        text("ZORIGINALFILENAME"),
        text("ZTITLE"),
        text("ZTIMEZONEOFFSET"),
        text("ZORIGINALWIDTH"),
        text("ZORIGINALHEIGHT"),
    ],
};
/// A photo's caption, by its attributes row.
pub static CAPTIONS: Table = Table {
    name: "ZASSETDESCRIPTION",
    key: "ZASSETATTRIBUTES",
    columns: &[text("ZLONGDESCRIPTION")],
};
pub static EXIF: Table = Table {
    name: "ZEXTENDEDATTRIBUTES",
    key: "ZASSET",
    columns: &[
        text("ZISO"),
        text("ZAPERTURE"),
        text("ZSHUTTERSPEED"),
        text("ZFOCALLENGTH"),
        text("ZCAMERAMAKE"),
        text("ZCAMERAMODEL"),
        text("ZLENSMODEL"),
    ],
};
/// Every face in a photo, by the photo.
pub static FACES: Table = Table {
    name: "ZDETECTEDFACE",
    key: "ZASSETFORFACE",
    columns: &[
        text("ZPERSONFORFACE"),
        text("ZCENTERX"),
        text("ZCENTERY"),
        text("ZSIZE"),
    ],
};
pub static ALBUMS: Table = Table {
    name: "ZGENERICALBUM",
    key: "Z_PK",
    columns: &[
        text("ZUUID"),
        text("ZKIND"),
        text("ZTRASHEDSTATE"),
        text("ZPARENTFOLDER"),
        text("ZTITLE"),
    ],
};
pub static KEYWORDS: Table = Table {
    name: "ZKEYWORD",
    key: "Z_PK",
    columns: &[text("ZUUID"), text("ZTITLE")],
};
pub static PEOPLE: Table = Table {
    name: "ZPERSON",
    key: "Z_PK",
    columns: &[text("ZPERSONUUID"), text("ZFULLNAME"), text("ZDISPLAYNAME")],
};

static FUNCTIONS: &[Function] = &[
    Function::new("photo", Units::Rows(&ASSETS)),
    Function::new("album", Units::Rows(&ALBUMS)),
    Function::new("keyword", Units::Rows(&KEYWORDS)),
    Function::new("person", Units::Rows(&PEOPLE)),
    // The library and the three sections it lists the others under.
    Function::new("library", Units::One("library")),
];

const IN_ALBUMS: Section = Section {
    key: "albums",
    name: "Albums",
};
const IN_KEYWORDS: Section = Section {
    key: "keywords",
    name: "Keywords",
};
const IN_PEOPLE: Section = Section {
    key: "people",
    name: "People",
};

pub struct ApplePhotos {
    pub(crate) source: PhotoSource,
    /// The `.photoslibrary` bundle, where one was configured.
    pub(crate) library: Option<String>,
    /// By a photo's attributes row.
    keywords_of: Option<Joined>,
    albums_of: Option<Joined>,
}

/// A join table, by the photo, and what it calls the other side.
#[derive(Clone, Copy)]
struct Joined {
    table: &'static Table,
    other: &'static str,
}

impl Joined {
    /// A process renders one store, so the names of its two are kept for
    /// good.
    fn by_photo(join: &Join) -> Self {
        let kept = |name: &str| -> &'static str { Box::leak(name.into()) };
        let other = kept(&join.other);
        let table = Table {
            name: kept(&join.table),
            key: kept(&join.photo),
            columns: Box::leak(Box::new([text(other)])),
        };
        Joined {
            table: Box::leak(Box::new(table)),
            other,
        }
    }
}

impl ApplePhotos {
    pub fn new(source_id: String, library: Option<String>, joins: &JoinTables) -> Self {
        ApplePhotos {
            source: PhotoSource {
                source_id,
                provider: Provider::ApplePhotos,
                label: "Apple Photos",
                ids: IdNamespace::ApplePhotos,
                photo: "asset",
                library: ("library", kinds::APPLE_PHOTOS_LIBRARY),
                section: kinds::APPLE_PHOTOS_SECTION,
                no_time_zone: " in the library",
            },
            library,
            keywords_of: joins.keywords.as_ref().map(Joined::by_photo),
            albums_of: joins.albums.as_ref().map(Joined::by_photo),
        }
    }

    /// One over the store `raw_db`, which alone says what its join tables
    /// are called.
    pub fn of_store(source_id: String, library: Option<String>, raw_db: &Path) -> Result<Self> {
        let joins = blocking(join_tables(raw_db))?;
        Ok(ApplePhotos::new(source_id, library, &joins))
    }
}

async fn join_tables(raw_db: &Path) -> Result<JoinTables> {
    if !raw_db.exists() {
        return Ok(JoinTables::default());
    }
    let Some(store) = doltlite_raw::open_reader(raw_db, None).await? else {
        return Ok(JoinTables::default());
    };
    let found = match store.pool().acquire().await {
        Ok(mut conn) => JoinTables::of(&mut conn).await,
        Err(e) => Err(e.into()),
    };
    store.close().await;
    found
}

#[async_trait]
impl Source for ApplePhotos {
    fn id(&self) -> &str {
        &self.source.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        serde_json::json!({ "library_path": self.library }).to_string()
    }
    fn raw(&self) -> Vec<&'static Table> {
        [vec![&ASSETS, &ATTRIBUTES], self.optional()].concat()
    }
    fn optional(&self) -> Vec<&'static Table> {
        let joins = [self.keywords_of, self.albums_of];
        let joins = joins.into_iter().flatten().map(|j| j.table);
        let named = [&CAPTIONS, &EXIF, &FACES, &ALBUMS, &KEYWORDS, &PEOPLE];
        named.into_iter().chain(joins).collect()
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        match name {
            "photo" => self.photo(unit, read).await,
            "album" => self.album(unit, read).await,
            "keyword" => {
                let row = read.get(&KEYWORDS, unit).await?;
                let keyword = row.as_ref().and_then(filed::keyword);
                self.place(
                    (KEYWORDS.name, "keyword"),
                    keyword,
                    &self.source.section_uuid(IN_KEYWORDS),
                )
            }
            "person" => {
                let row = read.get(&PEOPLE, unit).await?;
                let person = row.as_ref().and_then(filed::person);
                self.place(
                    (PEOPLE.name, "person"),
                    person,
                    &self.source.section_uuid(IN_PEOPLE),
                )
            }
            "library" => {
                let name = self.library.as_deref().and_then(library_name);
                let sections = [IN_ALBUMS, IN_KEYWORDS, IN_PEOPLE];
                Ok(Output::nodes(self.source.library(name, &sections)?))
            }
            other => anyhow::bail!("no function {other}"),
        }
    }
}

impl ApplePhotos {
    /// One in Recently Deleted, which Photos no longer shows, is nothing.
    async fn photo(&self, uuid: &str, read: &Reader) -> Result<Output> {
        let Some(asset) = read.get(&ASSETS, uuid).await? else {
            return Ok(Output::default());
        };
        if is_set(&asset, "ZTRASHEDSTATE") || uuid.trim().is_empty() {
            return Ok(Output::default());
        }
        let pk = asset.get("Z_PK").unwrap_or_default();
        let attributes = read.get(&ATTRIBUTES, pk).await?;
        let attributes_pk = attributes.as_ref().and_then(|a| a.get("Z_PK"));
        let facts = Facts {
            caption: match attributes_pk {
                Some(pk) => read.get(&CAPTIONS, pk).await?,
                None => None,
            },
            exif: read.get(&EXIF, pk).await?,
            faces: read.list(&FACES, FACES.key, pk).await?,
            keywords: joined(self.keywords_of, attributes_pk, read).await?,
            albums: joined(self.albums_of, Some(pk), read).await?,
            asset,
            attributes,
        };
        let photo = read
            .settle(|known| Ok(photo::doc(self, &facts, known)))
            .await?;
        let node = photo.map(|doc| self.source.photo(doc)).transpose()?;
        Ok(Output::nodes(node))
    }

    async fn album(&self, pk: &str, read: &Reader) -> Result<Output> {
        let pk = pk.parse()?;
        let path = read.settle(|known| Ok(album_path(known, pk))).await?;
        let mut path = path.unwrap_or_default();
        let album = path.pop();
        let within = match path.last() {
            Some(folder) => self.source.uuid("album", &folder.uuid),
            None => self.source.section_uuid(IN_ALBUMS),
        };
        self.place((ALBUMS.name, "album"), album, &within)
    }

    /// What is `listed`, a row of a table that is minted as a word of its
    /// own, in the place `within`.
    fn place(
        &self,
        (table, minted): (&'static str, &'static str),
        listed: Option<Listed>,
        within: &str,
    ) -> Result<Output> {
        let node = listed.map(|it| {
            let uuid = self.source.uuid(minted, &it.uuid);
            let upstream = Some((table, it.uuid.as_str()));
            self.source.place(it.kind, uuid, &it.name, upstream, within)
        });
        Ok(Output::nodes(node.transpose()?))
    }
}

/// The other sides of a join table's rows of `photo`, in order.
async fn joined(join: Option<Joined>, photo: Option<&str>, read: &Reader) -> Result<BTreeSet<i64>> {
    let (Some(Joined { table, other }), Some(photo)) = (join, photo) else {
        return Ok(BTreeSet::new());
    };
    let rows = read.list(table, table.key, photo).await?;
    Ok(rows.iter().filter_map(|row| id(row, other)).collect())
}

/// The library's name: its bundle's, without `.photoslibrary`.
fn library_name(bundle: &str) -> Option<String> {
    let file = bundle.trim_end_matches('/').rsplit('/').next()?;
    let name = file.strip_suffix(".photoslibrary").unwrap_or(file);
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_library_is_named_for_its_bundle() {
        let name = library_name("/Users/picard/Pictures/Enterprise.photoslibrary/");
        assert_eq!(name.as_deref(), Some("Enterprise"));
        assert_eq!(library_name("/"), None);
    }
}
