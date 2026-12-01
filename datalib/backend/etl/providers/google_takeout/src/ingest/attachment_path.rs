//! Resolve the name a Takeout record gives an attachment to the file
//! Google wrote for it. Google changes the name on the way to disk in
//! three ways, and keeps the record's spelling:
//!
//! - it writes `?` and `%` as `_` (a name that was a URL's query);
//! - it cuts a long name short and keeps the extension;
//! - it adds an extension to a name that has none.
//!
//! Where two names come out the same, it numbers the later files
//! (`x.jpg`, `x(1).jpg`), and nothing says which file was which.

use std::path::{Component, Path, PathBuf};

use datalib_etl_files::export_files::is_regular_file;

#[derive(Debug, PartialEq, Eq)]
pub enum Resolved {
    Found(PathBuf),
    Missing,
    /// Google wrote this many files the name could be, and nothing says
    /// which one it is.
    Ambiguous(usize),
}

/// What Google writes as `_` in a file's name on disk.
const WRITTEN_AS_UNDERSCORE: [char; 2] = ['?', '%'];

fn as_written(referenced: &str) -> String {
    referenced.replace(WRITTEN_AS_UNDERSCORE, "_")
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, ext),
        _ => (name, ""),
    }
}

/// `<stem>(<n>)`, the name Google gives the n-th file cut to `stem`.
fn is_counted(candidate_stem: &str, stem: &str) -> bool {
    candidate_stem
        .strip_prefix(stem)
        .and_then(|rest| rest.strip_prefix('('))
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A name that stays in the folder it is joined to. An export's JSON or
/// HTML names its attachments, and `Path::join` would follow an absolute
/// name or a `..` out of the export to any file on the machine.
pub fn is_plain_file_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(_)))
        && parts.next().is_none()
        && !name.contains(['/', '\\'])
}

