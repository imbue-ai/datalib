//! The catalog's folders. Lightroom writes a folder's path from its root
//! with a trailing `/`, and that of the root itself as `""`.

/// Each level of a folder's path, top first: `2369/`, then `2369/Risa/`.
pub fn levels(path: &str) -> Vec<String> {
    let mut above = String::new();
    let parts = path.split('/').filter(|part| !part.is_empty());
    let level = |part: &str| {
        above.push_str(part);
        above.push('/');
        above.clone()
    };
    parts.map(level).collect()
}

/// The path of the level `path` is in, and what `path` is called there;
/// none for the root itself.
pub fn split(path: &str) -> Option<(&str, &str)> {
    let level = path.strip_suffix('/')?;
    let name = level.rsplit('/').next()?;
    Some((level.strip_suffix(name)?, name))
}

/// A root folder is named for the last part of its path, as Lightroom
/// shows it, whichever separator the catalog's machine used.
pub fn root_name(root: &str) -> &str {
    let mut parts = root.trim_end_matches(['/', '\\']).rsplit(['/', '\\']);
    parts.next().filter(|n| !n.is_empty()).unwrap_or(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_its_levels_and_each_is_in_the_one_above() {
        assert_eq!(levels("2369/Risa/"), ["2369/", "2369/Risa/"]);
        assert!(levels("").is_empty());
        assert_eq!(split("2369/Risa/"), Some(("2369/", "Risa")));
        assert_eq!(split("2369/"), Some(("", "2369")));
        assert_eq!(split(""), None);
    }

    #[test]
    fn a_root_folder_is_named_for_the_last_part_of_its_path() {
        assert_eq!(root_name("/Users/picard/Pictures/"), "Pictures");
        assert_eq!(root_name("C:\\Photos\\Risa\\"), "Risa");
        assert_eq!(root_name("/"), "/");
    }
}
