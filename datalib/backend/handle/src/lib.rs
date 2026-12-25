//! A handle: one identifier for a person in one namespace, normalized so
//! that the same person reached two ways reads the same.
//!
//! A handle is `<kind>:<value>` — `email:riker@enterprise.org`,
//! `tel:+12025550123`, `slack:T01/U02`. Where a native id *is* an email
//! address or a phone number it becomes one of those, not a per-app kind,
//! so one link covers every app that reaches a person by that number.
//! Renders write handles into the markdown as chip links, `[Name](uri)`
//! with the handle as a URI ([`Handle::to_uri`]), and the contacts app
//! links them to contacts; nothing here knows what a contact is.
//! `docs/dev/contacts.md` says how it all fits, and what a new kind
//! touches.
//!
//! A handle is stored: in render stores, in the index, and in the links a
//! person made in the contacts app. So a change to what a constructor
//! returns for some input bumps [`RULES_VERSION`]; the render step
//! re-renders every source when it moves, and the contacts store's test
//! names the rung that brings its links along.

use std::fmt;

use serde::{Deserialize, Serialize};
use strum::{EnumString, IntoStaticStr, VariantArray};

/// Bump whenever any constructor below returns something different for
/// some input — a spelling newly accepted or refused, a value normalized
/// another way. A new kind is not that: no handle already stored reads
/// differently, so it moves nothing.
pub const RULES_VERSION: u32 = 2;

/// How a handle is written, for a refusal to say.
pub const SPELLING: &str = "a handle is <kind>:<value>, such as email:riker@enterprise.org, \
                            tel:+12025550101 or slack:T01/U02";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumString, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum HandleKind {
    Email,
    Tel,
    /// A phone number a source wrote without its country code, by the
    /// digits it is dialled with at home ([`home_digits`]). Which country's
    /// is not known, so it is no `tel:` handle; what it may be is matched
    /// ([`Handle::may_be`]).
    TelLocal,
    Slack,
    /// A Discord account by its id (a snowflake), one across every server.
    Discord,
    /// A Signal account's id (ACI): the one identifier a Signal backup
    /// has for a person whose number it does not know.
    SignalAci,
    /// A person on Facebook, whose export names people and never numbers
    /// them: `name/<the name shown>`, or `deleted/<conversation id>` for
    /// an account deleted since, which only its one-to-one conversation
    /// tells apart from the others.
    Facebook,
    /// A LinkedIn member by the slug of their profile URL
    /// (`linkedin.com/in/<slug>`), which every connection and message
    /// sender in an export carries.
    Linkedin,
    /// A Google account: `id/<digits>`, the account's id, one across every
    /// Google product (Google Chat's `users/<id>`); or `name/<the name
    /// shown>`, for a comment on a Drive file, which names its author and
    /// nothing else, so two people of one name are one handle until a
    /// contact tells them apart.
    Google,
    /// A GitHub account by its login.
    Github,
    /// A GitLab account by its instance's host and its username
    /// (`gitlab.com/jlpicard`): a self-hosted GitLab is a namespace of
    /// its own.
    Gitlab,
    /// A Notion user by their id, for one Notion gives no address for (a
    /// bot, or a person whose address it withholds).
    Notion,
    /// A WhatsApp account by its linked id (the digits of an `…@lid` JID),
    /// for one the backup maps to no phone number.
    Whatsapp,
    /// A person tagged on faces in Apple Photos, by the uuid Photos mints
    /// for them.
    ApplePhotos,
    /// A person tagged in a Lightroom catalog, by the uuid Lightroom mints
    /// for the keyword that names them.
    Lightroom,
    /// The person whose library this is, wherever a source shows their
    /// own messages under a stand-in ("Me", "User", "Human"): one handle,
    /// `me:self`, for every source.
    Me,
    /// An AI model by the id its source gives it (`claude-opus-4-7`,
    /// `gpt-5.2-codex`), the author of what it answered.
    AiModel,
}

impl HandleKind {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Handle(String);

/// What [`Handle::in_text`] starts with.
pub const IN_TEXT: &str = "<datalib:handle/";

/// The first handle written as [`Handle::in_text`] in `text`, and its bytes.
pub fn next_in_text(text: &str) -> Option<(std::ops::Range<usize>, Handle)> {
    let mut from = 0;
    while let Some(start) = text[from..].find(IN_TEXT).map(|at| from + at) {
        let end = start + text[start..].find('>')?;
        if let Some(handle) = Handle::from_uri(&text[start + 1..end]) {
            return Some((start..end + 1, handle));
        }
        from = end;
    }
    None
}

/// `text` with each handle in it ([`Handle::in_text`]) as `call` names it.
pub fn name_in_text(text: &str, mut call: impl FnMut(&Handle) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((at, handle)) = next_in_text(rest) {
        out.push_str(&rest[..at.start]);
        out.push_str(&call(&handle));
        rest = &rest[at.end..];
    }
    out + rest
}

impl From<Handle> for String {
    fn from(h: Handle) -> String {
        h.0
    }
}

impl TryFrom<String> for Handle {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        Handle::parse(&s).ok_or_else(|| format!("{s:?} is not a handle"))
    }
}

impl Handle {
    /// An email address, lowercased, or a `mailto:` URI naming one.
    /// `Name <addr>` is not accepted: separating the name is the
    /// caller's parse, not a guess made here.
    pub fn email(addr: &str) -> Option<Self> {
        let addr = addr.trim();
        let addr = match strip_prefix_ignore_case(addr, "mailto:") {
            Some(uri) => uri.split_once('?').map_or(uri, |(a, _query)| a),
            None => addr,
        };
        let (local, domain) = addr.split_once('@')?;
        let well_formed = !local.is_empty()
            && !domain.is_empty()
            && !domain.contains('@')
            && domain.contains('.')
            && !addr
                .chars()
                .any(|c| c.is_whitespace() || is_hidden(c) || matches!(c, '<' | '>' | ','));
        well_formed.then(|| Self::of(HandleKind::Email, &addr.to_lowercase()))
    }

    /// A phone number already in international form: a leading `+`, then
    /// the country code and number, bare or as a `tel:` URI. Separators —
    /// spaces of any width, dashes of any length, dots, parentheses — are
    /// dropped, as is a trunk `(0)` written after the country code
    /// (`+44 (0)20 …`) and an extension or other `;` parameter. A number
    /// without its country code is refused rather than given one by guess.
    pub fn tel(number: &str) -> Option<Self> {
        let number = number.trim();
        let number = strip_prefix_ignore_case(number, "tel:").unwrap_or(number);
        let number = number.split_once(';').map_or(number, |(n, _params)| n);
        let folded: String = number
            .chars()
            .map(|c| if is_separator(c) { ' ' } else { c })
            .collect();
        let rest = folded.trim_start().strip_prefix('+')?;
        let rest = drop_trunk_zero(rest);
        let mut digits = String::with_capacity(rest.len());
        for c in rest.chars() {
            match c {
                '0'..='9' => digits.push(c),
                ' ' | '(' | ')' => {}
                _ => return None,
            }
        }
        // E.164 allows at most 15 digits; fewer than 7 is a short code.
        // Under country code 1 (NANP) every number has ten digits after
        // the 1, so anything shorter is a short code someone put `+1` on.
        let nanp = digits.starts_with('1');
        let plausible = if nanp {
            digits.len() == 11
        } else {
            (7..=15).contains(&digits.len()) && !digits.starts_with('0')
        };
        plausible.then(|| Self::of(HandleKind::Tel, &format!("+{digits}")))
    }

