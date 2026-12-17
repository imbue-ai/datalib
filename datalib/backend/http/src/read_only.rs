//! `DATALIB_READ_ONLY=1`: a library served to people who may only read it,
//! such as a demo on the web (`docs/dev/plans/read_only_library.md`). The
//! server answers only the routes [`READS`] lists, and the gateway starts
//! only an applet that says it answers nothing but its own reads.

use axum::extract::{MatchedPath, Request};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReadOnly {
    #[default]
    Off,
    On,
}

impl ReadOnly {
    pub fn from_env() -> anyhow::Result<Self> {
        match datalib_env::read_only().map_err(anyhow::Error::msg)? {
            true => Ok(Self::On),
            false => Ok(Self::Off),
        }
    }

    pub fn is_on(self) -> bool {
        self == Self::On
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Get,
    Post,
}

impl Verb {
    fn of(method: &Method) -> Option<Self> {
        match *method {
            Method::GET | Method::HEAD => Some(Self::Get),
            Method::POST => Some(Self::Post),
            _ => None,
        }
    }
}

/// Every route of the server's own a read-only library answers, as its
/// router spells it. A route not here is refused, so one added later stays
/// refused until someone decides it only reads.
const READS: &[(Verb, &str)] = &[
    (Verb::Get, "/api/health"),
    (Verb::Get, "/api/config"),
    (Verb::Get, "/api/frontend"),
    (Verb::Get, "/api/packages"),
    (Verb::Get, "/api/dag"),
    (Verb::Get, "/api/manage/rows"),
    (Verb::Get, "/api/manage/groups/{id}/dashboard"),
    (Verb::Get, "/api/lib/{name}"),
    (Verb::Get, "/api/sync/sources"),
    (Verb::Get, "/api/sync/stream"),
    (Verb::Get, "/api/pipeline/storage"),
    (Verb::Get, "/api/pipeline/disk"),
    (Verb::Get, "/api/pipeline/history"),
    (Verb::Get, "/api/requests"),
    (Verb::Get, "/api/requests/{id}"),
    (Verb::Get, "/api/runs"),
    (Verb::Get, "/api/runs/{run}/steps"),
    (Verb::Get, "/api/runs/{run}/invocations"),
    (Verb::Get, "/api/runs/{run}/log"),
    (Verb::Get, "/api/processes"),
    (Verb::Get, "/api/log"),
    (Verb::Get, "/api/log/{seq}"),
    (Verb::Get, "/api/log/keys"),
    (Verb::Get, "/api/log/values"),
    (Verb::Get, "/api/ui/state/{name}"),
    (Verb::Get, "/api/remote_media/allow"),
    (Verb::Get, "/api/map_tiles"),
    (Verb::Get, "/api/map_tiles/{z}/{x}/{y}"),
    (Verb::Get, "/modules/{hash}"),
    (Verb::Get, "/agent/cards.md"),
    (Verb::Get, "/agent/config.md"),
    (Verb::Get, "/agent.md"),
    (Verb::Get, "/data/{group}/{function}/{kind}/{*rest}"),
    // A question too long for a query string.
    (Verb::Post, "/api/entities"),
    (Verb::Post, "/api/data/held"),
    (Verb::Post, "/api/remote_media/check"),
    // These walk the data root and append its size to
    // `system/disk_stats.sqlite` before answering as their GET does,
    // which changes nothing a visitor reads.
    (Verb::Post, "/api/manage/rows/refresh"),
    (Verb::Post, "/api/pipeline/storage/refresh"),
    // Each applet refuses what it does not list as a read, and the gateway
    // starts none that has not said so (`applets.rs`).
    (Verb::Get, "/applet/{id}"),
    (Verb::Get, "/applet/{id}/"),
    (Verb::Get, "/applet/{id}/{*rest}"),
    (Verb::Post, "/applet/{id}"),
    (Verb::Post, "/applet/{id}/"),
    (Verb::Post, "/applet/{id}/{*rest}"),
];

fn is_read(method: &Method, route: &str) -> bool {
    Verb::of(method).is_some_and(|verb| READS.contains(&(verb, route)))
}

/// Refuses every request whose route and method [`READS`] does not list.
/// A `route_layer`, so the route is the one the router matched.
pub async fn only_reads(matched: Option<MatchedPath>, request: Request, next: Next) -> Response {
    let route = matched.as_ref().map(MatchedPath::as_str).unwrap_or("");
    if is_read(request.method(), route) {
        return next.run(request).await;
    }
    (
        StatusCode::FORBIDDEN,
        format!(
            "this library is served read-only, and {} {route} is not one of its reads",
            request.method()
        ),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_is_a_read_only_by_the_method_listed() {
        assert!(is_read(&Method::GET, "/api/config"));
        assert!(is_read(&Method::HEAD, "/api/config"));
        assert!(!is_read(&Method::PUT, "/api/config"));
        assert!(is_read(&Method::GET, "/api/requests"));
        assert!(!is_read(&Method::POST, "/api/requests"));
        assert!(!is_read(&Method::DELETE, "/applet/{id}/{*rest}"));
        assert!(!is_read(&Method::GET, "/api/no/such/route"));
    }
}
