//! Fetching one remote image or media file a person let load, from a
//! URL somebody else wrote: an email's sender, a page's author. The URL
//! is http or https with a host; every address its host resolves to must
//! be public, and the request is pinned to those addresses, so a
//! loopback, LAN or link-local service is never reached; each redirect
//! is judged again; only an image, video or audio answer of at most the
//! caller's size is kept. No cookie, no referrer. A caller that keeps
//! what it fetched can ask whether its copy is still current
//! ([`fetch_revalidating`]).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::header;
use url::{Host, Url};

/// Larger than any image an email or a chat embeds; a body past this
/// is not media but a mistake or an attack on the fetcher's memory.
pub const MAX_BYTES: usize = 50 << 20;
pub const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);

/// The default is the one every download runs under. `allow_private`
/// lets a fetch reach loopback and private addresses, for a test whose
/// stand-in remote host is on this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct RemotePolicy {
    pub allow_private: bool,
}

/// Why a fetch did not produce media.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    NotHttp(String),
    NoHost,
    PrivateAddress(IpAddr),
    Unresolvable(String),
    TooManyRedirects,
    UpstreamStatus(u16),
    NotMedia(String),
    TooLarge,
    Transport(String),
}

impl Refusal {
    /// What the log keeps: never the URL, whose path and query can be a
    /// sender's tracking token.
    pub fn logged(&self) -> String {
        match self {
            Refusal::NotHttp(_) => "not an http(s) URL".to_string(),
            other => other.to_string(),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NotHttp(u) => write!(f, "not an http(s) URL: {u}"),
            Refusal::NoHost => write!(f, "the URL names no host"),
            Refusal::PrivateAddress(ip) => {
                write!(f, "refused: the host resolves to a private address ({ip})")
            }
            Refusal::Unresolvable(h) => write!(f, "could not resolve {h}"),
            Refusal::TooManyRedirects => write!(f, "more than {MAX_REDIRECTS} redirects"),
            Refusal::UpstreamStatus(s) => write!(f, "the remote host answered {s}"),
            Refusal::NotMedia(ct) => write!(f, "not an image or media file: {ct}"),
            Refusal::TooLarge => write!(f, "larger than its size limit"),
            Refusal::Transport(e) => write!(f, "fetch failed: {e}"),
        }
    }
}

pub struct Fetched {
    /// `type/subtype` only, lowercased; the parameters upstream sent
    /// are not forwarded.
    pub content_type: String,
    pub body: Vec<u8>,
}

/// What a kept copy was served with, sent back as `If-None-Match` and
/// `If-Modified-Since` so that upstream can answer 304 instead of the
/// bytes again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// The headers RFC 9111 has a cache decide by, as upstream wrote them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheHeaders {
    pub cache_control: Option<String>,
    pub expires: Option<String>,
    pub date: Option<String>,
    pub age: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

impl CacheHeaders {
    fn of(headers: &header::HeaderMap) -> Self {
        let text = |name: header::HeaderName| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        CacheHeaders {
            cache_control: text(header::CACHE_CONTROL),
            expires: text(header::EXPIRES),
            date: text(header::DATE),
            age: text(header::AGE),
            etag: text(header::ETAG),
            last_modified: text(header::LAST_MODIFIED),
        }
    }
}

/// Upstream's answer to a fetch that sent [`Validators`].
pub enum Revalidated {
    /// New bytes.
    Changed(Fetched, CacheHeaders),
    /// 304: the kept copy is current, for as long as these headers say.
    Unchanged(CacheHeaders),
}

