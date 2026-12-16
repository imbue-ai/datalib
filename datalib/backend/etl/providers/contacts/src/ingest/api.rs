//! What CardDAV asks a WebDAV server and reads out of its replies (the
//! requests and the `multistatus` walk are [`datalib_etl_web::dav`]'s), and
//! the vCard helpers the ingest and render sides share.

use quick_xml::events::BytesStart;

use datalib_etl::content_line;
use datalib_etl_web::dav::sync::{CollectionKind, ObjectProps};
use datalib_etl_web::dav::{self as webdav, DavProps};
use datalib_etl_web::http::{HttpService, LatchkeySettings};

pub use datalib_etl_web::dav::DavError;

/// The latchkey service every CardDAV request runs under. The trailing
/// host-specific keying happens inside latchkey based on the URL
/// host; this value is just what shows up in playback fixtures +
/// telemetry events.
pub const HTTP_SERVICE: HttpService = HttpService::Carddav;

pub const KIND: CollectionKind = CollectionKind {
    service: HTTP_SERVICE,
    ns_decl: r#"xmlns:card="urn:ietf:params:xml:ns:carddav""#,
    data_prop: "card:address-data",
    multiget: "card:addressbook-multiget",
};

pub type DavResponse = webdav::DavResponse<ContactProps>;
pub type Multistatus = webdav::Multistatus<ContactProps>;

/// The CardDAV properties of one `<response>`. Servers vary widely in
/// which they return, so each is `Some` only when it came back with a
/// value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactProps {
    pub etag: Option<String>,
    pub display_name: Option<String>,
    pub description: Option<String>,
    /// `<getctag>` (the AppleCalServer "cheap collection version"
    /// extension, since standardized as `<sync-token>` but
    /// universally implemented under the older name too).
    pub ctag: Option<String>,
    pub addressbook_home_set: Option<String>,
    /// `<resourcetype>` holds `<addressbook/>`: the home-set listing
    /// also names the home itself, and some servers proxies and
    /// calendars.
    pub is_addressbook: bool,
    /// The raw vCard from `<address-data>`. Only present on
    /// sync-collection / multiget responses, not on PROPFINDs.
    pub vcard: Option<String>,
}

impl DavProps for ContactProps {
    fn leaf(&mut self, name: &str, parent: &str, text: String) {
        let trimmed = text.trim();
        let some = || (!trimmed.is_empty()).then(|| trimmed.to_string());
        match (name, parent) {
            ("href", "addressbook-home-set") => self.addressbook_home_set = some(),
            ("getetag", _) => self.etag = some(),
            ("displayname", _) => self.display_name = some(),
            ("addressbook-description", _) => self.description = some(),
            ("getctag", _) => self.ctag = some(),
            // Not trimmed: the card is what the server stored.
            ("address-data", _) if !trimmed.is_empty() => self.vcard = Some(text),
            _ => {}
        }
    }

    fn empty(&mut self, name: &str, parent: &str, _element: &BytesStart<'_>) {
        if name == "addressbook" && parent == "resourcetype" {
            self.is_addressbook = true;
        }
    }
}

impl ObjectProps for ContactProps {
    fn etag(&self) -> Option<&str> {
        self.etag.as_deref()
    }
    fn data(&self) -> Option<&str> {
        self.vcard.as_deref()
    }
}

/// PROPFIND body asking for `addressbook-home-set` on a principal
/// URL. Depth `0`.
pub const BODY_ADDRESSBOOK_HOME_SET: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<propfind xmlns="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav">
  <prop>
    <card:addressbook-home-set/>
  </prop>
</propfind>
"#;

/// PROPFIND body listing addressbooks under a home-set URL. Asks for
/// the metadata we promote to columns. Depth `1`.
pub const BODY_LIST_ADDRESSBOOKS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<propfind xmlns="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">
  <prop>
    <resourcetype/>
    <displayname/>
    <card:addressbook-description/>
    <cs:getctag/>
  </prop>
</propfind>
"#;

pub fn body_sync_collection(prev_token: &str) -> String {
    KIND.body_sync_collection(prev_token)
}

