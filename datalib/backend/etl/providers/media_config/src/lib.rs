//! Provider-owned config schema for the `media` source. Schema-only
//! (serde + anyhow), so `datalib-step` can name [`MediaConfig`]
//! without linking the provider.

pub use datalib_source_common::WhenDeletedUpstream;
use datalib_source_common::{byte_size, LocalPath, SourceCommon};
use serde::{Deserialize, Serialize};

/// This source's config stanzas, for `datalib-step help`.
pub const EXAMPLES: &[datalib_source_common::ConfigExample] = &[
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Minimal,
        method: "fswalk",
        toml: include_str!("../examples/minimal_fswalk.toml"),
    },
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Complete,
        method: "fswalk",
        toml: include_str!("../examples/complete_fswalk.toml"),
    },
];

/// The media-owned slice of a `media` source. The scan root is
/// `fswalk.path`.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MediaConfig {
    /// Settings every download takes: the attachment size limit, when
    /// to give up, the JSONL tape, and whether to download at all.
    #[serde(default)]
    pub common: SourceCommon,

    /// The tree to scan.
    #[serde(default)]
    pub fswalk: Option<LocalPath>,

    /// Gitignore-shaped patterns pruned from the scan, in addition to
    /// the `.gitignore` files inside a git repository and any `.ignore`
    /// files in the tree. Matched by the
    /// `ignore` crate (the one ripgrep uses), so `**`, anchored `/`,
    /// and character classes all behave as expected.
    #[serde(default)]
    pub ignore: Vec<String>,

    /// Skip files larger than this: such a file is not read, a warning
    /// names it, and a row an earlier scan wrote for it stays. Bytes, or
    /// a string like `"4 GB"`.
    #[serde(default, deserialize_with = "byte_size::deserialize_opt")]
    #[schemars(with = "Option<byte_size::ByteSize>")]
    pub max_bytes: Option<u64>,

    /// Give up on the metadata-excluding payload hash above this size,
    /// leaving `media_items.payload_blake3` NULL.
    #[serde(
        default = "default_payload_max_bytes",
        deserialize_with = "byte_size::deserialize_opt"
    )]
    #[schemars(with = "Option<byte_size::ByteSize>")]
    pub payload_max_bytes: Option<u64>,

    /// Index `.m3u` / `.m3u8` playlists found in the tree.
    #[serde(default = "default_true")]
    pub playlists: bool,

    /// Skip files that have no data blocks allocated — cloud
    /// placeholders (Dropbox "online-only", macOS dataless files,
    /// OneDrive stubs) and iCloud's `.icloud` eviction markers.
    #[serde(default = "default_true")]
    pub skip_dataless: bool,

    /// What becomes of a file you delete from the folder. By default it goes
    /// from Datalib too. `"keep_local_copy"` keeps what was recorded about
    /// it, marked as deleted. The music, picture or video itself is never
    /// copied, so it is gone either way.
    #[serde(default)]
    pub when_deleted_upstream: WhenDeletedUpstream,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            common: SourceCommon::default(),
            fswalk: None,
            ignore: Vec::new(),
            max_bytes: None,
            payload_max_bytes: default_payload_max_bytes(),
            playlists: true,
            skip_dataless: true,
            when_deleted_upstream: WhenDeletedUpstream::default(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_payload_max_bytes() -> Option<u64> {
    Some(8 * 1024 * 1024 * 1024)
}

impl MediaConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(0) = self.max_bytes {
            anyhow::bail!("media: `max_bytes = 0` would skip every file; omit it for no limit");
        }
        if let Some(0) = self.payload_max_bytes {
            anyhow::bail!(
                "media: `payload_max_bytes = 0` would leave every payload_blake3 NULL; \
                 omit it for no limit, or set `payload_max_bytes` to a real ceiling"
            );
        }
        Ok(())
    }
}

/// Params for the render step. `media` is download-only, so this is the
/// shared bare envelope and the provider's `plan_render` returns no
/// processors — "download-only" is structural (a missing processor),
/// not a flag. Same shape as `file_inventory`.
pub type MediaRenderConfig = datalib_source_common::BareRenderConfig;

impl datalib_source_common::IngestMethods for MediaConfig {
    const METHODS: &'static [datalib_source_common::IngestMethod] =
        &[datalib_source_common::IngestMethod::local("fswalk")];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_validates() {
        MediaConfig::default().validate().unwrap();
    }

    #[test]
    fn defaults_are_the_documented_ones() {
        let c: MediaConfig = toml::from_str("").unwrap();
        assert_eq!(c.max_bytes, None, "no indexing ceiling by default");
        assert_eq!(c.payload_max_bytes, Some(8 * 1024 * 1024 * 1024));
        assert!(c.playlists);
        assert!(c.skip_dataless);
    }

    #[test]
    fn zero_ceilings_are_rejected() {
        let c = MediaConfig {
            max_bytes: Some(0),
            ..Default::default()
        };
        assert!(c.validate().is_err());
        let c = MediaConfig {
            payload_max_bytes: Some(0),
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let e = toml::from_str::<MediaConfig>("playlistss = true").unwrap_err();
        assert!(e.to_string().contains("playlistss"), "{e}");
    }

    #[test]
    fn opt_outs_round_trip() {
        let c: MediaConfig = toml::from_str("playlists = false\nskip_dataless = false\n").unwrap();
        assert!(!c.playlists);
        assert!(!c.skip_dataless);
    }
}