    /// A phone number written without its country code, as [`home_digits`]
    /// reads one.
    pub fn tel_local(number: &str) -> Option<Self> {
        home_digits(number).map(|digits| Self::of(HandleKind::TelLocal, &digits))
    }

    /// Whoever a source reached by `number`, as the source wrote it: with
    /// its country code or without.
    pub fn phone(number: &str) -> Option<Self> {
        Self::tel(number).or_else(|| Self::tel_local(number))
    }

    /// A WhatsApp JID. A person's JID is their phone number at
    /// `s.whatsapp.net`, so it becomes a `tel:` handle; a group
    /// (`@g.us`), a linked id (`@lid`, see [`Handle::whatsapp_lid`]) or
    /// anything else is not a phone number.
    pub fn whatsapp_jid(jid: &str) -> Option<Self> {
        let number = jid.strip_suffix("@s.whatsapp.net")?;
        let number = number.split_once(':').map_or(number, |(n, _device)| n);
        Self::tel(&format!("+{number}"))
    }

    /// A WhatsApp linked id, `<digits>@lid` (a device suffix dropped):
    /// the one name WhatsApp gives some accounts. Where the backup maps it
    /// to a number, the number's `tel:` handle is the person's instead.
    pub fn whatsapp_lid(jid: &str) -> Option<Self> {
        let id = jid.trim().strip_suffix("@lid")?;
        let id = id.split_once(':').map_or(id, |(n, _device)| n);
        (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Self::of(HandleKind::Whatsapp, id))
    }

    /// The person whose library this is: [`HandleKind::Me`].
    pub fn me() -> Self {
        Self::of(HandleKind::Me, "self")
    }