pub async fn propfind(
    url: &str,
    depth: &str,
    body: &str,
    latchkey: &LatchkeySettings,
) -> Result<Multistatus, DavError> {
    webdav::propfind(HTTP_SERVICE, url, depth, body, latchkey).await
}

pub async fn list_members(
    url: &str,
    body: &str,
    latchkey: &LatchkeySettings,
) -> Result<Multistatus, DavError> {
    webdav::list_members(HTTP_SERVICE, url, body, latchkey).await
}

// vCard utility helpers

/// Split a `.vcf` body into individual `BEGIN:VCARD…END:VCARD`
/// blocks. Tolerates CRLF / LF / mixed line endings and case-
/// insensitive markers (RFC 6350 §3.3 says "BEGIN" / "END" are
/// case-insensitive in practice every server emits uppercase, but
/// stay defensive).
pub fn split_vcards(body: &str) -> Vec<String> {
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    let mut out: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    for line in normalized.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("BEGIN:VCARD") {
            current = Some(String::new());
        }
        if let Some(buf) = current.as_mut() {
            buf.push_str(line);
            buf.push('\n');
        }
        if trimmed.eq_ignore_ascii_case("END:VCARD") {
            if let Some(buf) = current.take() {
                out.push(buf);
            }
        }
    }
    out
}

/// The cards a stored row's vCard text holds, in order. A `.vcf` file is
/// stored one card per row; a server's object is stored as served, which
/// may hold several cards or, from some servers, one card with no
/// `BEGIN:VCARD` line, which is then the whole text.
pub fn cards_of(vcard_text: &str) -> Vec<String> {
    let cards = split_vcards(vcard_text);
    if cards.is_empty() {
        vec![vcard_text.to_string()]
    } else {
        cards
    }
}

/// Pull the `UID` line out of a vCard. RFC 6350 §6.7.6 mandates it,
/// but we tolerate its absence and return `None`: a server's card with
/// none is not stored, and a `.vcf` file's card gets an id made from its
/// name (`schema_raw::synthesized_name_uid`).
pub fn vcard_uid(vcard: &str) -> Option<String> {
    extract_property(vcard, "UID")
}

pub fn vcard_fn(vcard: &str) -> Option<String> {
    extract_property(vcard, "FN")
}

pub fn vcard_rev(vcard: &str) -> Option<String> {
    extract_property(vcard, "REV")
}

/// `CREATED`, which Fastmail writes on every card; not in RFC 6350.
pub fn vcard_created(vcard: &str) -> Option<String> {
    extract_property(vcard, "CREATED")
}

/// A contact group rather than a person: vCard 4's `KIND:group`, or the
/// `X-ADDRESSBOOKSERVER-KIND:GROUP` Apple and Fastmail write in 3.0.
pub fn vcard_is_group(vcard: &str) -> bool {
    ["KIND", "X-ADDRESSBOOKSERVER-KIND"]
        .iter()
        .filter_map(|name| extract_property(vcard, name))
        .any(|kind| kind.eq_ignore_ascii_case("group"))
}

/// A group's members as written: `urn:uuid:<the member's UID>` from
/// Apple and Fastmail, sometimes a `mailto:` in vCard 4.
pub fn vcard_members(vcard: &str) -> Vec<String> {
    ["MEMBER", "X-ADDRESSBOOKSERVER-MEMBER"]
        .iter()
        .flat_map(|name| vcard_all(vcard, name))
        .map(|p| p.value)
        .collect()
}

