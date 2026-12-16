//! The nodes of the Library tree Datalib makes rather than a source: the
//! areas (*Data*, *Applets*, *Home*, *Manage* and what *Manage* holds), a
//! source's data, and each `[[groups]]` and `[[steps]]` entry of the
//! config. Each is a node like any other, named `datalib:node/<uuid>`, its
//! uuid minted from its key or its config id by the one rule
//! (`docs/dev/entity_ids.md`). A config entry's name carries its id as
//! words before the uuid (`datalib:node/slack-ingest-<uuid>`).
//! The UI's copy, `ui/src/generated/libraryAreas.ts`, is written from
//! here (`bazel run //datalib/backend/uri:library_areas.update`).

use datalib_id::{IdNamespace, Identity};
use strum::{IntoStaticStr, VariantArray};

use crate::Name;

/// An area of the Library tree, by the key its uuid is minted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr, VariantArray)]
pub enum Area {
    /// *Data*, each source's data. Its key is the one it had when it was
    /// called *Sources*: the key mints the uuid a pin or a link of *Home*
    /// names it by.
    #[strum(serialize = "sources")]
    Data,
    #[strum(serialize = "applets")]
    Applets,
    #[strum(serialize = "home")]
    Home,
    #[strum(serialize = "manage")]
    Manage,
    /// *Manage › Sources*, the Sources table.
    #[strum(serialize = "manage/sources")]
    SourcesTable,
    #[strum(serialize = "manage/comparisons")]
    Comparisons,
    #[strum(serialize = "manage/indexes")]
    Indexes,
    /// *Manage › Applets*: every applet the config runs.
    #[strum(serialize = "manage/applets")]
    AllApplets,
    #[strum(serialize = "manage/packages")]
    Packages,
    /// *Manage › Settings*: the library's own settings, such as the map's.
    #[strum(serialize = "manage/settings")]
    Settings,
    #[strum(serialize = "manage/config")]
    Config,
}

/// What every area's uuid is minted under: Datalib's own rows, in the
/// Library tree.
const SOURCE: &str = "datalib";
const KIND: &str = "library_area";

impl Area {
    pub fn key(self) -> &'static str {
        self.into()
    }

    pub fn uuid(self) -> String {
        Identity::mint(
            IdNamespace::Datalib,
            SOURCE,
            None,
            KIND,
            self.key().to_string(),
            None,
        )
        .uuid
    }

    pub fn name(self) -> Name {
        Name::node(&self.uuid())
    }

    /// The area whose uuid is `uuid`.
    pub fn by_uuid(uuid: &str) -> Option<Self> {
        Area::VARIANTS.iter().copied().find(|a| a.uuid() == uuid)
    }
}

/// What a source's data node's uuid is minted under, apart from the
/// areas'.
const SOURCE_DATA_KIND: &str = "library_source_data";

/// The uuid of the node under *Data* that holds a source's data,
/// minted from the source's id. The source's group, its config and state,
/// is [`group_uuid`]'s node under *Manage › Sources*.
pub fn source_data_uuid(source_id: &str) -> String {
    mint(SOURCE_DATA_KIND, source_id)
}

const GROUP_KIND: &str = "library_group";
const STEP_KIND: &str = "library_step";

/// The uuid of a `[[groups]]` entry's node under *Manage*, minted from
/// its id: a source, a comparison, an index.
pub fn group_uuid(group_id: &str) -> String {
    mint(GROUP_KIND, group_id)
}

/// The uuid of a `[[steps]]` entry's node, under its group's, minted
/// from its id (`<group>/<function>`).
pub fn step_uuid(step_id: &str) -> String {
    mint(STEP_KIND, step_id)
}

/// The name of a `[[groups]]` entry's node, its id before the uuid as
/// words for a person to read: `datalib:node/tng-email-<uuid>`.
pub fn group_name(group_id: &str) -> String {
    titled(&group_uuid(group_id), group_id)
}

/// The name of a `[[steps]]` entry's node: `datalib:node/slack-ingest-<uuid>`.
pub fn step_name(step_id: &str) -> String {
    titled(&step_uuid(step_id), step_id)
}

/// Longest the words before a uuid grow, as `uri.ts::titleSlug` cuts them.
const SLUG_MAX: usize = 60;

/// `datalib:node/<words>-<uuid>`, the words a config id's runs of ASCII
/// letters and digits joined by dashes. A config id is ASCII
/// ([`crate::is_config_id`]), so these are the words `uri.ts::titleSlug`
/// writes for it; `ui/tests/uri-fixtures.json` holds a group's and a
/// step's, which both check.
fn titled(uuid: &str, id: &str) -> String {
    let mut words = String::new();
    for run in id
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|r| !r.is_empty())
    {
        if words.len() + usize::from(!words.is_empty()) + run.len() > SLUG_MAX {
            if words.is_empty() {
                words = run[..SLUG_MAX].to_string();
            }
            break;
        }
        if !words.is_empty() {
            words.push('-');
        }
        words.push_str(run);
    }
    if words.is_empty() {
        Name::node(uuid).write()
    } else {
        format!("datalib:node/{words}-{uuid}")
    }
}