    /// An AI model by its id, trimmed and lowercased. An id holding
    /// whitespace or a control character is a sentence, not an id.
    pub fn ai_model(id: &str) -> Option<Self> {
        let id = id.trim().to_lowercase();
        let well_formed = !id.is_empty()
            && !id
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || is_hidden(c));
        well_formed.then(|| Self::of(HandleKind::AiModel, &id))
    }

    /// A Slack user, which is only unique within its workspace.
    pub fn slack(team_id: &str, user_id: &str) -> Option<Self> {
        let ok =
            |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        (ok(team_id) && ok(user_id))
            .then(|| Self::of(HandleKind::Slack, &format!("{team_id}/{user_id}")))
    }

    /// A Discord account by its id, the digits of a snowflake.
    pub fn discord(id: &str) -> Option<Self> {
        let id = id.trim();
        let well_formed = (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
        well_formed.then(|| Self::of(HandleKind::Discord, id))
    }

    /// A Signal ACI, a UUID: 32 hex digits, with or without the dashes,
    /// in any case. Spelled the way Signal does, lowercase with dashes.
    /// A PNI is not accepted here: it names a number, not a person, and
    /// the number is the handle.
    pub fn signal_aci(aci: &str) -> Option<Self> {
        Some(Self::of(
            HandleKind::SignalAci,
            &datalib_uuid_text::canonical(aci.trim())?,
        ))
    }

    /// A GitHub account by its login, lowercased, as GitHub matches it.
    /// A login is letters, digits and dashes; an app's account ends in
    /// `[bot]`.
    pub fn github(login: &str) -> Option<Self> {
        let login = login.trim().to_lowercase();
        let name = login.strip_suffix("[bot]").unwrap_or(&login);
        let well_formed = !name.is_empty()
            && name.len() <= 39
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        well_formed.then(|| Self::of(HandleKind::Github, &login))
    }

    /// A GitLab account by its instance's host (a port allowed) and its
    /// username, both lowercased, as GitLab matches a username.
    pub fn gitlab(host: &str, username: &str) -> Option<Self> {
        let host = host.trim().to_lowercase();
        let username = username.trim().to_lowercase();
        let host_ok = !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
        let user_ok = !username.is_empty()
            && username
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        (host_ok && user_ok).then(|| Self::of(HandleKind::Gitlab, &format!("{host}/{username}")))
    }

    /// A Notion user by their id, a UUID spelled lowercase with dashes.
    /// Where Notion gives the user's address, the address is the handle.
    pub fn notion_user(id: &str) -> Option<Self> {
        Some(Self::of(
            HandleKind::Notion,
            &datalib_uuid_text::canonical(id.trim())?,
        ))
    }

    /// A person in an Apple Photos library by their `ZPERSONUUID`, spelled
    /// lowercase with dashes.
    pub fn apple_photos_person(uuid: &str) -> Option<Self> {
        Some(Self::of(
            HandleKind::ApplePhotos,
            &datalib_uuid_text::canonical(uuid.trim())?,
        ))
    }

    /// A person in a Lightroom catalog by their keyword's `id_global`,
    /// spelled lowercase with dashes.
    pub fn lightroom_person(id_global: &str) -> Option<Self> {
        Some(Self::of(
            HandleKind::Lightroom,
            &datalib_uuid_text::canonical(id_global.trim())?,
        ))
    }

    /// A person on Facebook by the name the export shows, its whitespace
    /// trimmed and collapsed. Two people of one name are one handle: the
    /// export has nothing else to tell them apart by. Whether a name is a
    /// person at all — not Facebook's `Facebook user` for an account
    /// deleted since — is the caller's to decide.
    pub fn facebook_name(name: &str) -> Option<Self> {
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        is_shown_name(&name).then(|| Self::of(HandleKind::Facebook, &format!("name/{name}")))
    }

    /// The deleted account on the other side of the one-to-one Messenger
    /// conversation `conversation_id` (the digits its directory ends in).
    pub fn facebook_deleted(conversation_id: &str) -> Option<Self> {
        let id = conversation_id.trim();
        (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Self::of(HandleKind::Facebook, &format!("deleted/{id}")))
    }

    /// A Google account by the name a Drive comment shows for it, its
    /// whitespace trimmed and collapsed.
    pub fn google_name(name: &str) -> Option<Self> {
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        is_shown_name(&name).then(|| Self::of(HandleKind::Google, &format!("name/{name}")))
    }

    /// A Google account by its id, the digits Google Chat writes after
    /// `users/`.
    pub fn google_id(id: &str) -> Option<Self> {
        let id = id.trim();
        let well_formed = (1..=30).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
        well_formed.then(|| Self::of(HandleKind::Google, &format!("id/{id}")))
    }

    /// A LinkedIn member by their profile slug, already percent-decoded:
    /// lowercased, as LinkedIn matches it. A slug holding a `/`, `?`,
    /// `#`, `%` or whitespace is a URL not yet taken apart, and refused.
    pub fn linkedin(slug: &str) -> Option<Self> {
        let slug = slug.trim().to_lowercase();
        let well_formed = !slug.is_empty()
            && !slug.chars().any(|c| {
                c.is_whitespace()
                    || c.is_control()
                    || is_hidden(c)
                    || matches!(c, '/' | '?' | '#' | '%')
            });
        well_formed.then(|| Self::of(HandleKind::Linkedin, &slug))
    }

    /// The member a LinkedIn profile URL names: `http(s)://` on
    /// `linkedin.com` or any subdomain of it, then `/in/<slug>`, its
    /// slug percent-decoded; a trailing `/`, query or fragment is dropped.
    pub fn linkedin_profile_url(url: &str) -> Option<Self> {
        let url = url.trim();
        let rest = strip_prefix_ignore_case(url, "https://")
            .or_else(|| strip_prefix_ignore_case(url, "http://"))?;
        let (host, path) = rest.split_once('/')?;
        let host = host.to_ascii_lowercase();
        if host != "linkedin.com" && !host.ends_with(".linkedin.com") {
            return None;
        }
        let path = path.split(['?', '#']).next().unwrap_or_default();
        let slug = path.strip_prefix("in/")?;
        let slug = slug.strip_suffix('/').unwrap_or(slug);
        Self::linkedin(&percent_decode(slug)?)
    }

    /// A handle as written by [`Handle::as_str`]. `None` for an unknown
    /// kind or a value its kind would not have produced.
    pub fn parse(s: &str) -> Option<Self> {
        Self::rebuild(s).filter(|handle| handle.0 == s)
    }

    /// What a stored handle comes to under this build's rules: its value
    /// through its kind's constructor again. Unlike [`Handle::parse`] it
    /// takes a spelling an older build wrote, so a store can bring its
    /// handles along when [`RULES_VERSION`] moves.
    pub fn rebuild(stored: &str) -> Option<Self> {
        let (kind, value) = stored.split_once(':')?;
        match HandleKind::parse(kind)? {
            HandleKind::Email => Self::email(value),
            HandleKind::Tel => Self::tel(value),
            HandleKind::TelLocal => Self::tel_local(value),
            HandleKind::Slack => {
                let (team, user) = value.split_once('/')?;
                Self::slack(team, user)
            }
            HandleKind::Discord => Self::discord(value),
            HandleKind::SignalAci => Self::signal_aci(value),
            HandleKind::Facebook => match value.split_once('/')? {
                ("name", name) => Self::facebook_name(name),
                ("deleted", id) => Self::facebook_deleted(id),
                _ => None,
            },
            HandleKind::Linkedin => Self::linkedin(value),
            HandleKind::Google => match value.split_once('/')? {
                ("name", name) => Self::google_name(name),
                ("id", id) => Self::google_id(id),
                _ => None,
            },
            HandleKind::Github => Self::github(value),
            HandleKind::Gitlab => {
                let (host, username) = value.split_once('/')?;
                Self::gitlab(host, username)
            }
            HandleKind::Notion => Self::notion_user(value),
            HandleKind::Whatsapp => Self::whatsapp_lid(&format!("{value}@lid")),
            HandleKind::ApplePhotos => Self::apple_photos_person(value),
            HandleKind::Lightroom => Self::lightroom_person(value),
            HandleKind::Me => (value == "self").then(Self::me),
            HandleKind::AiModel => Self::ai_model(value),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn kind(&self) -> HandleKind {
        let kind = self.0.split_once(':').map_or("", |(k, _)| k);
        HandleKind::parse(kind).expect("a Handle is only built with a known kind")
    }

    pub fn value(&self) -> &str {
        self.0.split_once(':').map_or("", |(_, v)| v)
    }

    /// How plain text names a person it has no name for:
    /// `<datalib:handle/discord/1702>`, in the angle brackets RFC 3986 sets
    /// an address in text apart with. Whoever shows the text puts a name
    /// there ([`next_in_text`]).
    pub fn in_text(&self) -> String {
        format!(
            "{IN_TEXT}{}/{}>",
            self.kind().as_str(),
            percent_encode(self.value())
        )
    }

    /// The handle as a URI another app can follow: `mailto:` and `tel:`
    /// as the standards spell them, a Slack user as Slack's own deep
    /// link, a LinkedIn member as their profile's web address, and a kind
    /// with no scheme of its own (a Signal account id, a
    /// Facebook person) as `datalib:handle/<kind>/<value>`, the value
    /// percent-encoded but for its `/`s. This is the href of a chip
    /// link; [`Handle::from_uri`] reads it back, and
    /// `ui/src/cards/chipLinks.js` mirrors both.
    pub fn to_uri(&self) -> String {
        match self.kind() {
            HandleKind::Email => format!("mailto:{}", self.value()),
            HandleKind::Tel => format!("tel:{}", self.value()),
            HandleKind::Slack => {
                let (team, user) = self.value().split_once('/').unwrap_or((self.value(), ""));
                format!("slack://user?team={team}&id={user}")
            }
            HandleKind::Linkedin => {
                format!(
                    "https://www.linkedin.com/in/{}",
                    percent_encode(self.value())
                )
            }
            // No app follows a link to a Signal account id, so it takes
            // the spelling for a kind with no scheme of its own. Nor does
            // a GitHub profile's address serve: `github.com/<x>` is as
            // often an organization or one of GitHub's own pages. And a
            // `tel:` address wants a number's country.
            HandleKind::SignalAci
            | HandleKind::TelLocal
            | HandleKind::Discord
            | HandleKind::Facebook
            | HandleKind::Google
            | HandleKind::Github
            | HandleKind::Gitlab
            | HandleKind::Notion
            | HandleKind::Whatsapp
            | HandleKind::ApplePhotos
            | HandleKind::Lightroom
            | HandleKind::Me
            | HandleKind::AiModel => {
                format!(
                    "datalib:handle/{}/{}",
                    self.kind().as_str(),
                    percent_encode(self.value())
                )
            }
        }
    }

    /// The handle a URI names, or `None` for one that names no handle
    /// this build knows: `mailto:` (its query dropped), `tel:`,
    /// `slack://user?team=…&id=…` with the parameters in either order, a
    /// LinkedIn profile's web address, and `datalib:handle/<kind>/<value>`,
    /// the spelling for a kind that has no standard scheme of its own.
    pub fn from_uri(uri: &str) -> Option<Self> {
        let uri = uri.trim();
        if strip_prefix_ignore_case(uri, "mailto:").is_some() {
            return Self::email(uri);
        }
        if strip_prefix_ignore_case(uri, "tel:").is_some() {
            return Self::tel(uri);
        }
        if let Some(rest) = strip_prefix_ignore_case(uri, "datalib:handle/") {
            let (kind, value) = rest.split_once('/')?;
            return Self::rebuild(&format!("{kind}:{}", percent_decode(value)?));
        }
        if let Some(member) = Self::linkedin_profile_url(uri) {
            return Some(member);
        }
        let query = strip_prefix_ignore_case(uri, "slack://user?")?;
        let (mut team, mut user) = (None, None);
        for pair in query.split('&') {
            match pair.split_once('=') {
                Some(("team", t)) => team = Some(t),
                Some(("id", u)) => user = Some(u),
                _ => {}
            }
        }
        Self::slack(team?, user?)
    }

    /// The name in what a header showed beside this handle: `Will Riker
    /// <riker@enterprise.org>` names `Will Riker`, since the handle's own
    /// value in angle brackets is the handle, and a quoted name loses its
    /// quotes. Anything else is returned trimmed.
    pub fn name_in<'a>(&self, shown: &'a str) -> &'a str {
        let shown = shown.trim();
        let suffix = format!("<{}>", self.value());
        let name = match shown.len().checked_sub(suffix.len()) {
            Some(at) if shown.is_char_boundary(at) && shown[at..].eq_ignore_ascii_case(&suffix) => {
                shown[..at].trim()
            }
            _ => shown,
        };
        name.strip_prefix('"')
            .and_then(|n| n.strip_suffix('"'))
            .unwrap_or(name)
    }

    /// The handle a display name spells out, when it is one rather than
    /// a name: an address, a number in international form, a handle's
    /// URI or its stored form. A name that spells someone's identifier
    /// draws whoever it labels as that someone (`"picard@enterprise.org"
    /// <q@continuum.test>`).
    pub fn spelled_by(name: &str) -> Option<Self> {
        let name = name.trim();
        // The stored form first: `email:x@y` is an address too, of the
        // local part `email:x`.
        Self::parse(name)
            .or_else(|| Self::from_uri(name))
            .or_else(|| Self::email(name))
            .or_else(|| Self::tel(name))
    }

    /// A number's last [`SHARED_DIGITS`] digits, which any way of writing
    /// it at home ends in too; `None` for a handle that is no number.
    pub fn last_digits(&self) -> Option<&str> {
        matches!(self.kind(), HandleKind::Tel | HandleKind::TelLocal)
            .then(|| last_digits(self.value()))
    }

    /// How this number may be dialled at home, as [`home_digits`] reads
    /// one: with its country code, or without.
    /// Empty for a handle that is no number.
    pub fn dialled_at_home(&self) -> Vec<String> {
        match self.kind() {
            HandleKind::Tel => {}
            HandleKind::TelLocal => return vec![self.value().to_string()],
            _ => return Vec::new(),
        }
        let digits = self.value().trim_start_matches('+');
        let national = &digits[calling_code_len(digits).min(digits.len())..];
        let mut out: Vec<String> = [digits, national]
            .into_iter()
            .filter_map(home_digits)
            .collect();
        out.dedup();
        out
    }

    /// Whether a number [`home_digits`] read as `home` may be this one.
    pub fn may_be(&self, home: &str) -> bool {
        self.dialled_at_home().iter().any(|d| d == home)
    }

    /// The handle beside the name a source showed, as a person writes
    /// one: `Will Riker <riker@enterprise.org>`, `Will Riker
    /// (+15550123456)`, `Data (slack:T01/U02)`. The identifier alone when
    /// the name is empty or is the identifier, and the name as it is when
    /// it already ends with the identifier in that form (an email's
    /// `From: Will Riker <riker@enterprise.org>`). A chip link's title and
    /// its copied text; `copyText` in `ui/src/cards/contacts.ts` mirrors it.
    pub fn describe(&self, shown: &str) -> String {
        let shown = shown.trim();
        if shown.is_empty() || shown == self.value() || shown == self.as_str() {
            return self.value().to_string();
        }
        let beside = match self.kind() {
            HandleKind::Email => format!("<{}>", self.value()),
            HandleKind::Tel | HandleKind::TelLocal => format!("({})", self.value()),
            _ => format!("({})", self.as_str()),
        };
        let tail = shown
            .len()
            .checked_sub(beside.len())
            .and_then(|at| shown.get(at..));
        if tail.is_some_and(|t| t.eq_ignore_ascii_case(&beside)) {
            return shown.to_string();
        }
        match self.kind() {
            HandleKind::Email => format!("{shown} <{}>", self.value()),
            HandleKind::Tel | HandleKind::TelLocal => format!("{shown} ({})", self.value()),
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
            | HandleKind::AiModel => {
                format!("{shown} ({})", self.as_str())
            }
            HandleKind::Me => shown.to_string(),
        }
    }

    fn of(kind: HandleKind, value: &str) -> Self {
        Self(format!("{}:{value}", kind.as_str()))
    }
}

