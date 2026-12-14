//! Datalib's names: a `datalib:<kind>/<id>` link saying what something is,
//! and the library it is in when it leaves the app
//! (`datalib/backend/uri/README.md`). `ui/src/uri.ts` is the same in the
//! UI; both read and write `ui/tests/uri-fixtures.json` alike. A `node`
//! link may carry its page's title as words before the uuid
//! (`datalib:node/Ten-Forward-<uuid>`), for a person to read; this reads
//! past them and writes none. A handle is named as its chip links to it
//! ([`datalib_handle::Handle::to_uri`]), mostly in a scheme other apps
//! follow (`mailto:`), so not every name starts `datalib:`. [`library`]
//! names the Library tree's own areas; [`file_link`] links a file on disk.

pub mod file_link;
pub mod library;

pub use file_link::file_link;

use datalib_handle::Handle;

/// A name read back, or one to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Name {
    /// A photo or video, by its grid row's uuid; whichever applet says it
    /// serves `photo` draws it and hands out its pictures
    /// (docs/dev/applets.md).
    Photo { id: String },
    /// A node of the Library tree, by its uuid: a channel, a label, a
    /// folder, a page, a message in a page (docs/dev/chips.md § "A
    /// node"); a folder or a link of Home; an area of the tree, a
    /// source's data, a group or a step of the config ([`library`]).
    Node { id: String },
    /// An `[[applets]]` entry, by its id.
    Applet { id: String },
    /// One of your contacts, by its id in the contacts store; the
    /// contacts app is where it lives.
    Contact { id: String },
    /// Something a person or an agent said about a thing (a filing under
    /// a label, stars, a pick, a comment), by its id in the Annotations
    /// store; the Annotations app is where it lives.
    Annotation { id: String },
    /// A way to reach someone (docs/dev/contacts.md § "Handles"). It can
    /// be on several contacts and in any source, so it lives nowhere in
    /// the tree.
    Handle(Handle),
    /// A file in the library's folder, by its path from the library's
    /// root ([`is_library_path`]); the server says where that is on disk.
    File { path: String },
}

const SCHEME: &str = "datalib:";
const PHOTO: &str = "photo/";
const NODE: &str = "node/";
const APPLET: &str = "applet/";
const CONTACT: &str = "contact/";
const ANNOTATION: &str = "annotation/";
const FILE: &str = "file/";

impl Name {
    pub fn photo(id: &str) -> Self {
        Name::Photo { id: id.to_string() }
    }

    pub fn node(id: &str) -> Self {
        Name::Node { id: id.to_string() }
    }

    /// The file at `path` under the library's root; `None` for a path
    /// that is not one ([`is_library_path`]).
    pub fn file(path: &str) -> Option<Self> {
        is_library_path(path).then(|| Name::File {
            path: path.to_string(),
        })
    }

    pub fn write(&self) -> String {
        match self {
            Name::Photo { id } => format!("{SCHEME}{PHOTO}{id}"),
            Name::Node { id } => format!("{SCHEME}{NODE}{id}"),
            Name::Applet { id } => format!("{SCHEME}{APPLET}{id}"),
            Name::Contact { id } => format!("{SCHEME}{CONTACT}{id}"),
            Name::Annotation { id } => format!("{SCHEME}{ANNOTATION}{id}"),
            Name::Handle(handle) => handle.to_uri(),
            Name::File { path } => {
                let segments: Vec<String> = path.split('/').map(encode_segment).collect();
                format!("{SCHEME}{FILE}{}", segments.join("/"))
            }
        }
    }

    /// `None` for anything that is not a name this build knows, never a
    /// guess. Every id is a uuid (docs/dev/entity_ids.md): an id goes
    /// into a route, so one of any other shape (`..`) could name another.
    pub fn parse(s: &str) -> Option<Self> {
        if let Some(handle) = Handle::from_uri(s) {
            return Some(Name::Handle(handle));
        }
        let rest = s.strip_prefix(SCHEME)?;
        if let Some(id) = rest.strip_prefix(CONTACT) {
            return datalib_uuid_text::is_dashed(id).then(|| Name::Contact { id: id.to_string() });
        }
        if let Some(id) = rest.strip_prefix(ANNOTATION) {
            return datalib_uuid_text::is_dashed(id)
                .then(|| Name::Annotation { id: id.to_string() });
        }
        if let Some(path) = rest.strip_prefix(FILE) {
            let segments: Option<Vec<String>> = path.split('/').map(decode_segment).collect();
            return Name::file(&segments?.join("/"));
        }
        if let Some(id) = rest.strip_prefix(PHOTO) {
            return datalib_uuid_text::is_dashed(id).then(|| Name::photo(id));
        }
        if let Some(titled) = rest.strip_prefix(NODE) {
            return after_title(titled)
                .filter(|id| datalib_uuid_text::is_dashed(id))
                .map(Name::node);
        }
        // An applet's id is a config id, a path segment of portable
        // filename characters, which the route it goes into cannot climb
        // out of.
        let id = rest.strip_prefix(APPLET)?;
        (is_config_id(id) && !id.contains('/')).then(|| Name::Applet { id: id.to_string() })
    }
}