/// An address a fetch may reach: routable on the public
/// internet. Everything the machine or its LAN answers on is refused —
/// loopback, RFC 1918 and the carrier-grade range, link-local (which is
/// where cloud metadata services live) and every other special-purpose
/// block. A v6 address is accepted only in global unicast, and one that
/// carries a v4 address is judged as that v4.
pub fn is_public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        // 100.64.0.0/10, carrier-grade NAT: a LAN as far as this is concerned.
        || (a == 100 && (64..=127).contains(&b))
        // 192.0.0.0/24 protocol assignments, 192.88.99.0/24 the 6to4 relay.
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 88 && c == 99)
        // 198.18.0.0/15 benchmarking.
        || (a == 198 && (b & 0xfe) == 18)
        // 0.0.0.0/8 "this network", and 240.0.0.0/4 reserved.
        || a == 0
        || a >= 240)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let v4 = |hi: u16, lo: u16| Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo));
    match ip.segments() {
        // ::ffff:a.b.c.d mapped, ::a.b.c.d compatible (which also holds
        // :: and ::1, refused as 0.0.0.0/8).
        [0, 0, 0, 0, 0, 0xffff | 0, hi, lo] => is_public_v4(v4(hi, lo)),
        // 64:ff9b::/96, NAT64: the gateway connects to the v4 inside.
        [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => is_public_v4(v4(hi, lo)),
        // 2002::/16, 6to4: the v4 is the next 32 bits.
        [0x2002, hi, lo, ..] => is_public_v4(v4(hi, lo)),
        // 2001::/32, Teredo: the server's v4, then the client's inverted.
        [0x2001, 0, s_hi, s_lo, _, _, c_hi, c_lo] => {
            is_public_v4(v4(s_hi, s_lo)) && is_public_v4(v4(!c_hi, !c_lo))
        }
        [first, second, ..] => {
            // 2000::/3, global unicast, is the only v6 block accepted.
            let global_unicast = (first & 0xe000) == 0x2000;
            // 2001::/23 protocol assignments, 2001:db8::/32 and
            // 3fff::/20 documentation.
            let special = (first == 0x2001 && second < 0x0200)
                || (first == 0x2001 && second == 0x0db8)
                || (first == 0x3fff && second < 0x1000);
            global_unicast && !special
        }
    }
}

/// The URL as something a fetch will reach: http or https, with a
/// host. Nothing about the address is decided here; that needs a
/// lookup.
pub fn target(raw: &str) -> Result<Url, Refusal> {
    let url = Url::parse(raw).map_err(|_| Refusal::NotHttp(raw.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Refusal::NotHttp(raw.to_string()));
    }
    if url.host().is_none() {
        return Err(Refusal::NoHost);
    }
    Ok(url)
}

pub fn media_type(content_type: &str) -> Result<String, Refusal> {
    match mime_essence(content_type) {
        Some(mime)
            if mime.starts_with("image/")
                || mime.starts_with("video/")
                || mime.starts_with("audio/") =>
        {
            Ok(mime)
        }
        _ => Err(Refusal::NotMedia(content_type.to_string())),
    }
}

/// Every address the host resolves to, each checked against the policy.
/// A name answering with one public and one private address is refused
/// as a whole: the request is then pinned to exactly these addresses,
/// so a second lookup at connect time cannot answer differently.
async fn resolve(url: &Url, policy: &RemotePolicy) -> Result<Vec<SocketAddr>, Refusal> {
    let port = url.port_or_known_default().unwrap_or(80);
    let addrs: Vec<SocketAddr> = match url.host().ok_or(Refusal::NoHost)? {
        Host::Ipv4(ip) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
        Host::Ipv6(ip) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
        Host::Domain(name) => tokio::net::lookup_host((name, port))
            .await
            .map_err(|e| Refusal::Unresolvable(format!("{name}: {e}")))?
            .collect(),
    };
    if addrs.is_empty() {
        return Err(Refusal::Unresolvable(
            url.host_str().unwrap_or("").to_string(),
        ));
    }
    if !policy.allow_private {
        if let Some(bad) = addrs.iter().find(|a| !is_public_address(a.ip())) {
            return Err(Refusal::PrivateAddress(bad.ip()));
        }
    }
    Ok(addrs)
}

/// `raw`'s bytes, if it is media on a public address, at most
/// `max_bytes` long, after at most [`MAX_REDIRECTS`] redirects each
/// judged again.
pub async fn fetch(raw: &str, policy: &RemotePolicy, max_bytes: usize) -> Result<Fetched, Refusal> {
    match fetch_revalidating(raw, policy, max_bytes, &Validators::default()).await? {
        Revalidated::Changed(fetched, _) => Ok(fetched),
        // Nothing was sent to be matched, so this answer is upstream's mistake.
        Revalidated::Unchanged(_) => Err(Refusal::UpstreamStatus(304)),
    }
}