/// `CATEGORIES`: the groups a card says it is in, as Google's export
/// writes them (`myContacts`, `starred`, and every label the person made).
/// A text list (RFC 6350 §6.7.1): unescaped commas separate, `\,` is a
/// comma in a name, and the property may repeat. In card order, each
/// name once.
pub fn vcard_categories(vcard: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in vcard_all(vcard, "CATEGORIES")
        .iter()
        .flat_map(|p| p.text_list(','))
    {
        let name = name.trim();
        if !name.is_empty() && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Pull the structured `N:` (name) line as `(family, given)`. RFC 6350
/// §6.2.2 orders the semicolon-separated components
/// `Family;Given;Additional;Prefixes;Suffixes`; we keep the first two
/// — "last name" and "first name". Either may be empty; returns `None`
/// only when the vCard has no `N` line at all. Used to synthesize a
/// stable id for UID-less exports (see `schema_raw::synthesized_name_uid`).
pub fn vcard_n_family_given(vcard: &str) -> Option<(String, String)> {
    let n = extract_property(vcard, "N")?;
    let mut parts = n.split(';');
    let family = parts.next().unwrap_or("").trim().to_string();
    let given = parts.next().unwrap_or("").trim().to_string();
    Some((family, given))
}

/// All occurrences of a vCard property, in document order, without the
/// blank ones. vCards can repeat properties (multiple emails, phones,
/// addresses) and render cares about each one individually.
pub fn vcard_all(vcard: &str, name: &str) -> Vec<VcardProp> {
    let props: Vec<content_line::Property> = content_line::unfold(vcard)
        .iter()
        .filter_map(|line| content_line::parse_line(line))
        .collect();
    let ab_label = |group: &str| {
        props
            .iter()
            .find(|p| {
                p.name == "X-ABLABEL"
                    && p.group
                        .as_deref()
                        .is_some_and(|g| g.eq_ignore_ascii_case(group))
            })
            .map(|p| p.text().trim().to_string())
    };
    props
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case(name))
        .filter(|p| !p.value.trim().is_empty())
        .map(|p| VcardProp {
            value: p.value.trim().to_string(),
            params: p.params.clone(),
            ab_label: p.group.as_deref().and_then(ab_label),
        })
        .collect()
}

/// One occurrence of a vCard property, with its parameters preserved
/// so render can render `EMAIL;TYPE=work:p@…` as "work email"
/// rather than just "email".
#[derive(Debug, Clone)]
pub struct VcardProp {
    /// As written, escapes and all; [`VcardProp::text`] reads it.
    pub value: String,
    pub params: Vec<(String, String)>,
    /// The `X-ABLabel` sharing this property's group (`item1.TEL` and
    /// `item1.X-ABLabel`): Apple and Google name a phone or address
    /// that way instead of with a `TYPE`.
    pub ab_label: Option<String>,
}

impl VcardProp {
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// A TEXT value (`FN`, `NOTE`, `TITLE`) with its escapes undone.
    pub fn text(&self) -> String {
        content_line::unescape_text(&self.value)
    }

    /// A structured value (`ORG`, `ADR`) or a list (`CATEGORIES`), cut
    /// where `sep` is not escaped and each part unescaped.
    pub fn text_list(&self, sep: char) -> Vec<String> {
        content_line::split_unescaped(&self.value, sep)
            .into_iter()
            .map(content_line::unescape_text)
            .collect()
    }

    /// What kind of address this is, for a person to read: its
    /// `X-ABLabel`, else every `TYPE` value — Google repeats the
    /// parameter (`TYPE=INTERNET;TYPE=WORK`), Fastmail lists them
    /// (`TYPE=HOME,PREF`). `pref` is a ranking and `internet` is every
    /// email, so neither names anything.
    pub fn label(&self) -> Option<String> {
        if let Some(label) = self.ab_label.as_deref().and_then(apple_label) {
            return Some(label);
        }
        let types: Vec<String> = self
            .params
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("TYPE"))
            .flat_map(|(_, v)| v.split(','))
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty() && t != "pref" && t != "internet")
            .collect();
        (!types.is_empty()).then(|| types.join(", "))
    }
}

/// An `X-ABLabel` as a person reads it: Apple's built-in labels are
/// written `_$!<Mobile>!$_` and read `mobile`; a label someone typed
/// (`Google Voice`) stays as typed. Blank is no label.
fn apple_label(label: &str) -> Option<String> {
    let label = label.trim();
    match label
        .strip_prefix("_$!<")
        .and_then(|l| l.strip_suffix(">!$_"))
    {
        Some(builtin) => Some(builtin.to_ascii_lowercase()),
        None => (!label.is_empty()).then(|| label.to_string()),
    }
}