/// An id as the config loader takes one: path segments of the portable
/// filename characters, none of them `.` or `..`.
fn is_config_id(id: &str) -> bool {
    !id.is_empty()
        && id.split('/').all(|seg| {
            let mut chars = seg.chars();
            seg != "."
                && seg != ".."
                && chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
                && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        })
}

/// The retired name of a document or a part of one, as a store kept it
/// (`datalib:doc/<page>`, `datalib:doc/<page>#<part>`), written as the
/// node it named: the part's when it has one. Only a store's migration
/// reads this spelling; `Some(Err(_))` for one no build wrote.
pub fn retired_doc_as_node(stored: &str) -> Option<Result<String, String>> {
    let rest = stored.strip_prefix("datalib:doc/")?;
    let (page, part) = rest.split_once('#').unwrap_or((rest, ""));
    let node = if part.is_empty() { page } else { part };
    let written = datalib_uuid_text::is_dashed(page)
        && (part.is_empty() || datalib_uuid_text::is_dashed(part));
    Some(if written {
        Ok(Name::node(node).write())
    } else {
        Err(format!("{stored:?} is no `datalib:doc` name a build wrote"))
    })
}

/// The retired name of a group or a step of the config, as a store kept
/// it (`datalib:group/<id>`, `datalib:step/<group>/<function>`), written as
/// the node it is now ([`library::group_name`], [`library::step_name`]).
/// Only a store's migration reads this spelling; `Some(Err(_))` for one no
/// build wrote.
pub fn retired_config_as_node(stored: &str) -> Option<Result<String, String>> {
    let (id, is_step) = match stored.strip_prefix("datalib:group/") {
        Some(id) => (id, false),
        None => (stored.strip_prefix("datalib:step/")?, true),
    };
    let name = if is_step {
        library::step_name
    } else {
        library::group_name
    };
    Some(if is_config_id(id) && id.contains('/') == is_step {
        Ok(name(id))
    } else {
        Err(format!("{stored:?} is no group or step name a build wrote"))
    })
}

/// Whether `path` names a place under a folder, and no other: segments
/// joined by `/`, none of them empty, `.` or `..`, and none holding a `\`
/// or a NUL. So it is neither absolute nor climbs out of the folder it is
/// joined to.
pub fn is_library_path(path: &str) -> bool {
    path.split('/')
        .all(|seg| !matches!(seg, "" | "." | "..") && !seg.contains(['\\', '\0']))
}

/// A path segment with every byte but RFC 3986's unreserved characters
/// (`A-Z a-z 0-9 - . _ ~`) written `%XX`.
fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A segment as a link writes it, read back: `%XX` escapes and the
/// characters RFC 3986 lets a path segment hold as they are. `None` for
/// anything else, for bytes that are not UTF-8, and for a `/`, which only
/// ever comes between segments.
fn decode_segment(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            let hex = segment
                .get(i + 1..i + 3)
                .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
            continue;
        }
        let plain = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            );
        if !plain {
            return None;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8(out).ok().filter(|s| !s.contains('/'))
}

/// A name with the library it is in: what a link that leaves the app
/// carries, so the desktop app can open it in that library, as a query:
/// `datalib:node/<uuid>?library=<uuid>`. A name in another app's scheme
/// (a handle's `mailto:`) opens in that app and carries none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub name: Name,
    pub library: Option<String>,
}

const LIBRARY: &str = "library=";

impl Link {
    pub fn write(&self) -> String {
        let name = self.name.write();
        match self.library.as_ref().filter(|_| name.starts_with(SCHEME)) {
            Some(library) => format!("{name}?{LIBRARY}{library}"),
            None => name,
        }
    }

    /// `None` for anything but a name this build knows, followed by
    /// nothing or by one library's uuid.
    pub fn parse(s: &str) -> Option<Self> {
        let Some((before, query)) = s.split_once('?').filter(|_| s.starts_with(SCHEME)) else {
            return Name::parse(s).map(|name| Link {
                name,
                library: None,
            });
        };
        let library = query
            .strip_prefix(LIBRARY)
            .filter(|l| datalib_uuid_text::is_dashed(l))?;
        Some(Link {
            name: Name::parse(before)?,
            library: Some(library.to_string()),
        })
    }
}

/// The uuid at the end of a node's part of the link, past any title
/// written before it: words that end in a dash and hold nothing that would
/// end the path or start another part of the link.
fn after_title(titled: &str) -> Option<&str> {
    let at = titled.len().saturating_sub(UUID_LEN);
    let (words, page) = titled.split_at_checked(at)?;
    let fits = words.is_empty() || (words.ends_with('-') && !words.contains(['/', '?', '#']));
    fits.then_some(page)
}