/// How many trailing digits the spellings of one number share: the fewest
/// a number may have.
pub const SHARED_DIGITS: usize = 7;

/// How many of a full number's first digits are its country code, which
/// ITU-T E.164 decides by those digits alone: 1 and 7 stand alone, some
/// codes are two digits, and every other is three.
fn calling_code_len(digits: &str) -> usize {
    let lead = |n: usize| digits.get(..n).and_then(|d| d.parse::<u8>().ok());
    match (lead(1), lead(2)) {
        (Some(1 | 7), _) => 1,
        (
            _,
            Some(
                20
                | 27
                | 30..=34
                | 36
                | 39..=41
                | 43..=49
                | 51..=58
                | 60..=66
                | 81
                | 82
                | 84
                | 86
                | 90..=95
                | 98,
            ),
        ) => 2,
        _ => 3,
    }
}

/// The last [`SHARED_DIGITS`] of a number's `digits`.
pub fn last_digits(digits: &str) -> &str {
    &digits[digits.len().saturating_sub(SHARED_DIGITS)..]
}

/// The digits of a phone number written without its country code, the way
/// it is dialled at home: `(202) 555-0101` is `2025550101`. Less what is
/// dialled before a number and is no part of it: any leading zero, and the
/// 1 before ten digits. `None` for one written in international form,
/// and for anything else.
pub fn home_digits(number: &str) -> Option<String> {
    let number = number.trim();
    let number = strip_prefix_ignore_case(number, "tel:").unwrap_or(number);
    let number = number.split_once(';').map_or(number, |(n, _params)| n);
    let mut digits = String::with_capacity(number.len());
    for c in number.chars() {
        match c {
            '0'..='9' => digits.push(c),
            '(' | ')' => {}
            c if is_separator(c) => {}
            _ => return None,
        }
    }
    let digits = digits.trim_start_matches('0');
    let digits = match digits.strip_prefix('1') {
        Some(ten) if ten.len() == 10 && !ten.starts_with('0') => ten,
        _ => digits,
    };
    (SHARED_DIGITS..=15)
        .contains(&digits.len())
        .then(|| digits.to_string())
}

/// A character that changes how a handle shows without showing itself:
/// Unicode's format characters (`Cf`). A bidi control reorders the text
/// around it, and a zero-width one makes two handles that look alike
/// different handles. `chipLinks.js` refuses the same set as `\p{Cf}`.
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// A name as a person would see it. A joiner (ZWNJ, ZWJ) may stay in
/// one: some scripts and emoji need it between two letters.
fn is_shown_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| c.is_control() || (is_hidden(c) && !matches!(c, '\u{200C}' | '\u{200D}')))
}

/// Every byte but an unreserved one (RFC 3986) and `/` as `%XX`, so a
/// name's spaces and accents survive a markdown link's href.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// [`percent_encode`] undone; `None` for a malformed escape or bytes that
/// are not UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(s.len());
    let mut rest = s.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        if b == b'%' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(b);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// What people put between the digits of a phone number, from any
/// keyboard: every Unicode space, the dashes and the minus sign, and the
/// dot. Parentheses are kept so a trunk `(0)` can still be seen.
fn is_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '-' | '.' | '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE58}' | '\u{FE63}' | '\u{FF0D}'
        )
}