/// `record_ext` is the extension of the records that share `dir` with
/// their attachments (`html` for Voice), which are never an attachment.
pub fn resolve(dir: &Path, referenced: &str, record_ext: &str) -> Resolved {
    if !is_plain_file_name(referenced) {
        return Resolved::Missing;
    }
    let written = as_written(referenced);
    let exact = dir.join(&written);
    if is_regular_file(&exact) {
        return Resolved::Found(exact);
    }

    let (want_stem, want_ext) = split_ext(&written);
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Resolved::Missing;
    };
    let same_kind: Vec<(String, PathBuf)> = rd
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| is_regular_file(p))
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?;
            let (stem, ext) = split_ext(name);
            let fits = if want_ext.is_empty() {
                !ext.is_empty() && !ext.eq_ignore_ascii_case(record_ext)
            } else {
                ext.eq_ignore_ascii_case(want_ext)
            };
            fits.then(|| (stem.to_string(), p.clone()))
        })
        .collect();

    // The file is the one whose stem is the longest byte-wise prefix of
    // the name: a shorter one is another name that happens to start the
    // same way.
    let Some(longest) = same_kind
        .iter()
        .filter(|(stem, _)| want_stem.as_bytes().starts_with(stem.as_bytes()))
        .map(|(stem, _)| stem.len())
        .max()
    else {
        return Resolved::Missing;
    };
    let cut = &want_stem[..longest];
    let could_be: Vec<&PathBuf> = same_kind
        .iter()
        .filter(|(stem, _)| stem == cut || is_counted(stem, cut))
        .map(|(_, p)| p)
        .collect();
    match could_be.as_slice() {
        [only] => Resolved::Found((*only).clone()),
        many => Resolved::Ambiguous(many.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn touch(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, b"x").unwrap();
        p
    }

    #[test]
    fn exact_match_wins() {
        let d = tempdir().unwrap();
        let p = touch(d.path(), "course-laid-in.txt");
        assert_eq!(
            resolve(d.path(), "course-laid-in.txt", "html"),
            Resolved::Found(p)
        );
    }

    #[test]
    fn truncated_prefix_same_extension() {
        let d = tempdir().unwrap();
        // On-disk name is the referenced name truncated, extension kept.
        let p = touch(
            d.path(),
            "File-84f97831-a19d-4d1b-89f0-dfc9cbd19ca4-1_al.jpeg",
        );
        let got = resolve(
            d.path(),
            "File-84f97831-a19d-4d1b-89f0-dfc9cbd19ca4-1_all_148157.jpeg",
            "html",
        );
        assert_eq!(got, Resolved::Found(p));
    }

    #[test]
    fn different_extension_does_not_match() {
        let d = tempdir().unwrap();
        touch(
            d.path(),
            "File-84f97831-a19d-4d1b-89f0-dfc9cbd19ca4-1_al.png",
        );
        let got = resolve(
            d.path(),
            "File-84f97831-a19d-4d1b-89f0-dfc9cbd19ca4-1_all_148157.jpeg",
            "html",
        );
        assert_eq!(got, Resolved::Missing);
    }

    #[test]
    fn sibling_with_other_extension_is_not_grabbed() {
        // A `.html`/`.json` sibling whose stem is a prefix of the
        // reference must NOT be matched (the Voice false-positive that
        // kept this resolver extension-anchored).
        let d = tempdir().unwrap();
        touch(d.path(), "Riker - Text - 2364.html");
        let got = resolve(d.path(), "Riker - Text - 2364-1-1.jpg", "html");
        assert_eq!(got, Resolved::Missing);
    }

    #[test]
    fn coincidental_short_prefix_is_outranked_by_real_truncation() {
        let d = tempdir().unwrap();
        // A short, differently-named .jpeg that happens to share a tiny
        // prefix must NOT win over the real (longer) truncated file.
        touch(d.path(), "File-8.jpeg");
        let real = touch(
            d.path(),
            "File-84f97831-a19d-4d1b-89f0-dfc9cbd19ca4-1_al.jpeg",
        );
        let got = resolve(
            d.path(),
            "File-84f97831-a19d-4d1b-89f0-dfc9cbd19ca4-1_all_148157.jpeg",
            "html",
        );
        assert_eq!(got, Resolved::Found(real));
    }

    #[test]
    fn longest_same_extension_prefix_is_unique() {
        // Two same-extension prefixes; the longer (real truncation) wins,
        // the shorter is outranked — no ambiguity for a fixed extension.
        let d = tempdir().unwrap();
        touch(d.path(), "File-abcd.jpeg");
        let real = touch(d.path(), "File-abcde.jpeg");
        assert_eq!(
            resolve(d.path(), "File-abcde_148157.jpeg", "html"),
            Resolved::Found(real),
        );
    }

    #[test]
    fn a_name_that_leaves_the_folder_resolves_to_nothing() {
        let top = tempdir().unwrap();
        let export = top.path().join("export");
        fs::create_dir(&export).unwrap();
        let outside = touch(top.path(), "outside.txt");
        for name in [
            outside.to_str().unwrap(),
            "../outside.txt",
            "sub/../../outside.txt",
            "..",
            ".",
            "",
            "sub\\outside.txt",
        ] {
            assert_eq!(
                resolve(&export, name, "html"),
                Resolved::Missing,
                "{name:?}"
            );
        }
        let inside = touch(&export, "Worf - Text.jpg");
        assert_eq!(
            resolve(&export, "Worf - Text.jpg", "html"),
            Resolved::Found(inside)
        );
    }

    /// A link in an unpacked export could hand over any file on the machine
    /// as an attachment, by its exact name or by a truncated one.
    #[cfg(unix)]
    #[test]
    fn a_link_is_not_an_attachment() {
        let top = tempdir().unwrap();
        let export = top.path().join("export");
        fs::create_dir(&export).unwrap();
        let outside = touch(top.path(), "outside.jpg");
        std::os::unix::fs::symlink(&outside, export.join("File-abc.jpg")).unwrap();
        assert_eq!(resolve(&export, "File-abc.jpg", "html"), Resolved::Missing);
        assert_eq!(
            resolve(&export, "File-abcdef.jpg", "html"),
            Resolved::Missing
        );
    }

    #[test]
    fn missing_when_no_candidate() {
        let d = tempdir().unwrap();
        touch(d.path(), "unrelated.png");
        assert_eq!(
            resolve(d.path(), "File-whatever.jpeg", "html"),
            Resolved::Missing
        );
    }

    /// A Chat attachment whose name was a URL's query came out as
    /// "not in the export": Google writes its `?` as `_`.
    #[test]
    fn a_question_mark_is_written_as_an_underscore() {
        let d = tempdir().unwrap();
        let p = touch(d.path(), "File-1701_width_px=1.jpg");
        assert_eq!(
            resolve(d.path(), "File-1701?width_px=1.jpg", "json"),
            Resolved::Found(p)
        );
    }

    #[test]
    fn a_percent_is_written_as_an_underscore_before_the_name_is_cut() {
        let d = tempdir().unwrap();
        let p = touch(
            d.path(),
            "File-enterprise_name=_2Fbridge_2Fviewscreen_2F.jpg",
        );
        assert_eq!(
            resolve(
                d.path(),
                "File-enterprise?name=%2Fbridge%2Fviewscreen%2Fdeck&size=large.jpg",
                "json",
            ),
            Resolved::Found(p)
        );
    }

    /// A Voice picture is linked with no extension, and its file's name
    /// is cut short before Google adds one.
    #[test]
    fn a_name_with_no_extension_finds_its_cut_file() {
        let d = tempdir().unwrap();
        touch(d.path(), "Riker - Text - 2364.html");
        let p = touch(d.path(), "Riker - Text - 2364-1-.jpg");
        assert_eq!(
            resolve(d.path(), "Riker - Text - 2364-1-1", "html"),
            Resolved::Found(p)
        );
    }

    #[test]
    fn a_name_with_no_extension_is_never_its_record() {
        let d = tempdir().unwrap();
        touch(d.path(), "Riker - Text - 2364.html");
        assert_eq!(
            resolve(d.path(), "Riker - Text - 2364-1-1", "html"),
            Resolved::Missing
        );
    }

    /// Two names cut to one stem are written `x` and `x(1)`; picking `x`
    /// for both would show one message's picture on another.
    #[test]
    fn names_cut_to_one_stem_are_ambiguous() {
        let d = tempdir().unwrap();
        touch(d.path(), "Riker - Text - 2364-.jpg");
        touch(d.path(), "Riker - Text - 2364-(1).jpg");
        assert_eq!(
            resolve(d.path(), "Riker - Text - 2364-1-1", "html"),
            Resolved::Ambiguous(2)
        );
        touch(d.path(), "File-holodeck.jpeg");
        touch(d.path(), "File-holodeck(1).jpeg");
        touch(d.path(), "File-holodeck(2).jpeg");
        assert_eq!(
            resolve(d.path(), "File-holodeck_program_3.jpeg", "json"),
            Resolved::Ambiguous(3)
        );
        assert_eq!(
            resolve(d.path(), "File-holodeck", "json"),
            Resolved::Ambiguous(3)
        );
    }

    #[test]
    fn an_exact_name_is_found_beside_numbered_ones() {
        let d = tempdir().unwrap();
        let p = touch(d.path(), "File-holodeck.jpeg");
        touch(d.path(), "File-holodeck(1).jpeg");
        assert_eq!(
            resolve(d.path(), "File-holodeck.jpeg", "json"),
            Resolved::Found(p)
        );
    }
}