/// [`fetch`], sending `held` to be matched, and handing back the headers a
/// cache decides by.
pub async fn fetch_revalidating(
    raw: &str,
    policy: &RemotePolicy,
    max_bytes: usize,
    held: &Validators,
) -> Result<Revalidated, Refusal> {
    let mut url = target(raw)?;
    for _ in 0..=MAX_REDIRECTS {
        let addrs = resolve(&url, policy).await?;
        let host = url.host_str().ok_or(Refusal::NoHost)?.to_string();
        // One client per hop, because a redirect to another host has to
        // be resolved and judged again before anything connects to it.
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(datalib_fetch::tls_config())
            .resolve_to_addrs(&host, &addrs)
            // A proxy would look the host up again itself, and the
            // addresses judged above would no longer be the ones reached.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .referer(false)
            .user_agent(concat!("datalib/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| Refusal::Transport(e.to_string()))?;
        let mut request = client.get(url.clone());
        // A validator upstream wrote that is not a legal header value is
        // not sent; the fetch then brings the bytes again.
        for (name, value) in [
            (header::IF_NONE_MATCH, &held.etag),
            (header::IF_MODIFIED_SINCE, &held.last_modified),
        ] {
            if let Some(v) = value
                .as_deref()
                .and_then(|v| header::HeaderValue::from_str(v).ok())
            {
                request = request.header(name, v);
            }
        }
        let mut resp = request
            .send()
            .await
            .map_err(|e| Refusal::Transport(e.without_url().to_string()))?;
        let status = resp.status();
        // The host alone: the rest of an image's URL can be a sender's
        // tracking token.
        tracing::info!(
            target: datalib_log_filter::OUTBOUND_TARGET,
            host = %host,
            status = status.as_u16(),
            "outbound: a remote image from {host}, {}",
            status.as_u16()
        );
        if status == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(Revalidated::Unchanged(CacheHeaders::of(resp.headers())));
        }
        if status.is_redirection() {
            let next = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or(Refusal::UpstreamStatus(status.as_u16()))?;
            url = url
                .join(next)
                .map_err(|_| Refusal::NotHttp(next.to_string()))?;
            url = target(url.as_str())?;
            continue;
        }
        if !status.is_success() {
            return Err(Refusal::UpstreamStatus(status.as_u16()));
        }
        let cache = CacheHeaders::of(resp.headers());
        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let content_type = media_type(&content_type)?;
        if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
            return Err(Refusal::TooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| Refusal::Transport(e.without_url().to_string()))?
        {
            if body.len() + chunk.len() > max_bytes {
                return Err(Refusal::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(Revalidated::Changed(Fetched { content_type, body }, cache));
    }
    Err(Refusal::TooManyRedirects)
}

/// The host as an allow row names it — the same spelling the page's
/// `URL.host` gives: the port only when it is written and not the
/// scheme's own.
pub fn host_key(url: &Url) -> String {
    match (url.host_str(), url.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        (None, _) => String::new(),
    }
}

/// The `type/subtype` of a `Content-Type`, lowercased, or `None` where it
/// is not one media type: a comma list, a bare word, nothing.
pub fn mime_essence(content_type: &str) -> Option<String> {
    let essence = content_type.split(';').next()?.trim().to_ascii_lowercase();
    let (kind, sub) = essence.split_once('/')?;
    (is_token(kind) && is_token(sub)).then_some(essence)
}

/// An HTTP token (RFC 9110 §5.6.2).
pub fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_key_carries_only_a_written_non_default_port() {
        let key = |u: &str| host_key(&Url::parse(u).unwrap());
        assert_eq!(key("https://cdn.example/a.png"), "cdn.example");
        assert_eq!(key("https://cdn.example:443/a.png"), "cdn.example");
        assert_eq!(key("http://cdn.example:8080/a.png"), "cdn.example:8080");
        assert_eq!(key("https://CDN.Example/a.png"), "cdn.example");
    }

    /// Chromium and Firefox render `image/png, text/html` as a page; it
    /// is not one media type, so it is not fetched.
    #[test]
    fn only_one_media_type_is_media() {
        assert_eq!(media_type("image/PNG; q=1").unwrap(), "image/png");
        for declared in [
            "image/png, text/html",
            "image/png,text/html",
            "text/html",
            "",
        ] {
            assert!(media_type(declared).is_err(), "{declared:?}");
        }
    }

    #[test]
    fn addresses_the_machine_or_its_lan_answer_on_are_not_public() {
        for ip in [
            "127.0.0.1",
            "127.8.8.8",
            "0.0.0.0",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "2001:db8::1",
        ] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(!is_public_address(ip), "{ip} should be refused");
        }
        for ip in [
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(is_public_address(ip), "{ip} should be allowed");
        }
    }

    /// An address can carry another: NAT64, 6to4, Teredo and the
    /// v4-compatible form all reach the v4 inside, so a name answering
    /// with one of them reached the LAN past the v6 ranges the check
    /// listed. Only global unicast is accepted now, and the v4 inside
    /// is judged on its own.
    #[test]
    fn an_address_that_carries_a_private_one_is_not_public() {
        for ip in [
            "64:ff9b::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::a00:1",
            "2002:7f00:1::1",
            "2002:c0a8:101::1",
            "::127.0.0.1",
            "::10.0.0.1",
            "::ffff:0:10.0.0.1",
            // Teredo: server 65.54.227.120, client 192.168.1.1 inverted.
            "2001:0:4136:e378:8000:63bf:3f57:fefe",
            // Teredo: server 10.0.0.1.
            "2001:0:a00:1::1",
            "fec0::1",
            "2001:2::1",
            "2001:10::1",
            "3fff::1",
            "100::1",
            "5f00::1",
            "198.18.0.1",
            "198.19.255.255",
            "192.0.0.8",
            "192.88.99.1",
        ] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(!is_public_address(ip), "{ip} should be refused");
        }
        for ip in [
            "64:ff9b::808:808",
            "2002:808:808::1",
            // Teredo: server 65.54.227.120, client 8.8.8.8 inverted.
            "2001:0:4136:e378:8000:63bf:f7f7:f7f7",
            "2a00:1450:4001::1",
            "198.20.0.1",
        ] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(is_public_address(ip), "{ip} should be allowed");
        }
    }

    #[test]
    fn only_http_urls_with_a_host_are_targets() {
        assert!(target("https://example.com/a.png").is_ok());
        assert!(target("http://example.com:8080/a.png").is_ok());
        assert_eq!(
            target("ftp://example.com/a.png"),
            Err(Refusal::NotHttp("ftp://example.com/a.png".into()))
        );
        assert_eq!(
            target("data:image/png;base64,AAAA"),
            Err(Refusal::NotHttp("data:image/png;base64,AAAA".into()))
        );
        assert_eq!(
            target("file:///etc/passwd"),
            Err(Refusal::NotHttp("file:///etc/passwd".into()))
        );
        assert_eq!(
            target("blobs/x.png"),
            Err(Refusal::NotHttp("blobs/x.png".into()))
        );
    }

    #[test]
    fn media_types_are_image_video_or_audio_without_parameters() {
        assert_eq!(media_type("image/png").unwrap(), "image/png");
        assert_eq!(
            media_type("IMAGE/JPEG; charset=binary").unwrap(),
            "image/jpeg"
        );
        assert_eq!(media_type("video/mp4").unwrap(), "video/mp4");
        assert_eq!(media_type("audio/ogg").unwrap(), "audio/ogg");
        assert_eq!(
            media_type("text/html; charset=utf-8"),
            Err(Refusal::NotMedia("text/html; charset=utf-8".into()))
        );
        assert_eq!(
            media_type("application/octet-stream"),
            Err(Refusal::NotMedia("application/octet-stream".into()))
        );
        assert_eq!(media_type(""), Err(Refusal::NotMedia(String::new())));
    }

    #[tokio::test]
    async fn a_loopback_target_is_refused_before_anything_connects() {
        // Port 1 answers nothing; a refusal that came from connecting
        // would be a Transport error, not this.
        let err = fetch(
            "http://127.0.0.1:1/a.png",
            &RemotePolicy::default(),
            MAX_BYTES,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(err, Refusal::PrivateAddress("127.0.0.1".parse().unwrap()));
    }
}
