//! What a photo is filed under, as the rows of the library's own tables
//! name it: an album with the folders above it, a keyword, a person.

use std::collections::HashSet;

use datalib_etl_organize::{Known, Row};
use datalib_etl_photo_common::rows::{id, is_set, said};
use datalib_schema::kinds::Kind;

use crate::kinds;
use crate::organize::ALBUMS;

/// `ZGENERICALBUM.ZKIND` of the untitled folder every top-level album and
/// folder sits in.
const TOP: i64 = 3999;

/// The kinds of `ZGENERICALBUM` Photos lists in its sidebar. Any other (an
/// import, a system album such as Recently Deleted) is Photos' own
/// bookkeeping and files nothing.
fn listed_kind(zkind: i64) -> Option<Kind> {
    match zkind {
        4000 => Some(kinds::APPLE_PHOTOS_FOLDER),
        // One of its own, and one shared.
        2 | 1505 => Some(kinds::APPLE_PHOTOS_ALBUM),
        1507 => Some(kinds::APPLE_PHOTOS_SMART_ALBUM),
        _ => None,
    }
}

/// An album, folder, keyword or person, by the uuid Photos mints for each,
/// which a rename keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub kind: Kind,
    pub uuid: String,
    pub name: String,
}

pub fn keyword(row: &Row) -> Option<Listed> {
    Some(Listed {
        kind: kinds::APPLE_PHOTOS_KEYWORD,
        uuid: said(row, "ZUUID")?,
        name: said(row, "ZTITLE")?,
    })
}

/// None for someone Photos grouped faces into and nobody named.
pub fn person(row: &Row) -> Option<Listed> {
    Some(Listed {
        kind: kinds::APPLE_PHOTOS_PERSON,
        uuid: said(row, "ZPERSONUUID")?,
        name: said(row, "ZFULLNAME").or_else(|| said(row, "ZDISPLAYNAME"))?,
    })
}

/// The album or folder `pk` names and the folders above it, top first.
/// None for one that is deleted or not listed, or whose folders do not reach
/// the top.
pub fn album_path(known: &Known, pk: i64) -> Option<Vec<Listed>> {
    let mut path = Vec::new();
    let mut seen = HashSet::new();
    let mut at = Some(pk);
    while let Some(pk) = at {
        let row = known.get(&ALBUMS, &pk.to_string())?;
        if is_set(row, "ZTRASHEDSTATE") || !seen.insert(pk) {
            return None;
        }
        let zkind = id(row, "ZKIND")?;
        if zkind == TOP {
            break;
        }
        path.push(Listed {
            kind: listed_kind(zkind)?,
            uuid: said(row, "ZUUID")?,
            name: said(row, "ZTITLE")?,
        });
        at = id(row, "ZPARENTFOLDER");
    }
    path.reverse();
    (!path.is_empty()).then_some(path)
}