/// The first non-blank value of a property, as written. The ingest keys
/// cards by some of these (`UID`, and `FN` or `N` where there is no
/// `UID`), so they stay escaped: unescaping one would re-key its card.
fn extract_property(vcard: &str, name: &str) -> Option<String> {
    vcard_all(vcard, name).into_iter().next().map(|p| p.value)
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: &str) -> Multistatus {
        webdav::parse_multistatus(body).unwrap()
    }

    /// `(etag, vcard)` of the response for `href`.
    fn card_at<'m>(ms: &'m Multistatus, href: &str) -> Option<(Option<&'m str>, &'m str)> {
        let r = ms.responses.iter().find(|r| r.href == href)?;
        Some((r.props.etag.as_deref(), r.props.vcard.as_deref()?))
    }

    /// A grouped property (`item1.EMAIL`) is the same property. A matcher
    /// that compares the whole `item1.EMAIL` renders every email-only
    /// card of a real Google export with no fields at all.
    #[test]
    fn grouped_properties_match_by_their_name() {
        let card = "BEGIN:VCARD\nitem1.EMAIL;TYPE=INTERNET:a@x.test\nitem1.X-ABLabel:\nEMAIL;TYPE=WORK:b@x.test\nitem2.TEL:+1-555\nEND:VCARD";
        let emails: Vec<String> = vcard_all(card, "EMAIL")
            .into_iter()
            .map(|p| p.value)
            .collect();
        assert_eq!(emails, vec!["a@x.test", "b@x.test"]);
        assert_eq!(
            vcard_all(card, "EMAIL")[0].params,
            vec![("TYPE".to_string(), "INTERNET".to_string())]
        );
        assert_eq!(extract_property(card, "TEL").as_deref(), Some("+1-555"));
        assert_eq!(
            extract_property(card, "X-ABLabel"),
            None,
            "blank value stays absent"
        );
    }

    /// Apple-shaped principal response (uppercase `D:` prefix).
    const HOME_SET_APPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:response>
    <D:href>/123/principal/</D:href>
    <D:propstat>
      <D:prop>
        <C:addressbook-home-set>
          <D:href>/123/carddavhome/</D:href>
        </C:addressbook-home-set>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#;

    const ADDRESSBOOK_LIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">
  <d:response>
    <d:href>/dav/addressbooks/user/u%40example.com/Default/</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype><d:collection/><card:addressbook/></d:resourcetype>
        <d:displayname>Default</d:displayname>
        <cs:getctag>abc-1</cs:getctag>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/addressbooks/user/u%40example.com/Calendar/</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype><d:collection/></d:resourcetype>
        <d:displayname>Calendar</d:displayname>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;

    const SYNC_COLLECTION: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav">
  <d:response>
    <d:href>/dav/addressbooks/user/u%40example.com/Default/abc.vcf</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"v1"</d:getetag>
        <card:address-data>BEGIN:VCARD&#13;
VERSION:3.0&#13;
UID:abc&#13;
FN:Alice&#13;
END:VCARD&#13;
</card:address-data>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/addressbooks/user/u%40example.com/Default/gone.vcf</d:href>
    <d:status>HTTP/1.1 404 Not Found</d:status>
  </d:response>
  <d:sync-token>http://example.com/sync/4242</d:sync-token>
