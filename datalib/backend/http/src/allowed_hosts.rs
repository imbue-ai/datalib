//! The names the server answers to. A page can point a DNS name it owns at
//! 127.0.0.1, and the browser then treats it as the same origin as this
//! server: it may read whatever the server answers without the token (the
//! agent guides, the DACTAL page, `index.html`, every refusal's text). Its
//! requests carry that name in `Host`, which a page cannot set, so the server
//! answers only to a loopback name, one of Imbue Studio's, or one an operator
//! lists in [`ALLOWED_HOSTS_ENV`], and refuses the rest before any route.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

/// Env naming the hosts the server answers to besides the loopback names:
/// what a reverse proxy forwards as `Host`, or the name a machine on the
/// network reaches the docker image by. Space- or comma-separated; each is a
/// DNS name, `*.` and a DNS name for every name under it, an IPv4 address,
/// or an IPv6 address in brackets. No port: every port of a name is allowed.
pub const ALLOWED_HOSTS_ENV: &str = "DATALIB_ALLOWED_HOSTS";

/// The names Imbue Studio serves the app under. Imbue holds both domains'
/// DNS, so no stranger's page can point one of them at this machine.
const IMBUE_STUDIO_HOSTS: [&str; 2] = ["*.personal-imbue.com", "studio.imbue.com"];

/// The hosts an operator added. Cheap to clone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllowedHosts(Arc<[String]>);

impl AllowedHosts {
    pub fn parse(list: &str) -> Result<Self, String> {
        let names: Vec<String> = list
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        if let Some(bad) = names.iter().find(|n| !is_allowable(n)) {
            return Err(format!(
                "{bad:?} is not a host name: name one as `example.lan`, `*.example.lan`, \
                 `192.168.1.5` or `[fd00::5]`, with no scheme and no port"
            ));
        }
        Ok(Self(names.into()))
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let raw = std::env::var(ALLOWED_HOSTS_ENV).unwrap_or_default();
        Self::parse(&raw).map_err(|e| anyhow::anyhow!("{ALLOWED_HOSTS_ENV}: {e}"))
    }

    pub fn names(&self) -> &[String] {
        &self.0
    }

    fn admits(&self, host: &str) -> bool {
        is_loopback(host)
            || IMBUE_STUDIO_HOSTS.iter().any(|name| names(name, host))
            || self.0.iter().any(|name| names(name, host))
    }
}

/// `name` is `host`, or is `*.` and a name `host` is under.
fn names(name: &str, host: &str) -> bool {
    match name.strip_prefix("*.") {
        Some(parent) => host
            .strip_suffix(parent)
            .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
        None => name == host,
    }
}

/// `localhost` and every name under it (RFC 6761: no resolver hands out
/// another address for one), and the loopback addresses.
fn is_loopback(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6.parse::<Ipv6Addr>().is_ok_and(|a| a.is_loopback()),
        None => host.parse::<Ipv4Addr>().is_ok_and(|a| a.is_loopback()),
    }
}

fn is_allowable(name: &str) -> bool {
    if let Some(v6) = name.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return v6.parse::<Ipv6Addr>().is_ok();
    }
    let dns = name.strip_prefix("*.").unwrap_or(name);
    let label = |l: &str| {
        !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    dns.split('.').all(label)
}

/// What a request names as its host, lowercased and without the port:
/// `Host`, or the authority of an HTTP/2 request, which carries no `Host`.
/// `Ok(None)` when it names none; `Err` with what it sent when that is not
/// a host and an optional port.
fn named_host(headers: &HeaderMap, uri: &Uri) -> Result<Option<String>, String> {
    let authority = match headers.get(header::HOST) {
        Some(v) => v
            .to_str()
            .map_err(|_| "a Host header that is not ASCII".to_string())?,
        None => match uri.authority() {
            Some(a) => a.as_str(),
            None => return Ok(None),
        },
    };
    let malformed = || format!("Host {authority:?}");
    let (host, host_ok, port) = match authority.strip_prefix('[') {
        Some(rest) => {
            let (v6, after) = rest.split_once(']').ok_or_else(malformed)?;
            let port = match after {
                "" => Some(""),
                _ => after.strip_prefix(':'),
            };
            (format!("[{v6}]"), v6.parse::<Ipv6Addr>().is_ok(), port)
        }
        None => {
            let (host, port) = authority.rsplit_once(':').unwrap_or((authority, ""));
            let ok = !host.is_empty() && !host.contains([':', '@']);
            (host.to_string(), ok, Some(port))
        }
    };
    let port_ok = port.is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()));
    if !host_ok || !port_ok {
        return Err(malformed());
    }
    Ok(Some(host.to_ascii_lowercase()))
}

/// Why a request is refused, or `None` to answer it. A request that names
/// no host is answered: a browser always sends `Host`, and a page cannot
/// take it off, so such a request is not a page's.
fn refusal(headers: &HeaderMap, uri: &Uri, allowed: &AllowedHosts) -> Option<String> {
    match named_host(headers, uri) {
        Ok(None) => None,
        Ok(Some(host)) if allowed.admits(&host) => None,
        Ok(Some(host)) => Some(format!(
            "this server answers only to localhost, a name under .localhost, 127.0.0.1, \
             [::1], Imbue Studio's names, and the names in {ALLOWED_HOSTS_ENV}; this request \
             was sent to {host:?}. \
             To reach it by that name, start the server with {ALLOWED_HOSTS_ENV}={host}"
        )),
        Err(sent) => Some(format!(
            "this server answers only to a request whose Host is a host name and an \
             optional port; this request sent {sent}"
        )),
    }
}

