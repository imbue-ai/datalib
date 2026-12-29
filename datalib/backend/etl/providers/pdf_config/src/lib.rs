//! Provider-owned config schema for the `pdf` source. Schema-only
//! (serde + anyhow), so `datalib-step` can name [`PdfConfig`] without
//! linking the provider.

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

/// The pdf-owned slice of a `pdf` source. The scan root is
/// `fswalk.path`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PdfConfig {
    /// Settings every download takes: the attachment size limit, when
    /// to give up, the JSONL tape, and whether to download at all.
    #[serde(default)]
    pub common: SourceCommon,

    /// The tree to scan.
    #[serde(default)]
    pub fswalk: Option<LocalPath>,

    /// Gitignore-shaped patterns pruned from the scan, in addition to
    /// the `.gitignore` files inside a git repository and any `.ignore`
    /// files in the tree. Matched the way ripgrep
    /// matches them, so `**`, anchored `/`, and character classes all
    /// behave as expected.
    #[serde(default)]
    pub ignore: Vec<String>,

    /// Skip files larger than this — bytes, or a string like `"1 GB"`;
    /// 512 MiB unless set. A multi-gigabyte PDF is nearly always a
    /// scanned book or a corrupt file, and either way we do not want
    /// one document to stall a whole scan.
    #[serde(
        default = "default_max_bytes",
        deserialize_with = "byte_size::deserialize_opt"
    )]
    #[schemars(with = "Option<byte_size::ByteSize>")]
    pub max_bytes: Option<u64>,

    /// What becomes of a PDF you delete from the folder. By default it
    /// goes from Datalib too. `"keep_local_copy"` keeps it here, marked as
    /// deleted, which takes a copy of every PDF in the folder: a file can
    /// only be kept if it was copied while it was there.
    #[serde(default)]
    pub when_deleted_upstream: WhenDeletedUpstream,

    /// Run OCR over pages that carry no extractable text.
    #[serde(default)]
    pub ocr: bool,
}

fn default_max_bytes() -> Option<u64> {
    Some(512 * 1024 * 1024)
}

impl PdfConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.ocr {
            anyhow::bail!(
                "pdf: `ocr = true` is not supported yet — this build classifies scanned \
                 PDFs and records them in `pdf_documents.needs_ocr` without converting \
                 them. Remove the key (or set it false) to proceed."
            );
        }
        if let Some(0) = self.max_bytes {
            anyhow::bail!(
                "pdf: `max_bytes = 0` would skip every file; omit it for the 512 MiB \
                 default, or set a larger size"
            );
        }
        Ok(())
    }
}

/// Params for the render step. Render re-reads the raw store and needs
/// no provider-specific knobs of its own, so this is the shared bare
/// envelope (see the per-phase params split).
pub type PdfRenderConfig = datalib_source_common::BareRenderConfig;

impl datalib_source_common::IngestMethods for PdfConfig {
    const METHODS: &'static [datalib_source_common::IngestMethod] =
        &[datalib_source_common::IngestMethod::local("fswalk")];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_validates() {
        PdfConfig::default().validate().unwrap();
    }

    #[test]
    fn ocr_true_is_rejected_loudly() {
        let c = PdfConfig {
            ocr: true,
            ..Default::default()
        };
        let err = c.validate().unwrap_err().to_string();
        assert!(err.contains("not supported yet"), "{err}");
    }

    #[test]
    fn zero_max_bytes_is_rejected() {
        let c = PdfConfig {
            max_bytes: Some(0),
            ..Default::default()
        };
        let err = c.validate().unwrap_err().to_string();
        // Omitting it gives 512 MiB, so the message must not say "omit
        // it for no limit".
        assert!(err.contains("512 MiB"), "{err}");
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let e = toml::from_str::<PdfConfig>("ocrr = true").unwrap_err();
        assert!(e.to_string().contains("ocrr"), "{e}");
    }

    #[test]
    fn max_bytes_defaults_to_512mib() {
        let c: PdfConfig = toml::from_str("").unwrap();
        assert_eq!(c.max_bytes, Some(512 * 1024 * 1024));
    }

    /// The knob reads as a person writes it: TOML's own `_` separators
    /// on an integer, or a string with a unit.
    #[test]
    fn max_bytes_reads_integers_and_unit_strings() {
        let c: PdfConfig = toml::from_str("max_bytes = 512_000_000").unwrap();
        assert_eq!(c.max_bytes, Some(512_000_000));
        let c: PdfConfig = toml::from_str(r#"max_bytes = "512 MiB""#).unwrap();
        assert_eq!(c.max_bytes, Some(512 * 1024 * 1024));
        let e = toml::from_str::<PdfConfig>(r#"max_bytes = "512 XB""#).unwrap_err();
        assert!(e.to_string().contains("unknown unit"), "{e}");
    }
}