fn mint(kind: &'static str, key: &str) -> String {
    Identity::mint(
        IdNamespace::Datalib,
        SOURCE,
        None,
        kind,
        key.to_string(),
        None,
    )
    .uuid
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source's data node is minted apart from every area, and from
    /// another source's, even one whose id is an area's key.
    #[test]
    fn a_sources_data_node_is_no_area_and_no_other_sources() {
        let areas: std::collections::HashSet<String> =
            Area::VARIANTS.iter().map(|a| a.uuid()).collect();
        let slack = source_data_uuid("slack");
        assert!(datalib_uuid_text::is_dashed(&slack), "{slack}");
        assert_ne!(slack, source_data_uuid("slack-diff"));
        assert_eq!(slack, source_data_uuid("slack"));
        for id in ["slack", "sources", "manage/sources"] {
            assert!(!areas.contains(&source_data_uuid(id)), "{id}");
        }
    }

    /// A group, a step and a source's data each mint apart, though a
    /// source's group and its data share an id.
    #[test]
    fn a_group_a_step_and_a_sources_data_are_three_nodes() {
        let all = [
            source_data_uuid("slack"),
            group_uuid("slack"),
            step_uuid("slack"),
            step_uuid("slack/ingest"),
        ];
        let distinct: std::collections::HashSet<&String> = all.iter().collect();
        assert_eq!(distinct.len(), all.len(), "{all:?}");
        assert!(
            all.iter().all(|u| datalib_uuid_text::is_dashed(u)),
            "{all:?}"
        );
    }

    /// A group's and a step's names are the ones `uri.ts` writes for the
    /// same uuid and id, which the shared fixtures hold.
    #[test]
    fn a_group_and_a_step_are_named_as_the_ui_writes_them() {
        let fixtures: Vec<serde_json::Value> =
            serde_json::from_str(crate::tests::FIXTURES).unwrap();
        let link = |name: &str| {
            fixtures
                .iter()
                .find(|f| f["name"] == name)
                .and_then(|f| f["link"].as_str())
                .unwrap_or_else(|| panic!("no fixture {name:?}"))
                .to_string()
        };
        assert_eq!(
            group_name("tng_email"),
            link("a group's node, its id as words")
        );
        assert_eq!(
            step_name("slack/ingest"),
            link("a step's node, its id as words")
        );
        assert_eq!(
            crate::Name::parse(&step_name("slack/ingest")),
            Some(crate::Name::node(&step_uuid("slack/ingest")))
        );
        let long = format!("{}/ingest", "a".repeat(70));
        assert_eq!(
            step_name(&long),
            format!("datalib:node/{}-{}", "a".repeat(60), step_uuid(&long))
        );
    }

    const REL: &str = "datalib/ui/src/generated/libraryAreas.ts";

    fn fresh() -> String {
        let mut out = String::from(
            "// Generated by `bazel run //datalib/backend/uri:library_areas.update` from\n\
             // `datalib_uri::library::Area`; a test fails when it drifts. Do not edit.\n\n\
             /** The `datalib:` name of each area of the Library tree Datalib makes,\n \
             *  by the key its uuid is minted from. */\n\
             export const LIBRARY_AREAS = {\n",
        );
        for area in Area::VARIANTS {
            out.push_str(&format!(
                "  \"{}\": \"{}\",\n",
                area.key(),
                area.name().write()
            ));
        }
        out.push_str("} as const;\n");
        out
    }

    /// Each area has a uuid of its own, read back to it.
    #[test]
    fn each_area_has_a_uuid_of_its_own() {
        let mut seen = std::collections::HashSet::new();
        for &area in Area::VARIANTS {
            let uuid = area.uuid();
            assert!(datalib_uuid_text::is_dashed(&uuid), "{area:?}: {uuid}");
            assert!(seen.insert(uuid.clone()), "{area:?} shares {uuid}");
            assert_eq!(Area::by_uuid(&uuid), Some(area));
        }
    }

    /// Regenerate with `bazel run //datalib/backend/uri:library_areas.update`.
    #[test]
    fn library_areas_ts_matches_the_rust() {
        let fresh = fresh();
        if std::env::var("INSTA_UPDATE").as_deref() == Ok("always") {
            let root = std::env::var("INSTA_WORKSPACE_ROOT").unwrap_or_else(|_| ".".into());
            let path = std::path::Path::new(&root).join(REL);
            std::fs::write(&path, fresh)
                .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
            return;
        }
        let r = runfiles::Runfiles::create().expect("runfiles tree");
        let path = r
            .rlocation(format!("_main/{REL}"))
            .unwrap_or_else(|| panic!("rlocation for {REL}"));
        let on_disk = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        assert_eq!(
            on_disk, fresh,
            "{REL} is out of date with `Area`; \
             run `bazel run //datalib/backend/uri:library_areas.update`"
        );
    }
}