</d:multistatus>"#;

    #[test]
    fn parses_addressbook_home_set_uppercase_prefix() {
        let ms = parse(HOME_SET_APPLE);
        assert_eq!(ms.responses.len(), 1);
        assert_eq!(
            ms.responses[0].props.addressbook_home_set.as_deref(),
            Some("/123/carddavhome/")
        );
    }

    #[test]
    fn marks_resourcetype_addressbook_only_on_addressbook_collections() {
        let ms = parse(ADDRESSBOOK_LIST);
        assert_eq!(ms.responses.len(), 2);
        let abs: Vec<_> = ms
            .responses
            .iter()
            .filter(|r| r.props.is_addressbook)
            .map(|r| r.href.as_str())
            .collect();
        assert_eq!(abs, vec!["/dav/addressbooks/user/u%40example.com/Default/"]);
        // ctag still captured for the addressbook.
        let addr = ms
            .responses
            .iter()
            .find(|r| r.props.is_addressbook)
            .unwrap();
        assert_eq!(addr.props.ctag.as_deref(), Some("abc-1"));
        assert_eq!(addr.props.display_name.as_deref(), Some("Default"));
    }

    /// The card's CRs arrive as `&#13;` references between text runs.
    /// A reader that trims each run loses the card's line feeds, so no
    /// UID is found and every contact is skipped.
    #[test]
    fn sync_collection_yields_changes_and_deletes_and_token() {
        let ms = parse(SYNC_COLLECTION);
        assert_eq!(
            ms.sync_token.as_deref(),
            Some("http://example.com/sync/4242")
        );
        let (etag, vcard) = card_at(
            &ms,
            "/dav/addressbooks/user/u%40example.com/Default/abc.vcf",
        )
        .unwrap();
        assert_eq!(etag, Some("\"v1\""));
        assert!(vcard.contains("UID:abc"));
        assert_eq!(vcard_uid(vcard).as_deref(), Some("abc"), "{vcard:?}");
        let deleted: Vec<&str> = ms
            .responses
            .iter()
            .filter(|r| r.status == Some(404))
            .map(|r| r.href.as_str())
            .collect();
        assert_eq!(
            deleted,
            vec!["/dav/addressbooks/user/u%40example.com/Default/gone.vcf"]
        );
    }

    /// Each flavor's way of saying what an address is, as seen in real
    /// exports: Google's repeated TYPE and blank or typed `X-ABLabel`,
    /// Fastmail's listed TYPE with `PREF`, Apple's built-in label.
    #[test]
    fn labels_read_every_flavor() {
        let card = "BEGIN:VCARD\r\n\
            EMAIL;TYPE=INTERNET;TYPE=WORK:a@borg.test\r\n\
            item1.EMAIL;TYPE=INTERNET:b@borg.test\r\n\
            item1.X-ABLabel:\r\n\
            item2.TEL:+1-555-0100\r\n\
            item2.X-ABLabel:Subspace relay\r\n\
            EMAIL;PROP-ID=e1;PREF=1;TYPE=HOME,PREF:c@enterprise.test\r\n\
            item3.TEL;type=CELL:+1-555-0101\r\n\
            item3.X-ABLabel:_$!<Mobile>!$_\r\n\
            END:VCARD\r\n";
        let labels = |name| -> Vec<Option<String>> {
            vcard_all(card, name).iter().map(VcardProp::label).collect()
        };
        assert_eq!(
            labels("EMAIL"),
            vec![Some("work".into()), None, Some("home".into())]
        );
        assert_eq!(
            labels("TEL"),
            vec![Some("Subspace relay".into()), Some("mobile".into())]
        );
    }

    #[test]
    fn categories_split_on_unescaped_commas_and_repeat() {
        let card = "BEGIN:VCARD\nCATEGORIES:myContacts,starred,Away Team\\, Delta\n\
                    CATEGORIES:starred,Bridge\nEND:VCARD\n";
        assert_eq!(
            vcard_categories(card),
            vec!["myContacts", "starred", "Away Team, Delta", "Bridge"]
        );
        assert!(vcard_categories("BEGIN:VCARD\nFN:Q\nEND:VCARD\n").is_empty());
    }

    #[test]
    fn groups_and_their_members() {
        let group = "BEGIN:VCARD\nX-ADDRESSBOOKSERVER-KIND:GROUP\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:tng-picard\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:tng-riker\nEND:VCARD\n";
        assert!(vcard_is_group(group));
        assert_eq!(
            vcard_members(group),
            vec!["urn:uuid:tng-picard", "urn:uuid:tng-riker"]
        );
        assert!(vcard_is_group("BEGIN:VCARD\nKIND:group\nEND:VCARD\n"));
        assert!(!vcard_is_group(
            "BEGIN:VCARD\nX-ADDRESSBOOKSERVER-KIND:INDIVIDUAL\nEND:VCARD\n"
        ));
    }

    /// Fastmail's listing, verified against a live account: unprefixed
    /// `DAV:`, every value in CDATA, a 404 propstat after the 200 one.
    const ADDRESSBOOK_LIST_FASTMAIL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<multistatus xmlns="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">
  <response>
    <href>/dav/addressbooks/user/picard@enterprise.test/Default/</href>
    <propstat>
      <prop>
        <resourcetype>
          <collection/>
          <card:addressbook/>
        </resourcetype>
        <displayname><![CDATA[Personal]]></displayname>
        <cs:getctag>1780602923-240</cs:getctag>
      </prop>
      <status>HTTP/1.1 200 OK</status>
    </propstat>
    <propstat>
      <prop>
        <card:addressbook-description/>
      </prop>
      <status>HTTP/1.1 404 Not Found</status>
    </propstat>
  </response>