/// Outside every route, the token check included, so a page reached
/// through another name reads nothing but this refusal.
pub async fn only_allowed_hosts(
    State(allowed): State<AllowedHosts>,
    req: Request<Body>,
    next: Next,
) -> Response {
    match refusal(req.headers(), req.uri(), &allowed) {
        None => next.run(req).await,
        Some(why) => (
            StatusCode::MISDIRECTED_REQUEST,
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            format!("misdirected: {why}\n"),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn sent_to(host: &str, allowed: &AllowedHosts) -> Option<String> {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        refusal(&headers, &Uri::from_static("/"), allowed)
    }

    #[test]
    fn loopback_names_on_any_port_are_answered() {
        let none = AllowedHosts::default();
        for host in [
            "localhost",
            "localhost:8731",
            "LOCALHOST:1",
            "datalib.localhost:5173",
            "a.b.localhost",
            "127.0.0.1",
            "127.0.0.1:61234",
            "127.0.0.2:80",
            "[::1]",
            "[::1]:8731",
        ] {
            assert_eq!(sent_to(host, &none), None, "{host}");
        }
    }

    /// Imbue Studio serves the app under its own names, and a launcher
    /// that did not list them got a 421 for every request.
    #[test]
    fn imbue_studios_names_are_answered_with_nothing_set() {
        let none = AllowedHosts::default();
        for host in [
            "thad.personal-imbue.com",
            "a.b.personal-imbue.com:443",
            "studio.imbue.com",
            "STUDIO.IMBUE.COM:443",
        ] {
            assert_eq!(sent_to(host, &none), None, "{host}");
        }
        for host in [
            "personal-imbue.com",
            "xpersonal-imbue.com",
            "personal-imbue.com.evil.example",
            "imbue.com",
            "other.imbue.com",
            "studio.imbue.com.evil.example",
        ] {
            assert!(sent_to(host, &none).is_some(), "{host} was answered");
        }
    }

    #[test]
    fn any_other_name_is_refused_and_named() {
        let none = AllowedHosts::default();
        for (host, name) in [
            ("evil.example", "evil.example"),
            ("Evil.Example:8731", "evil.example"),
            ("localhost.evil.example", "localhost.evil.example"),
            ("evillocalhost", "evillocalhost"),
            ("192.168.1.5:8731", "192.168.1.5"),
            ("0.0.0.0:8731", "0.0.0.0"),
            ("[fd00::5]:8731", "[fd00::5]"),
            ("[::2]", "[::2]"),
        ] {
            let why = sent_to(host, &none).unwrap_or_else(|| panic!("{host} was answered"));
            assert!(
                why.contains(&format!("{ALLOWED_HOSTS_ENV}={name}")),
                "{why}"
            );
        }
    }

    #[test]
    fn a_host_that_is_not_a_name_and_a_port_is_refused() {
        let none = AllowedHosts::default();
        for host in [
            "",
            ":8731",
            "localhost:80x",
            "user@localhost",
            "localhost:1:2",
            "[::1",
            "[::1]x",
        ] {
            assert!(sent_to(host, &none).is_some(), "{host:?} was answered");
        }
    }

    #[test]
    fn a_request_naming_no_host_is_answered_and_an_authority_counts_as_one() {
        let none = AllowedHosts::default();
        assert_eq!(
            refusal(&HeaderMap::new(), &Uri::from_static("/"), &none),
            None
        );
        let h2 = Uri::from_static("http://evil.example:8731/api/health");
        assert!(refusal(&HeaderMap::new(), &h2, &none).is_some());
        let h2 = Uri::from_static("http://localhost:8731/api/health");
        assert_eq!(refusal(&HeaderMap::new(), &h2, &none), None);
    }

    #[test]
    fn an_operator_adds_names_and_names_under_a_wildcard() {
        let allowed =
            AllowedHosts::parse("datalib.lan, *.proxy.example 192.168.1.5 [FD00::5]").unwrap();
        for host in [
            "datalib.lan:8731",
            "DATALIB.LAN",
            "a.proxy.example",
            "a.b.proxy.example:443",
            "192.168.1.5:8731",
            "[fd00::5]:8731",
        ] {
            assert_eq!(sent_to(host, &allowed), None, "{host}");
        }
        for host in [
            "proxy.example",
            "xproxy.example",
            "datalib.lan.evil.example",
            "192.168.1.6",
        ] {
            assert!(sent_to(host, &allowed).is_some(), "{host} was answered");
        }
    }

    #[test]
    fn the_list_takes_host_names_and_nothing_else() {
        assert_eq!(AllowedHosts::parse("").unwrap(), AllowedHosts::default());
        assert_eq!(AllowedHosts::parse(" , ").unwrap(), AllowedHosts::default());
        for bad in [
            "*",
            "*.",
            "http://datalib.lan",
            "datalib.lan:8731",
            "datalib.lan/",
            "a..b",
            "[not-v6]",
            "fd00::5",
            "*.*.lan",
        ] {
            assert!(AllowedHosts::parse(bad).is_err(), "{bad:?} was taken");
        }
    }
}