const UUID_LEN: usize = 36;

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases the UI's `uri.ts` reads and writes too.
    pub(crate) const FIXTURES: &str = include_str!("../../../ui/tests/uri-fixtures.json");

    #[derive(serde::Deserialize)]
    struct Fixture {
        name: String,
        link: String,
        #[serde(default)]
        photo: Option<String>,
        #[serde(default)]
        node: Option<String>,
        #[serde(default)]
        applet: Option<String>,
        #[serde(default)]
        contact: Option<String>,
        #[serde(default)]
        annotation: Option<String>,
        /// A file's path under the library's root, as it is on disk.
        #[serde(default)]
        file: Option<String>,
        /// A handle as it is stored, `<kind>:<value>`.
        #[serde(default)]
        handle: Option<String>,
        /// What the UI wrote the link with; this writes no title.
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        library: Option<String>,
    }

    #[test]
    fn every_fixture_reads_and_writes_alike() {
        let fixtures: Vec<Fixture> = serde_json::from_str(FIXTURES).unwrap();
        for f in fixtures {
            let want = f
                .photo
                .map(|id| Name::Photo { id })
                .or(f.node.map(|id| Name::Node { id }))
                .or(f.applet.map(|id| Name::Applet { id }))
                .or(f.contact.map(|id| Name::Contact { id }))
                .or(f.annotation.map(|id| Name::Annotation { id }))
                .or(f.file.map(|path| Name::File { path }))
                .or(f
                    .handle
                    .map(|h| Name::Handle(Handle::rebuild(&h).expect("a handle"))));
            let read = Link::parse(&f.link);
            assert_eq!(
                read.clone().map(|l| l.name),
                want,
                "{}: reading {}",
                f.name,
                f.link
            );
            if want.is_some() {
                assert_eq!(
                    read.and_then(|l| l.library),
                    f.library,
                    "{}: its library",
                    f.name
                );
            }
            if let Some(name) = want.filter(|_| f.title.is_none()) {
                let link = Link {
                    name,
                    library: f.library.clone(),
                };
                assert_eq!(link.write(), f.link, "{}: writing", f.name);
            }
        }
    }

    /// A path that would leave the folder it is joined to names no file.
    #[test]
    fn a_file_is_a_path_under_the_library_and_nowhere_else() {
        for path in [
            "",
            "/etc/passwd",
            "a/../b",
            "..",
            "./a",
            "a//b",
            "a/",
            "a\\b",
        ] {
            assert_eq!(Name::file(path), None, "{path:?}");
        }
        for link in [
            "datalib:file/a/%2E%2E/b",
            "datalib:file/a%2Fb",
            "datalib:file/a%5Cb",
            "datalib:file/%FF",
            "datalib:file/a%2",
            "datalib:file/a%+1",
            "datalib:file/a b",
        ] {
            assert_eq!(Name::parse(link), None, "{link}");
        }
    }

    /// A stored group or step name becomes the node it is now; a node
    /// name is left alone, and a name no build wrote is refused.
    #[test]
    fn a_retired_group_or_step_name_becomes_its_node() {
        assert_eq!(
            retired_config_as_node("datalib:group/slack"),
            Some(Ok(format!(
                "datalib:node/slack-{}",
                library::group_uuid("slack")
            )))
        );
        assert_eq!(
            retired_config_as_node("datalib:step/slack/ingest"),
            Some(Ok(format!(
                "datalib:node/slack-ingest-{}",
                library::step_uuid("slack/ingest")
            )))
        );
        let page = "11111111-1111-4111-8111-111111111111";
        assert_eq!(
            retired_config_as_node(&format!("datalib:node/{page}")),
            None
        );
        for bad in [
            "datalib:group/../x",
            "datalib:group/slack/ingest",
            "datalib:step/slack",
            "datalib:step/slack/..",
        ] {
            assert!(matches!(retired_config_as_node(bad), Some(Err(_))), "{bad}");
        }
    }

    /// A stored `datalib:doc` name becomes its node: the part's when it
    /// names one, the page's otherwise.
    #[test]
    fn a_retired_doc_name_becomes_the_node_it_named() {
        let page = "11111111-1111-4111-8111-111111111111";
        let part = "22222222-2222-4222-8222-222222222222";
        let node = |id: &str| Some(Ok(format!("datalib:node/{id}")));
        assert_eq!(
            retired_doc_as_node(&format!("datalib:doc/{page}")),
            node(page)
        );
        assert_eq!(
            retired_doc_as_node(&format!("datalib:doc/{page}#{part}")),
            node(part)
        );
        assert_eq!(retired_doc_as_node(&format!("datalib:node/{page}")), None);
        assert!(matches!(
            retired_doc_as_node("datalib:doc/Ten-Forward"),
            Some(Err(_))
        ));
        assert!(matches!(
            retired_doc_as_node(&format!("datalib:doc/{page}#x")),
            Some(Err(_))
        ));
    }
}
