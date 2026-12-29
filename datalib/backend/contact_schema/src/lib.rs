//! `NormalizedContact`: a person as one source describes them — a Slack
//! user, a vCard, a LinkedIn connection, a contact someone made in the
//! contacts app. Many describe the same person; `source_id` tells them
//! apart. This crate is only the shape, so anything can take it: the
//! render crates fill it from raw rows, contact-common renders it, the
//! contacts app answers in it. `docs/dev/contacts.md` says who produces
//! one and who reads it.

use datalib_handle::{Handle, HandleKind};
use serde::{Deserialize, Serialize};
use strum::{EnumString, IntoStaticStr, VariantArray};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedContact {
    /// Who describes the person: a source's group id, or the contacts app.
    pub source_id: String,
    /// That source's own id for them: a vCard UID, a Slack user id, a
    /// profile URL, a contact id.
    pub key: String,
    pub kind: ContactKind,
    /// The names the source shows, the one it prefers first.
    pub names: Vec<String>,
    pub handles: Vec<ContactHandle>,
    #[serde(default, deserialize_with = "read_photo")]
    pub photo: Option<Photo>,
    /// Where the app serves the photo from, as a path on its own origin:
    /// a source's photo at its blob-store address (`/data/…`), or the
    /// contacts app's (`/applet/…`) for a contact a person gave one.
    /// Never another host's URL, which the app does not fetch unasked.
    /// `None` draws the person's initial instead.
    #[serde(default)]
    pub photo_url: Option<String>,
    pub org: Option<String>,
    pub title: Option<String>,
    pub note: Option<String>,
    /// Anything else the source says, in its order: an address, a
    /// birthday, when a connection was made.
    pub details: Vec<Detail>,
    /// The groups the person is filed under.
    pub groups: Vec<String>,
    /// For a group: the names of its members.
    pub members: Vec<String>,
    /// The person's own page at the source, where it has one.
    pub source_url: Option<String>,
    /// Stamps the record itself carries, as the source wrote them.
    pub created_at: Option<String>,
    pub modified_at: Option<String>,
    /// The person whose account this source is: who signed in, whose
    /// mailbox it is; for the contacts app, a contact marked as them. The
    /// search reads each such contact's handles as `me`
    /// (`docs/dev/contacts.md` §"Searching for a person").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account: bool,
}

/// How much of one source a person wrote: that source's rows in the grid
/// by their handles, which is what `from:` finds there. The grid index
/// counts it from its rows; no source says it, so no record carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub items: u64,
    /// The newest row's stamp, in UTC.
    pub last_at: Option<String>,
}

