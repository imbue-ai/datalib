//! The link a row gives for the file on disk it was read from, so the app
//! can show the file where it is (`docs/dev/config_model.md` §"Paths:
//! relative to the library").

use std::path::{Component, Path};

/// `file:///…` for a file under a folder named by its absolute path, and
/// `datalib:file/<path>` for one under a folder named from the library's
/// root, which is a step's working directory: the app joins that path to
/// the library's folder wherever the library is now. `None` for a path
/// that makes neither, such as a relative one that climbs out with `..`;
/// a half-valid link is worse than none.
pub fn file_link(path: &Path) -> Option<String> {
    if path.is_absolute() {
        return url::Url::from_file_path(path).ok().map(|u| u.to_string());
    }
    let mut segments = Vec::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::Normal(segment) => segments.push(segment.to_str()?),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    datalib_uri::Name::file(&segments.join("/")).map(|name| name.write())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_under_the_library_is_named_from_its_root() {
        assert_eq!(
            file_link(Path::new("./inputs/notes/Bridge/Warp core.md")).as_deref(),
            Some("datalib:file/inputs/notes/Bridge/Warp%20core.md")
        );
        assert_eq!(file_link(Path::new("../elsewhere/x.pdf")), None);
        assert_eq!(file_link(Path::new("inputs/../x.pdf")), None);
        assert_eq!(file_link(Path::new("")), None);
    }

    /// A raw `#` would end the URL's path at a fragment, losing the
    /// file's name from there on.
    #[test]
    fn a_hash_in_a_file_name_is_percent_encoded() {
        let p = Path::new("/c/Mail - New Order # 101445654.pdf");
        let u = file_link(p).unwrap();
        assert!(u.contains("%23"), "{u}");
        assert_eq!(url::Url::parse(&u).unwrap().to_file_path().unwrap(), p);
        let rel = file_link(Path::new("c/Order # 1.pdf")).unwrap();
        assert_eq!(rel, "datalib:file/c/Order%20%23%201.pdf");
    }

    #[test]
    fn spaces_and_non_ascii_round_trip() {
        let p = Path::new("/c/日本 の 文書.pdf");
        let u = file_link(p).unwrap();
        assert!(!u.contains(' '), "{u}");
        assert_eq!(url::Url::parse(&u).unwrap().to_file_path().unwrap(), p);
        let rel = file_link(Path::new("c/日本.pdf")).unwrap();
        assert_eq!(
            datalib_uri::Name::parse(&rel),
            Some(datalib_uri::Name::File {
                path: "c/日本.pdf".into()
            })
        );
    }
}