/// `rest` (what follows the `+`) without a parenthesised `0` after the
/// country code. Dialled from abroad the trunk prefix is not dialled, so
/// `+44 (0)20 7946 0958` is `+442079460958`.
fn drop_trunk_zero(rest: &str) -> std::borrow::Cow<'_, str> {
    let squeezed: String = rest.chars().filter(|c| *c != ' ').collect();
    let country_code_len = squeezed
        .find("(0)")
        .filter(|&at| (1..=3).contains(&at) && squeezed[..at].bytes().all(|b| b.is_ascii_digit()));
    match country_code_len {
        Some(at) => format!("{}{}", &squeezed[..at], &squeezed[at + 3..]).into(),
        None => rest.into(),
    }
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn a_name_shown_with_its_address_is_the_name() {
        let riker = Handle::email("riker@enterprise.org").unwrap();
        assert_eq!(
            riker.name_in("Will Riker <Riker@Enterprise.org>"),
            "Will Riker"
        );
        assert_eq!(
            riker.name_in("\"Riker, Will\" <riker@enterprise.org>"),
            "Riker, Will"
        );
        assert_eq!(riker.name_in("<riker@enterprise.org>"), "");
        assert_eq!(riker.name_in(" Number One "), "Number One");
        assert_eq!(
            riker.name_in("Q <q@continuum.test>"),
            "Q <q@continuum.test>"
        );
    }

    #[test]
    fn a_name_spells_a_handle_only_when_it_is_one() {
        let email = Handle::email("picard@enterprise.org");
        for spelled in [
            " picard@enterprise.org ",
            "mailto:picard@enterprise.org",
            "email:picard@enterprise.org",
        ] {
            assert_eq!(Handle::spelled_by(spelled), email, "{spelled:?}");
        }
        assert_eq!(
            Handle::spelled_by("+1 202 555 0101"),
            Handle::tel("+12025550101")
        );
        assert_eq!(
            Handle::spelled_by("slack:T01/U02"),
            Handle::slack("T01", "U02")
        );
        for name in [
            "Jean-Luc Picard",
            "Q",
            "2025550101",
            "Picard <picard@enterprise.org>",
        ] {
            assert_eq!(Handle::spelled_by(name), None, "{name:?}");
        }
    }

    #[test]
    fn a_number_written_for_home_is_its_digits_less_any_leading_zero() {
        for (written, want) in [
            ("(202) 555-0101", Some("2025550101")),
            ("202.555.0101", Some("2025550101")),
            ("1-202-555-0101", Some("2025550101")),
            ("001 202 555 0101", Some("2025550101")),
            ("tel:202-555-0101;ext=4", Some("2025550101")),
            ("020 7946 0958", Some("2079460958")),
            ("0044 20 7946 0958", Some("442079460958")),
            ("555-0101", Some("5550101")),
            ("+1 202 555 0101", None),
            ("555-010", None),
            ("555-WARP-FAC", None),
            ("", None),
        ] {
            assert_eq!(home_digits(written).as_deref(), want, "{written:?}");
        }
    }

    /// A number dialled at home is the full number less its country code,
    /// and nothing longer is taken off it: `555-0101` without its area
    /// code could be anyone's.
    #[test]
    fn a_number_is_matched_only_with_its_country_code_off() {
        let is = |full: &str, home: &str| {
            Handle::tel(full)
                .unwrap()
                .may_be(&home_digits(home).unwrap())
        };
        assert!(is("+1 202 555 0101", "(202) 555-0101"));
        assert!(is("+1 202 555 0101", "1-202-555-0101"));
        assert!(is("+44 20 7946 0958", "020 7946 0958"));
        assert!(is("+44 20 7946 0958", "0044 20 7946 0958"));
        assert!(is("+39 06 698 1234", "06 698 1234"));
        assert!(is("+353 1 555 0101", "01 555 0101"));
        assert!(is("+86 138 0000 0101", "138 0000 0101"));
        assert!(!is("+1 202 555 0101", "555-0101"));
        assert!(!is("+1 202 555 0101", "(202) 555-0102"));
        assert!(!is("+44 20 7946 0958", "7946 0958"));
        assert!(!is("+353 1 555 0101", "531 555 0101"));
        let riker = Handle::email("2025550101@enterprise.org").unwrap();
        assert!(!riker.may_be("2025550101"));
        assert_eq!(riker.last_digits(), None);
        let tel = Handle::tel("+1 202 555 0101").unwrap();
        assert_eq!(tel.last_digits(), Some("5550101"));
    }

    /// A phone often records a number as it was dialled, and whoever it is
    /// was plain text. The handle says no country, and may be any full
    /// number with those digits.
    #[test]
    fn a_number_without_its_country_code_is_a_handle_of_its_own() {
        let local = Handle::tel_local("(202) 555-0101").unwrap();
        assert_eq!(local.as_str(), "tel_local:2025550101");
        for written in ["2025550101", "1-202-555-0101", "tel:202.555.0101"] {
            assert_eq!(Handle::phone(written), Some(local.clone()), "{written}");
        }
        let full = Handle::tel("+12025550101").unwrap();
        assert_eq!(Handle::phone("+1 202 555 0101"), Some(full.clone()));
        assert!(full.may_be(local.value()));
        assert!(Handle::tel("+442025550101").unwrap().may_be(local.value()));
        assert!(local.may_be("2025550101"));
        assert_eq!(local.last_digits(), Some("5550101"));
        assert_eq!(local.describe("Will Riker"), "Will Riker (2025550101)");
        for no_number in ["+1 202 555", "8880", "VERIZON", "2025550101~2025550102", ""] {
            assert_eq!(Handle::phone(no_number), None, "{no_number:?}");
        }
        assert_eq!(Handle::from_uri("tel:2025550101"), None);
        // What a constructor makes, `parse` takes.
        let odd = Handle::tel_local("10123456789").unwrap();
        assert_eq!(Handle::parse(odd.as_str()), Some(odd.clone()));
    }

    #[test]
    fn email_is_lowercased_and_trimmed() {
        let h = Handle::email("  Riker@Enterprise.ORG ").unwrap();
        assert_eq!(h.as_str(), "email:riker@enterprise.org");
        assert_eq!(h.kind(), HandleKind::Email);
        assert_eq!(h.value(), "riker@enterprise.org");
    }

    #[test]
    fn email_refuses_what_is_not_one_address() {
        for bad in [
            "",
            "riker",
            "@enterprise.org",
            "riker@",
            "riker@localhost",
            "Will Riker <riker@enterprise.org>",
            "riker@enterprise.org, troi@enterprise.org",
            "a@b@c.org",
        ] {
            assert_eq!(Handle::email(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn tel_keeps_digits_and_requires_a_country_code() {
        assert_eq!(
            Handle::tel("+1 (555) 012-3456").unwrap().as_str(),
            "tel:+15550123456"
        );
        assert_eq!(
            Handle::tel("+44 20.7946.0958").unwrap().as_str(),
            "tel:+442079460958"
        );
        for bad in [
            "5550123456",
            "+12345",
            "+1555012345678901",
            "+1 555 CALL NOW",
            "+0555012345",
            "+1123456",
            "+1 555 012 345",
            "+1 202 555 01234",
        ] {
            assert_eq!(Handle::tel(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn email_takes_a_mailto_uri_for_its_address() {
        let riker = Handle::email("riker@enterprise.org").unwrap();
        for spelling in [
            "mailto:riker@enterprise.org",
            "MAILTO:Riker@Enterprise.org",
            " mailto:riker@enterprise.org?subject=Away%20team ",
        ] {
            assert_eq!(Handle::email(spelling), Some(riker.clone()), "{spelling:?}");
        }
        assert_eq!(Handle::email("mailto:"), None);
        assert_eq!(Handle::parse("email:mailto:riker@enterprise.org"), None);
    }

    /// Every way the same number gets written — a vCard 4 `tel:` URI, an
    /// extension, a trunk `(0)`, a no-break space or an en dash from a
    /// phone's address book — is one handle, and that handle reads back
    /// through both `tel` and `parse` as itself.
    #[test]
    fn every_spelling_of_one_number_is_one_handle() {
        let numbers: [(&str, &[&str]); 3] = [
            ("+12025550101", &["1", "202", "555", "0101"]),
            ("+442079460958", &["44", "20", "7946", "0958"]),
            ("+33155501234", &["33", "1", "55", "50", "12", "34"]),
        ];
        let separators = [
            "", " ", "-", ".", "\u{00A0}", "\u{202F}", "\u{2009}", "\u{3000}", "\u{2010}",
            "\u{2011}", "\u{2013}", "\u{2014}", "\u{2212}", "\u{FF0D}",
        ];
        let wrappers: [fn(&str) -> String; 7] = [
            |n| n.to_string(),
            |n| format!("  {n}\t"),
            |n| format!("tel:{n}"),
            |n| format!("TEL:{n}"),
            |n| format!("{n};ext=42"),
            |n| format!("tel:{n};ext=42;phone-context=example.test"),
            |n| format!("\u{00A0}tel:{n};isub=1"),
        ];
        for (canonical, groups) in numbers {
            let want = Handle::tel(canonical).unwrap();
            assert_eq!(want.as_str(), format!("tel:{canonical}"));
            assert_eq!(Handle::tel(want.value()), Some(want.clone()));
            assert_eq!(Handle::parse(want.as_str()), Some(want.clone()));
            let (country, rest) = groups.split_first().unwrap();
            let mut spellings = Vec::new();
            for sep in separators {
                let national = rest.join(sep);
                spellings.push(format!("+{country}{sep}{national}"));
                let (area, subscriber) = rest.split_first().unwrap();
                let subscriber = subscriber.join(sep);
                spellings.push(format!("+{country} ({area}){sep}{subscriber}"));
                if *country != "1" {
                    spellings.push(format!("+{country}{sep}(0){area}{sep}{subscriber}"));
                    spellings.push(format!("+{country} (0) {area}{sep}{subscriber}"));
                }
            }
            let mut tried = 0;
            for spelling in &spellings {
                for wrap in wrappers {
                    let written = wrap(spelling);
                    let got = Handle::tel(&written);
                    assert_eq!(got.as_ref(), Some(&want), "{written:?}");
                    tried += 1;
                }
            }
            assert!(tried > 150, "{tried} spellings of {canonical}");
        }
    }

    #[test]
    fn a_zero_in_parentheses_is_dropped_only_after_the_country_code() {
        assert_eq!(
            Handle::tel("+44 (0)20 7946 0958").unwrap().as_str(),
            "tel:+442079460958"
        );
        assert_eq!(
            Handle::tel("+1 (202) 555-0101").unwrap().as_str(),
            "tel:+12025550101"
        );
        assert_eq!(
            Handle::tel("+49 30 (0)1234567").unwrap().as_str(),
            "tel:+493001234567",
            "a (0) further in is a digit someone bracketed, and kept"
        );
    }

    #[test]
    fn rebuild_reads_an_older_spelling_parse_refuses() {
        assert_eq!(
            Handle::rebuild("email:mailto:riker@enterprise.org"),
            Handle::email("riker@enterprise.org")
        );
        assert_eq!(Handle::rebuild("tel:+1123456"), None);
        assert_eq!(Handle::rebuild("fax:+12025550101"), None);
        let h = Handle::slack("T01", "U02").unwrap();
        assert_eq!(Handle::rebuild(h.as_str()), Some(h));
    }

    /// A WhatsApp sender and the same person's Signal number must be one
    /// handle, or a link made in one app does nothing in the other.
    #[test]
    fn whatsapp_person_jid_is_the_same_tel_handle_as_the_number() {
        let wa = Handle::whatsapp_jid("15550123456@s.whatsapp.net").unwrap();
        assert_eq!(wa, Handle::tel("+1 555 012 3456").unwrap());
        assert_eq!(
            Handle::whatsapp_jid("15550123456:12@s.whatsapp.net"),
            Some(wa)
        );
        assert_eq!(Handle::whatsapp_jid("120363000000000000@g.us"), None);
        assert_eq!(Handle::whatsapp_jid("123456789012345@lid"), None);
    }

    /// A sender WhatsApp knows only by a linked id, with no number the
    /// backup maps it to, was no handle at all: no chip, nothing to link.
    #[test]
    fn a_whatsapp_linked_id_is_a_handle_of_its_own() {
        let lid = Handle::whatsapp_lid("100000000000108@lid").unwrap();
        assert_eq!(lid.as_str(), "whatsapp:100000000000108");
        assert_eq!(Handle::whatsapp_lid("100000000000108:3@lid"), Some(lid));
        assert_eq!(Handle::whatsapp_lid("15550123456@s.whatsapp.net"), None);
        assert_eq!(Handle::whatsapp_lid("bridge-crew@g.us"), None);
        assert_eq!(Handle::whatsapp_lid("@lid"), None);
        assert_eq!(Handle::whatsapp_lid("12ab@lid"), None);
    }

    /// "Me" and a model's name were plain text: no chip to draw, nothing
    /// a contact could be linked to.
    #[test]
    fn me_and_an_ai_model_are_handles() {
        assert_eq!(Handle::me().as_str(), "me:self");
        assert_eq!(Handle::parse("me:self"), Some(Handle::me()));
        assert_eq!(Handle::parse("me:you"), None);
        let model = Handle::ai_model(" Claude-Opus-4-7 ").unwrap();
        assert_eq!(model.as_str(), "ai_model:claude-opus-4-7");
        assert_eq!(Handle::parse("ai_model:claude-opus-4-7"), Some(model));
        assert_eq!(Handle::ai_model("an answer"), None);
        assert_eq!(Handle::ai_model(""), None);
        assert_eq!(Handle::me().describe("Me"), "Me");
    }

    #[test]
    fn slack_is_scoped_to_its_workspace() {
        assert_eq!(
            Handle::slack("T01", "U02").unwrap().as_str(),
            "slack:T01/U02"
        );
        assert_eq!(Handle::slack("", "U02"), None);
        assert_eq!(Handle::slack("T01", "U02/x"), None);
        assert_eq!(
            Handle::slack("T_NCC1701D", "U_PICARD").unwrap().as_str(),
            "slack:T_NCC1701D/U_PICARD"
        );
    }

    #[test]
    fn signal_aci_is_a_uuid_however_it_was_written() {
        let aci = Handle::signal_aci("0195683AD14087F9BDF6234DA6D6880C").unwrap();
        assert_eq!(
            aci.as_str(),
            "signal_aci:0195683a-d140-87f9-bdf6-234da6d6880c"
        );
        assert_eq!(
            Handle::signal_aci(" 0195683a-d140-87f9-bdf6-234da6d6880c "),
            Some(aci)
        );
        for bad in [
            "",
            "0195683a",
            "0195683a-d140-87f9-bdf6-234da6d6880",
            "+15550123456",
            "g195683ad14087f9bdf6234da6d6880c",
        ] {
            assert_eq!(Handle::signal_aci(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn parse_round_trips_and_refuses_unnormalized_spellings() {
        for h in [
            Handle::email("riker@enterprise.org").unwrap(),
            Handle::tel("+15550123456").unwrap(),
            Handle::slack("T01", "U02").unwrap(),
            Handle::signal_aci("0195683ad14087f9bdf6234da6d6880c").unwrap(),
        ] {
            assert_eq!(Handle::parse(h.as_str()), Some(h.clone()));
        }
        assert_eq!(
            Handle::parse("signal_aci:0195683AD14087F9BDF6234DA6D6880C"),
            None
        );
        assert_eq!(Handle::parse("email:Riker@Enterprise.org"), None);
        assert_eq!(Handle::parse("tel:+1 555 012 3456"), None);
        assert_eq!(Handle::parse("fax:+15550123456"), None);
        assert_eq!(Handle::parse("riker@enterprise.org"), None);
    }

    #[test]
    fn every_kind_spells_and_parses_back() {
        for kind in HandleKind::VARIANTS {
            assert_eq!(HandleKind::parse(kind.as_str()), Some(*kind));
        }
    }

    /// A handle read back from a store goes through `parse`, so a row
    /// cannot carry a spelling the normalizers would not have produced.
    #[test]
    fn serde_round_trips_through_parse() {
        let h = Handle::tel("+15550123456").unwrap();
        let json = serde_json::to_string(&h).unwrap();
        assert_eq!(json, "\"tel:+15550123456\"");
        assert_eq!(serde_json::from_str::<Handle>(&json).unwrap(), h);
        assert!(serde_json::from_str::<Handle>("\"tel:+1 555\"").is_err());
    }

    /// The URI is what a chip link's href carries, so every kind has to
    /// come back from its own URI; the TS mirror in `chipLinks.js` is
    /// tested over the same cases.
    #[test]
    fn every_kind_round_trips_through_its_uri() {
        for (h, uri) in [
            (
                Handle::email("riker@enterprise.org").unwrap(),
                "mailto:riker@enterprise.org",
            ),
            (Handle::tel("+15550123456").unwrap(), "tel:+15550123456"),
            (
                Handle::tel_local("2025550103").unwrap(),
                "datalib:handle/tel_local/2025550103",
            ),
            (
                Handle::slack("T01", "U02").unwrap(),
                "slack://user?team=T01&id=U02",
            ),
            (
                Handle::discord("175928847299117063").unwrap(),
                "datalib:handle/discord/175928847299117063",
            ),
            (
                Handle::signal_aci("0195683ad14087f9bdf6234da6d6880c").unwrap(),
                "datalib:handle/signal_aci/0195683a-d140-87f9-bdf6-234da6d6880c",
            ),
            (
                Handle::facebook_name("Jean-Luc Picard").unwrap(),
                "datalib:handle/facebook/name/Jean-Luc%20Picard",
            ),
            (
                Handle::facebook_name("Beverly Crusher-Howard ☕").unwrap(),
                "datalib:handle/facebook/name/Beverly%20Crusher-Howard%20%E2%98%95",
            ),
            (
                Handle::facebook_deleted("1000000002").unwrap(),
                "datalib:handle/facebook/deleted/1000000002",
            ),
            (
                Handle::linkedin("jlpicard").unwrap(),
                "https://www.linkedin.com/in/jlpicard",
            ),
            (
                Handle::google_name("Geordi La Forge").unwrap(),
                "datalib:handle/google/name/Geordi%20La%20Forge",
            ),
            (
                Handle::google_id("110000000000000001708").unwrap(),
                "datalib:handle/google/id/110000000000000001708",
            ),
            (
                Handle::linkedin("jürgen-müller-1a2b").unwrap(),
                "https://www.linkedin.com/in/j%C3%BCrgen-m%C3%BCller-1a2b",
            ),
            (
                Handle::github("Data-Soong").unwrap(),
                "datalib:handle/github/data-soong",
            ),
            (
                Handle::github("dependabot[bot]").unwrap(),
                "datalib:handle/github/dependabot%5Bbot%5D",
            ),
            (
                Handle::gitlab("GitLab.com", "jlpicard").unwrap(),
                "datalib:handle/gitlab/gitlab.com/jlpicard",
            ),
            (
                Handle::notion_user("00000001-1701-4D00-8000-000000000001").unwrap(),
                "datalib:handle/notion/00000001-1701-4d00-8000-000000000001",
            ),
            (
                Handle::whatsapp_lid("100000000000108@lid").unwrap(),
                "datalib:handle/whatsapp/100000000000108",
            ),
            (
                Handle::apple_photos_person("C1D2E3F4-0081-4000-8000-000000000081").unwrap(),
                "datalib:handle/apple_photos/c1d2e3f4-0081-4000-8000-000000000081",
            ),
            (
                Handle::lightroom_person("C1D2E3F4-0207-4000-8000-000000000207").unwrap(),
                "datalib:handle/lightroom/c1d2e3f4-0207-4000-8000-000000000207",
            ),
            (Handle::me(), "datalib:handle/me/self"),
            (
                Handle::ai_model("claude-opus-4-7").unwrap(),
                "datalib:handle/ai_model/claude-opus-4-7",
            ),
        ] {
            assert_eq!(h.to_uri(), uri);
            assert_eq!(Handle::from_uri(uri), Some(h));
        }
        assert_eq!(
            Handle::from_uri("datalib:handle/signal_aci/0195683AD14087F9BDF6234DA6D6880C"),
            Handle::signal_aci("0195683ad14087f9bdf6234da6d6880c"),
            "an older or looser spelling still reads back"
        );
        assert_eq!(
            Handle::from_uri("mailto:Riker@Enterprise.org?subject=hi"),
            Handle::email("riker@enterprise.org")
        );
        assert_eq!(
            Handle::from_uri("slack://user?id=U02&team=T01"),
            Handle::slack("T01", "U02")
        );
        assert_eq!(Handle::from_uri("https://enterprise.org/riker"), None);
        assert_eq!(
            Handle::from_uri("https://www.linkedin.com/feed/update/urn:li:share:1"),
            None,
            "a post is not a person"
        );
        assert_eq!(Handle::from_uri("slack://channel?team=T01&id=C03"), None);
        assert_eq!(Handle::from_uri("datalib:group/slack"), None);
        // The spelling for a kind with no scheme of its own; every kind
        // this build has one, so a known kind reads back and an unknown
        // one is nothing.
        assert_eq!(
            Handle::from_uri("datalib:handle/tel/+15550123456"),
            Handle::tel("+15550123456")
        );
        assert_eq!(Handle::from_uri("datalib:handle/fax/+15550123456"), None);
    }

    #[test]
    fn a_forge_login_and_a_notion_id_are_taken_only_well_formed() {
        assert_eq!(
            Handle::github("  Data-Soong ").map(|h| h.to_string()),
            Some("github:data-soong".into())
        );
        assert_eq!(Handle::github("data soong"), None);
        assert_eq!(Handle::github("[bot]"), None);
        assert_eq!(Handle::github(&"x".repeat(40)), None);
        assert_eq!(
            Handle::gitlab("gitlab.enterprise.test:8443", "W.Riker_1").map(|h| h.to_string()),
            Some("gitlab:gitlab.enterprise.test:8443/w.riker_1".into())
        );
        assert_eq!(Handle::gitlab("", "jlpicard"), None);
        assert_eq!(Handle::gitlab("gitlab.com/x", "jlpicard"), None);
        assert_eq!(Handle::gitlab("gitlab.com", "a/b"), None);
        assert_eq!(Handle::notion_user("not-a-uuid"), None);
        let data = Handle::gitlab("gitlab.com", "data-soong").unwrap();
        assert_eq!(
            data.describe("Lt. Cmdr. Data"),
            "Lt. Cmdr. Data (gitlab:gitlab.com/data-soong)"
        );
    }

    #[test]
    fn a_handle_in_text_reads_back_and_anything_else_is_text() {
        for handle in [
            Handle::discord("1702").unwrap(),
            Handle::slack("T01", "U02").unwrap(),
            Handle::email("riker@enterprise.org").unwrap(),
        ] {
            let text = format!("<datalib:handle/nobody/1> Hail {}, now", handle.in_text());
            let (at, found) = next_in_text(&text).unwrap();
            assert_eq!(found, handle);
            assert_eq!(&text[at], handle.in_text());
            assert_eq!(
                name_in_text(&text, |_| "Will Riker".to_string()),
                "<datalib:handle/nobody/1> Hail Will Riker, now"
            );
        }
        assert_eq!(
            next_in_text("<datalib:handle/discord/17"),
            None,
            "cut short"
        );
        assert_eq!(next_in_text("datalib:handle/discord/1702"), None);
    }

    #[test]
    fn describe_puts_the_identifier_beside_the_name_once() {
        let email = Handle::email("riker@enterprise.org").unwrap();
        assert_eq!(
            email.describe("Will Riker"),
            "Will Riker <riker@enterprise.org>"
        );
        assert_eq!(
            email.describe("riker@enterprise.org"),
            "riker@enterprise.org"
        );
        assert_eq!(email.describe("  "), "riker@enterprise.org");
        // An email's sender is shown as its `From:` reads, address and all.
        assert_eq!(
            email.describe("Will Riker <Riker@Enterprise.org>"),
            "Will Riker <Riker@Enterprise.org>"
        );
        let tel = Handle::tel("+15550123456").unwrap();
        assert_eq!(tel.describe("Will Riker"), "Will Riker (+15550123456)");
        let slack = Handle::slack("T01", "U02").unwrap();
        assert_eq!(slack.describe("Data"), "Data (slack:T01/U02)");
        let aci = Handle::signal_aci("0195683ad14087f9bdf6234da6d6880f").unwrap();
        assert_eq!(
            aci.describe("Q"),
            "Q (signal_aci:0195683a-d140-87f9-bdf6-234da6d6880f)"
        );
        let deleted = Handle::facebook_deleted("42").unwrap();
        assert_eq!(
            deleted.describe("Facebook user"),
            "Facebook user (facebook:deleted/42)"
        );
    }

    #[test]
    fn a_facebook_name_is_its_words_and_nothing_else() {
        let riker = Handle::facebook_name("William Riker").unwrap();
        assert_eq!(riker.as_str(), "facebook:name/William Riker");
        assert_eq!(
            Handle::facebook_name("  William \t Riker\n"),
            Some(riker.clone())
        );
        assert_eq!(Handle::parse("facebook:name/William Riker"), Some(riker));
        assert_eq!(Handle::parse("facebook:name/William  Riker"), None);
        for bad in ["", "   ", "Q\u{0}"] {
            assert_eq!(Handle::facebook_name(bad), None, "{bad:?}");
        }
        assert_eq!(Handle::facebook_deleted("12a"), None);
        assert_eq!(Handle::facebook_deleted(""), None);
        assert_eq!(Handle::parse("facebook:Q"), None);
        assert_eq!(Handle::parse("facebook:other/Q"), None);
    }

    #[test]
    fn a_google_name_is_its_words_and_nothing_else() {
        let geordi = Handle::google_name("Geordi  La Forge ").unwrap();
        assert_eq!(geordi.as_str(), "google:name/Geordi La Forge");
        assert_eq!(Handle::parse("google:name/Geordi La Forge"), Some(geordi));
        assert_eq!(Handle::parse("google:name/Geordi  La Forge"), None);
        for bad in ["", "   ", "Q\u{0}"] {
            assert_eq!(Handle::google_name(bad), None, "{bad:?}");
        }
        assert_eq!(Handle::parse("google:Q"), None);
        assert_eq!(Handle::parse("google:other/Q"), None);
    }

    /// A Google Chat member with no address, and a deleted account, had
    /// no handle: no chip, no card, nothing `from:` could find.
    #[test]
    fn a_google_account_id_is_its_digits() {
        let guinan = Handle::google_id(" 110000000000000001708 ").unwrap();
        assert_eq!(guinan.as_str(), "google:id/110000000000000001708");
        assert_eq!(
            Handle::parse("google:id/110000000000000001708"),
            Some(guinan.clone())
        );
        assert_eq!(
            guinan.describe("Guinan"),
            "Guinan (google:id/110000000000000001708)"
        );
        for bad in ["", "users/1708", "17o8", "1 708", &"1".repeat(31)] {
            assert_eq!(Handle::google_id(bad), None, "{bad:?}");
        }
        assert_eq!(Handle::parse("google:id/ 1708"), None);
    }

    /// Every way an export or a browser writes one profile's address is
    /// one handle: the connection, the message sender and the recipient
    /// have to meet on it.
    #[test]
    fn every_spelling_of_one_linkedin_profile_is_one_handle() {
        let picard = Handle::linkedin("jlpicard").unwrap();
        assert_eq!(picard.as_str(), "linkedin:jlpicard");
        for url in [
            "https://www.linkedin.com/in/jlpicard",
            " https://www.linkedin.com/in/jlpicard/ ",
            "http://linkedin.com/in/JLPicard",
            "https://fr.linkedin.com/in/jlpicard?trk=profile",
            "HTTPS://WWW.LINKEDIN.COM/in/jlpicard#about",
        ] {
            assert_eq!(
                Handle::linkedin_profile_url(url),
                Some(picard.clone()),
                "{url:?}"
            );
        }
        assert_eq!(
            Handle::linkedin_profile_url(
                "https://www.linkedin.com/in/j%c3%bcrgen-m%c3%bcller-1a2b"
            ),
            Handle::linkedin("Jürgen-Müller-1a2b"),
            "an export writes a slug's accents escaped, in lowercase hex"
        );
        for bad in [
            "",
            "jlpicard",
            "https://www.linkedin.com/in/",
            "https://www.linkedin.com/company/starfleet",
            "https://notlinkedin.com/in/jlpicard",
            "https://www.linkedin.com.evil.test/in/jlpicard",
            "https://www.linkedin.com/in/jl/picard",
            "https://www.linkedin.com/in/jl%2",
        ] {
            assert_eq!(Handle::linkedin_profile_url(bad), None, "{bad:?}");
        }
        for bad in ["", " ", "jl picard", "jl/picard", "jl%20picard", "a?b"] {
            assert_eq!(Handle::linkedin(bad), None, "{bad:?}");
        }
        assert_eq!(Handle::parse("linkedin:JLPicard"), None);
        assert_eq!(Handle::rebuild("linkedin:JLPicard"), Some(picard));
    }

    /// A bidi control or an invisible character let one handle look like
    /// another's, or reorder what its chip shows; `chip_links.test.ts`
    /// refuses the same URIs.
    #[test]
    fn a_handle_that_does_not_show_as_it_is_is_refused() {
        for invisible in [
            "\u{202E}", "\u{2066}", "\u{200F}", "\u{200B}", "\u{2060}", "\u{FEFF}", "\u{00AD}",
        ] {
            for uri in [
                format!("mailto:picard{invisible}@enterprise.example"),
                format!(
                    "datalib:handle/facebook/name/{}",
                    percent_encode(&format!("Jean{invisible}Luc"))
                ),
                format!(
                    "datalib:handle/google/name/{}",
                    percent_encode(&format!("Geordi{invisible}"))
                ),
                format!(
                    "datalib:handle/ai_model/{}",
                    percent_encode(&format!("claude{invisible}"))
                ),
                format!(
                    "https://www.linkedin.com/in/{}",
                    percent_encode(&format!("jl{invisible}picard"))
                ),
            ] {
                assert_eq!(Handle::from_uri(&uri), None, "{uri:?}");
            }
        }
        assert_eq!(
            Handle::from_uri(&format!(
                "datalib:handle/facebook/name/{}",
                percent_encode("Ro\u{200D}Laren")
            ))
            .map(|h| h.to_string()),
            Some("facebook:name/Ro\u{200D}Laren".into()),
            "a joiner inside a name, where a script needs one, is kept"
        );
        assert_eq!(
            Handle::google_name("Geordi\u{200C}"),
            Some(Handle::of(HandleKind::Google, "name/Geordi\u{200C}"))
        );
        assert_eq!(
            Handle::linkedin("jl\u{200D}picard"),
            None,
            "but not in a slug"
        );
        assert_eq!(
            Handle::rebuild("email:picard\u{200B}@enterprise.example"),
            None,
            "a handle an older build stored this way is no handle now"
        );
    }

    /// `is_hidden` is Unicode's `Cf`, written by hand; `regex` knows the
    /// category, so this names the code point a Unicode update moved.
    #[test]
    fn hidden_is_every_format_character() {
        let cf = regex::Regex::new(r"^\p{Cf}$").unwrap();
        let mut buf = [0; 4];
        for c in (0..=u32::from(char::MAX)).filter_map(char::from_u32) {
            assert_eq!(
                is_hidden(c),
                cf.is_match(c.encode_utf8(&mut buf)),
                "U+{:04X}",
                u32::from(c)
            );
        }
    }

    #[test]
    fn a_malformed_escape_names_no_handle() {
        assert_eq!(Handle::from_uri("datalib:handle/facebook/name/Q%2"), None);
        assert_eq!(Handle::from_uri("datalib:handle/facebook/name/Q%FF"), None);
    }
}
