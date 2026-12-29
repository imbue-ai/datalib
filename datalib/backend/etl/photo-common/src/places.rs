//! The places of a photo library: the library at the top, the sections it
//! lists photos under (Folders, Keywords, People, Albums), and each folder,
//! keyword, person and album, under the one above it. A source says which
//! there are and what each is called; they are named and nested here.

use anyhow::Result;
use datalib_etl_organize::NodeParts;
use datalib_id::{IdNamespace, Identity};
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::kinds::Kind;
use datalib_schema::providers::Provider;

/// One library, and what its photos have in common.
pub struct PhotoSource {
    pub source_id: String,
    pub provider: Provider,
    /// What the grid's Source column says.
    pub label: &'static str,
    pub ids: IdNamespace,
    /// The upstream record a photo is, as its node names it: `image`, `asset`.
    pub photo: &'static str,
    /// What the library itself is minted as, and its kind.
    pub library: (&'static str, Kind),
    pub section: Kind,
    /// Where a photo read as UTC had no zone, said after "the photo
    /// records no time zone": ` in the library`.
    pub no_time_zone: &'static str,
}

/// A place a library lists what it holds under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    /// What its uuid is minted from.
    pub key: &'static str,
    pub name: &'static str,
}

impl PhotoSource {
    /// The uuid of the record of `kind` that `key` names.
    pub fn uuid(&self, kind: &'static str, key: impl Into<String>) -> String {
        Identity::mint(self.ids, &self.source_id, None, kind, key.into(), None).uuid
    }

    /// A source mirrors one library, which keeps no id of its own, so the
    /// source is its key.
    pub fn library_uuid(&self) -> String {
        self.uuid(self.library.0, self.source_id.as_str())
    }

    pub fn section_uuid(&self, section: Section) -> String {
        self.uuid("section", section.key)
    }

    /// The library, called `name`, and its sections.
    pub fn library(&self, name: Option<String>, sections: &[Section]) -> Result<Vec<NodeParts>> {
        let library = self.library_uuid();
        let top = DataNodeRow::new(&library, &self.source_id, self.library.1);
        let mut nodes = vec![self.node(top.named(name).place())?];
        for section in sections {
            let uuid = self.section_uuid(*section);
            nodes.push(self.place(self.section, uuid, section.name, None, &library)?);
        }
        Ok(nodes)
    }

    /// A place called `name` in the place `within`, of the record `upstream`
    /// names by its table and id, where it is one.
    pub fn place(
        &self,
        kind: Kind,
        uuid: String,
        name: &str,
        upstream: Option<(&'static str, &str)>,
        within: &str,
    ) -> Result<NodeParts> {
        let mut row = DataNodeRow::new(uuid, &self.source_id, kind)
            .named(name.to_string())
            .place()
            .under(&inside(within));
        if let Some((table, id)) = upstream {
            row = row.upstream(table, id, None);
        }
        self.node(row)
    }

    fn node(&self, row: DataNodeRow) -> Result<NodeParts> {
        NodeParts::place(&row, self.provider, self.label)
    }
}

/// Where what sits in the place `uuid` does.
pub(crate) fn inside(uuid: &str) -> Lineage {
    Lineage {
        parent_uuid: Some(uuid.to_string()),
        place_uuid: Some(uuid.to_string()),
    }
}
