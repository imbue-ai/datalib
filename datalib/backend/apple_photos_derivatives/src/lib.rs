//! The JPEGs an Apple Photos library draws of a photo and keeps in its
//! bundle, under `resources/derivatives/`, named for the asset's `ZUUID`
//! in the one-character folder `ZASSET.ZDIRECTORY` names. Nothing here
//! reads a file; `datalib_photo_pictures` looks for them.

use std::path::{Path, PathBuf};

/// Where Photos keeps its pictures of one photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drawn {
    /// The photo as Photos shows it, edits applied, about 1,000 px on its
    /// long side (`<dir>/<uuid>_1_105_c.jpeg`, or `_1_102_o.jpeg`). Photos
    /// draws one for most photos, not all.
    pub shown: [PathBuf; 2],
    /// A small picture of the original, about 500 px on its long side
    /// (`masters/<dir>/<uuid>_4_5005_c.jpeg`). Photos draws one for every
    /// photo.
    pub small: PathBuf,
}

/// Where the library at `library` keeps its pictures of the asset `uuid`
/// in folder `directory`.
pub fn drawn(library: &Path, directory: &str, uuid: &str) -> Drawn {
    let derivatives = library.join("resources/derivatives");
    Drawn {
        shown: ["_1_105_c.jpeg", "_1_102_o.jpeg"]
            .map(|suffix| derivatives.join(directory).join(format!("{uuid}{suffix}"))),
        small: derivatives
            .join("masters")
            .join(directory)
            .join(format!("{uuid}_4_5005_c.jpeg")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names a real library uses (`LibrarySchemaVersion` 5001).
    #[test]
    fn the_pictures_are_named_for_the_asset_in_its_folder() {
        let lib = Path::new("/P/Tng.photoslibrary");
        let d = drawn(lib, "1", "1A2B");
        let at = |p: &str| lib.join("resources/derivatives").join(p);
        assert_eq!(
            d,
            Drawn {
                shown: [at("1/1A2B_1_105_c.jpeg"), at("1/1A2B_1_102_o.jpeg")],
                small: at("masters/1/1A2B_4_5005_c.jpeg"),
            }
        );
    }
}
