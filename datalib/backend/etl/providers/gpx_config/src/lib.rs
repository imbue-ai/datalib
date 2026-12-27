//! Provider-owned config schema for the `gpx` source. Schema-only
//! (serde + anyhow), so `datalib-step` can name [`GpxConfig`] without
//! linking the provider.

pub use datalib_source_common::WhenDeletedUpstream;
use datalib_source_common::{byte_size, LocalPath, RenderCommon, SourceCommon};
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

/// The gpx-owned slice of a `gpx` source. The scan root is
/// `fswalk.path`.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GpxConfig {
    /// Settings every download takes: the attachment size limit, when
    /// to give up, the JSONL tape, and whether to download at all.
    #[serde(default)]
    pub common: SourceCommon,

    /// The folder to scan, and every folder in it.
    #[serde(default)]
    pub fswalk: Option<LocalPath>,

    /// Gitignore-shaped patterns left out of the scan, in addition to the
    /// `.gitignore` files inside a git repository and any `.ignore` files
    /// in the folder.
    #[serde(default)]
    pub ignore: Vec<String>,

    /// Skip files larger than this: bytes, or a string like `"1 GB"`;
    /// 256 MiB unless set, which is about two million points.
    #[serde(
        default = "default_max_bytes",
        deserialize_with = "byte_size::deserialize_opt"
    )]
    #[schemars(with = "Option<byte_size::ByteSize>")]
    pub max_bytes: Option<u64>,

    /// What becomes of a file you delete from the folder. By default it
    /// goes from Datalib too. `"keep_local_copy"` keeps it here, marked as
    /// deleted, which takes a copy of every file in the folder: a file can
    /// only be kept if it was copied while it was there.
    #[serde(default)]
    pub when_deleted_upstream: WhenDeletedUpstream,
}

fn default_max_bytes() -> Option<u64> {
    Some(256 * 1024 * 1024)
}

impl Default for GpxConfig {
    fn default() -> Self {
        GpxConfig {
            common: SourceCommon::default(),
            fswalk: None,
            ignore: Vec::new(),
            max_bytes: default_max_bytes(),
            when_deleted_upstream: WhenDeletedUpstream::default(),
        }
    }
}

impl GpxConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.max_bytes == Some(0) {
            anyhow::bail!(
                "gpx: `max_bytes = 0` would skip every file; omit it for the 256 MiB \
                 default, or set a larger size"
            );
        }
        Ok(())
    }
}

/// How finely the render step indexes where and when a track went.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GpxRenderConfig {
    #[serde(default)]
    pub common: RenderCommon,

    /// The H3 resolution of the cells a track is indexed by, from 0 to
    /// 15. 9 unless set: hexagons about 350 m across. Each step finer
    /// makes cells a seventh the size and the index two to three times as
    /// large. A search for a smaller place than a cell finds what passed
    /// through the whole cell.
    #[serde(default = "default_h3_resolution")]
    pub h3_resolution: u8,

    /// How long a stretch of time one index entry covers, in minutes, up
    /// to a day. 60 unless set. The points of one file in one cell in one
    /// stretch are one entry, which keeps the first and last of their
    /// times to the second.
    #[serde(default = "default_time_bucket_minutes")]
    pub time_bucket_minutes: u32,
}

fn default_h3_resolution() -> u8 {
    9
}

fn default_time_bucket_minutes() -> u32 {
    60
}

impl Default for GpxRenderConfig {
    fn default() -> Self {
        GpxRenderConfig {
            common: RenderCommon::default(),
            h3_resolution: default_h3_resolution(),
            time_bucket_minutes: default_time_bucket_minutes(),
        }
    }
}

impl GpxRenderConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.h3_resolution > 15 {
            anyhow::bail!(
                "gpx: `h3_resolution = {}`: H3 has resolutions 0 to 15",
                self.h3_resolution
            );
        }
        if !(1..=24 * 60).contains(&self.time_bucket_minutes) {
            anyhow::bail!(
                "gpx: `time_bucket_minutes = {}`: give 1 to 1440, a day",
                self.time_bucket_minutes
            );
        }
        Ok(())
    }
}

impl datalib_source_common::IngestMethods for GpxConfig {
    const METHODS: &'static [datalib_source_common::IngestMethod] =
        &[datalib_source_common::IngestMethod::local("fswalk")];
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config that says nothing is the config `Default` builds.
    #[test]
    fn what_is_left_out_takes_its_default() {
        let download: GpxConfig = toml::from_str("").unwrap();
        download.validate().unwrap();
        assert_eq!(download.max_bytes, GpxConfig::default().max_bytes);
        assert!(!download.when_deleted_upstream.keeps());
        let render: GpxRenderConfig = toml::from_str("").unwrap();
        render.validate().unwrap();
        assert_eq!((render.h3_resolution, render.time_bucket_minutes), (9, 60));
        let made = GpxRenderConfig::default();
        assert_eq!((made.h3_resolution, made.time_bucket_minutes), (9, 60));
    }

    #[test]
    fn a_setting_that_cannot_work_is_refused_by_name() {
        let refused = |toml: &str| {
            let config: GpxRenderConfig = toml::from_str(toml).unwrap();
            config.validate().unwrap_err().to_string()
        };
        assert!(refused("h3_resolution = 16").contains("h3_resolution = 16"));
        for minutes in [0, 1441] {
            let said = refused(&format!("time_bucket_minutes = {minutes}"));
            assert!(said.contains("time_bucket_minutes"), "{said}");
        }
        let none: GpxConfig = toml::from_str("max_bytes = 0").unwrap();
        assert!(none.validate().is_err());
        let typo = toml::from_str::<GpxRenderConfig>("h3_resolutoin = 9").unwrap_err();
        assert!(typo.to_string().contains("h3_resolutoin"), "{typo}");
    }
}