impl NormalizedContact {
    pub fn new(source_id: impl Into<String>, key: impl Into<String>, kind: ContactKind) -> Self {
        Self {
            source_id: source_id.into(),
            key: key.into(),
            kind,
            names: Vec::new(),
            handles: Vec::new(),
            photo: None,
            photo_url: None,
            org: None,
            title: None,
            note: None,
            details: Vec::new(),
            groups: Vec::new(),
            members: Vec::new(),
            source_url: None,
            created_at: None,
            modified_at: None,
            account: false,
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.names.first().map(String::as_str)
    }

    pub fn holds(&self, handle: &Handle) -> bool {
        self.handles
            .iter()
            .any(|h| h.handle.as_ref() == Some(handle))
    }

    /// Whether `name` is not a name but a handle this record does not
    /// hold ([`Handle::spelled_by`]): shown as the person's name, it
    /// would draw them as whoever that handle is.
    pub fn is_anothers_handle(&self, name: &str) -> bool {
        Handle::spelled_by(name).is_some_and(|h| !self.holds(&h))
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ContactKind {
    Person,
    /// Several people behind one identity: a household's shared
    /// address, a mailing list, a vCard group.
    Group,
}

impl ContactKind {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

/// The URI of a chip naming whoever one contact's page is about, by the
/// page's id, for a card with no handle to name them by.
/// `contactPageFromUri` in `ui/src/cards/chipLinks.js` reads it.
pub fn contact_page_uri(page: &str) -> String {
    format!("datalib:contact_page/{page}")
}

/// One way to reach the person, as the source wrote it. `handle` is the
/// normalized identifier when there is one; a phone number written
/// without its country code has none, and is kept anyway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactHandle {
    pub medium: Medium,
    /// The source's word for it: `work`, `cell`, `home`.
    pub label: Option<String>,
    pub value: String,
    pub handle: Option<Handle>,
    /// A partial date (`2019`, `2019-06`, `2019-06-14`) by which it had
    /// stopped working; only the contacts app records this.
    pub stopped_working_by: Option<String>,
}

impl ContactHandle {
    pub fn email(label: Option<String>, value: impl Into<String>) -> Self {
        let value = value.into();
        Self {
            medium: Medium::Email,
            handle: Handle::email(&value),
            label,
            value,
            stopped_working_by: None,
        }
    }

    pub fn phone(label: Option<String>, value: impl Into<String>) -> Self {
        let value = value.into();
        Self {
            medium: Medium::Phone,
            handle: Handle::tel(&value),
            label,
            value,
            stopped_working_by: None,
        }
    }

    /// The digits of a phone number written without its country code
    /// ([`datalib_handle::home_digits`]).
    pub fn home_digits(&self) -> Option<String> {
        let full = |h: &Handle| h.kind() == HandleKind::Tel;
        (self.medium == Medium::Phone && !self.handle.as_ref().is_some_and(full))
            .then(|| datalib_handle::home_digits(&self.value))
            .flatten()
    }

    /// A handle with nothing the source wrote beside it: what chat-common
    /// knows of an author.
    pub fn of(handle: Handle) -> Self {
        Self {
            medium: Medium::of_kind(handle.kind()),
            label: None,
            value: handle.value().to_string(),
            handle: Some(handle),
            stopped_working_by: None,
        }
    }
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Medium {
    Email,
    Phone,
    Other,
}

impl Medium {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    pub fn of_kind(kind: HandleKind) -> Self {
        match kind {
            HandleKind::Email => Medium::Email,
            HandleKind::Tel | HandleKind::TelLocal => Medium::Phone,
            HandleKind::Slack
            | HandleKind::Discord
            | HandleKind::SignalAci
            | HandleKind::Facebook
            | HandleKind::Linkedin
            | HandleKind::Google
            | HandleKind::Github
            | HandleKind::Gitlab
            | HandleKind::Notion
            | HandleKind::Whatsapp
            | HandleKind::ApplePhotos
            | HandleKind::Lightroom
            | HandleKind::Me
            | HandleKind::AiModel => Medium::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detail {
    pub label: String,
    pub value: String,
}

impl Detail {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
        }
    }
}

/// The image types a browser draws in an `<img>`: what a `photo_url`
/// may serve. Anything else is kept as the source gave it and has no
/// URL, so the chip draws an initial.
pub const DRAWABLE_PHOTO_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Whether `content_type` (parameters and case ignored, `image/jpg`
/// read as `image/jpeg`) is one of [`DRAWABLE_PHOTO_TYPES`].
pub fn is_drawable_photo(content_type: &str) -> bool {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let ct = if ct == "image/jpg" {
        "image/jpeg".to_string()
    } else {
        ct
    };
    DRAWABLE_PHOTO_TYPES.contains(&ct.as_str())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Photo {
    /// The image, in the blob store of the step `step`
    /// (`<group>/<function>`) under the blake3 of its bytes, with the
    /// type the store holds it as.
    Stored {
        step: String,
        blake3: String,
        content_type: String,
    },
    /// The image, in the blob store of the step `step`, linked by its key
    /// there, the ref `file` on the edge table `edge`, with the type the
    /// store holds it as. A render writes one only for a photo the store
    /// holds, so a page never draws a photo it cannot load.
    Keyed {
        step: String,
        edge: String,
        file: String,
        content_type: String,
    },
    /// Only where it can be fetched; nothing fetched it yet.
    Url(String),
}

/// A render store written before photos were linked holds the retired
/// `Inline` spelling, whose bytes were never kept; it reads as no photo
/// until the document renders again.
fn read_photo<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Photo>, D::Error> {
    #[derive(Deserialize)]
    enum Retired {
        Inline(serde::de::IgnoredAny),
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Written {
        Current(Photo),
        Retired(Retired),
    }
    Ok(match Option::<Written>::deserialize(d)? {
        Some(Written::Current(photo)) => Some(photo),
        Some(Written::Retired(Retired::Inline(_))) | None => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_image_a_browser_draws_is_drawable() {
        for ok in [
            "image/png",
            "IMAGE/JPEG",
            "image/jpg",
            "image/webp; q=1",
            "image/gif",
        ] {
            assert!(is_drawable_photo(ok), "{ok}");
        }
        for no in [
            "application/octet-stream",
            "image/svg+xml",
            "image/heic",
            "",
            "text/html",
        ] {
            assert!(!is_drawable_photo(no), "{no}");
        }
    }

    #[test]
    fn a_number_without_its_country_code_is_kept_without_a_handle() {
        let h = ContactHandle::phone(Some("cell".into()), "(555) 010-1234");
        assert_eq!(h.value, "(555) 010-1234");
        assert_eq!(h.handle, None);
        let h = ContactHandle::phone(None, "+1 555 010 1234");
        assert_eq!(h.handle.unwrap().as_str(), "tel:+15550101234");
    }

    /// A contact a render store kept from before photos were linked
    /// still reads, without the photo whose bytes were never stored; one
    /// written now reads back as it was.
    #[test]
    fn a_retired_inline_photo_reads_as_none() {
        let mut c = NormalizedContact::new("tng", "riker", ContactKind::Person);
        let mut old = serde_json::to_value(&c).unwrap();
        old["photo"] = serde_json::json!({"Inline": {"content_type": "image/png"}});
        let read: NormalizedContact = serde_json::from_value(old).unwrap();
        assert_eq!(read.photo, None);

        c.photo = Some(Photo::Stored {
            step: "tng/ingest".into(),
            blake3: "ab".repeat(32),
            content_type: "image/png".into(),
        });
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<NormalizedContact>(&json).unwrap(), c);
        c.photo = None;
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<NormalizedContact>(&json).unwrap(), c);
    }

    #[test]
    fn strum_and_serde_agree() {
        for k in ContactKind::VARIANTS {
            assert_eq!(serde_json::to_value(k).unwrap(), k.as_str());
            assert_eq!(ContactKind::parse(k.as_str()), Some(*k));
        }
        for m in Medium::VARIANTS {
            assert_eq!(serde_json::to_value(m).unwrap(), m.as_str());
        }
    }
}