</multistatus>"#;

    /// Fastmail's `sync-collection` reply: the vCard arrives in CDATA
    /// with CRLF line ends.
    const SYNC_COLLECTION_FASTMAIL: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>
<multistatus xmlns=\"DAV:\" xmlns:card=\"urn:ietf:params:xml:ns:carddav\">
  <response>
    <href>/dav/addressbooks/user/picard@enterprise.test/Default/riker.vcf</href>
    <propstat>
      <prop>
        <getetag>\"35513e3f\"</getetag>
        <card:address-data><![CDATA[BEGIN:VCARD\r\nVERSION:3.0\r\nUID:riker-1\r\nFN:William Riker\r\nEND:VCARD\r\n]]></card:address-data>
      </prop>
      <status>HTTP/1.1 200 OK</status>
    </propstat>
  </response>
  <sync-token>data:,1780602923-240</sync-token>
</multistatus>";

    /// Fastmail wraps every value in CDATA. A reader that does not take
    /// CDATA as text gives the addressbook no name (so an `addressbooks`
    /// filter matches nothing) and drops every vCard as having no data.
    #[test]
    fn reads_fastmail_cdata_values() {
        let ms = parse(ADDRESSBOOK_LIST_FASTMAIL);
        let book = &ms.responses[0].props;
        assert!(book.is_addressbook);
        assert_eq!(book.display_name.as_deref(), Some("Personal"));
        assert_eq!(book.ctag.as_deref(), Some("1780602923-240"));

        let ms = parse(SYNC_COLLECTION_FASTMAIL);
        assert_eq!(ms.sync_token.as_deref(), Some("data:,1780602923-240"));
        let (etag, vcard) = card_at(
            &ms,
            "/dav/addressbooks/user/picard@enterprise.test/Default/riker.vcf",
        )
        .expect("the CDATA vCard is kept");
        assert_eq!(etag, Some("\"35513e3f\""));
        assert_eq!(
            vcard,
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:riker-1\r\nFN:William Riker\r\nEND:VCARD\r\n"
        );
        assert_eq!(vcard_uid(vcard).as_deref(), Some("riker-1"));
        assert_eq!(vcard_fn(vcard).as_deref(), Some("William Riker"));
    }

    #[test]
    fn vcard_uid_extracts_with_and_without_params() {
        let v = "BEGIN:VCARD\nVERSION:4.0\nUID:abc-123\nFN:Pat\nEND:VCARD\n";
        assert_eq!(vcard_uid(v).as_deref(), Some("abc-123"));
        let v2 = "BEGIN:VCARD\nVERSION:4.0\nUID;VALUE=text:urn:uuid:abc-123\nEND:VCARD\n";
        assert_eq!(vcard_uid(v2).as_deref(), Some("urn:uuid:abc-123"));
    }

    #[test]
    fn vcard_uid_handles_line_folding() {
        // RFC 6350 §3.2: continuation lines start with a single
        // space; the leading space is dropped on join.
        let v = "BEGIN:VCARD\nUID:abc-12\n 3\nEND:VCARD\n";
        assert_eq!(vcard_uid(v).as_deref(), Some("abc-123"));
    }

    #[test]
    fn body_sync_collection_emits_empty_token_element_for_first_run() {
        let body = body_sync_collection("");
        assert!(body.contains("<sync-token/>"));
        let body = body_sync_collection("http://example.com/sync/42");
        assert!(body.contains("<sync-token>http://example.com/sync/42</sync-token>"));
    }
}
