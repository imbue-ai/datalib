//! The folders a tree of files has, from the files' paths alone.

use std::collections::BTreeSet;

/// Every folder on the way to each of `paths`, at any depth: paths are
/// root-relative and `/`-separated, and each folder comes once, in order.
/// A folder none of the paths is under is not one, and a file at the root
/// names none.
pub fn above<'p>(paths: impl IntoIterator<Item = &'p str>) -> Vec<String> {
    let mut out = BTreeSet::new();
    for path in paths {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        for depth in 1..parts.len() {
            out.insert(parts[..depth].join("/"));
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::above;

    #[test]
    fn every_folder_on_the_way_comes_once() {
        assert_eq!(
            above(["Bridge/Ops/log.md", "Bridge/helm.md", "Captain's log.md"]),
            ["Bridge", "Bridge/Ops"]
        );
    }
}
