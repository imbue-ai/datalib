//! What an applet requires of a request before answering it: the secret
//! the gateway left for it.
//!
//! The applet listens on a unix socket in a directory only its user can
//! enter, but any process of that user can still connect. The gateway
//! keeps its own routes behind the API token; without this gate the
//! applet would be a second, open door to the same data. The variable's
//! and the header's names are `datalib_env`'s, shared with the gateway.
//!
//! In a library served read-only (`DATALIB_READ_ONLY=1`, which the gateway
//! hands each applet) the gate also refuses every route the applet does not
//! list as a read, and the applet's ready line says so (`print_ready`).

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{header, Method, Response, StatusCode};
use axum::middleware::Next;
use std::path::Path;
use std::sync::Arc;

pub const ENV_SECRET_FILE: &str = datalib_env::DATALIB_APPLET_SECRET_FILE;
pub const SECRET_HEADER: &str = datalib_env::APPLET_SECRET_HEADER;
pub const REFUSAL: &str = r#"{"error":"this socket answers only to the Datalib gateway"}"#;

use crate::route_list::Verb;

/// The routes an applet answers in a read-only library: each by its method
/// and its path as the applet's router spells it.
pub(crate) type Reads = Vec<(Verb, &'static str)>;

pub struct Gate {
    secret: String,
    /// Set in a read-only library: everything else is refused.
    reads: Option<Reads>,
}

impl Gate {
    /// `reads` is what the applet answers if the library is served
    /// read-only, and is ignored otherwise.
    pub(crate) fn from_env(reads: Reads) -> Result<Self> {
        let read_only = datalib_env::read_only().map_err(anyhow::Error::msg)?;
        let gate = Self::from_secret_env()?;
        Ok(Self {
            reads: read_only.then_some(reads),
            ..gate
        })
    }

    fn from_secret_env() -> Result<Self> {
        let file = std::env::var_os(ENV_SECRET_FILE)
            .filter(|s| !s.is_empty())
            .with_context(|| {
                format!(
                    "{ENV_SECRET_FILE} is not set. The gateway sets it when it starts an \
                     applet; to run one by hand, put any value in a file, name the file in \
                     this variable, and send that value in the {SECRET_HEADER} header of \
                     every request"
                )
            })?;
        Self::from_file(Path::new(&file))
    }

    fn from_file(file: &Path) -> Result<Self> {
        let secret = datalib_env::secret_file::read(file)
            .with_context(|| format!("read the applet secret in {}", file.display()))?;
        Ok(Self {
            secret,
            reads: None,
        })
    }

    pub fn admits(&self, secret: Option<&str>) -> bool {
        secret.is_some_and(|s| constant_time_eq(s, &self.secret))
    }

    pub fn read_only(&self) -> bool {
        self.reads.is_some()
    }

    /// Whether a request by `method` to the route `route` may be answered.
    pub(crate) fn allows(&self, method: &Method, route: &str) -> bool {
        let Some(reads) = &self.reads else {
            return true;
        };
        Verb::of_request(method).is_some_and(|verb| reads.contains(&(verb, route)))
    }

    /// The body of a `403` for a route [`Self::allows`] refuses.
    pub fn refusal(method: &Method, route: &str) -> String {
        serde_json::json!({
            "error": format!(
                "this library is served read-only, and {method} {route} is not one of this \
                 applet's reads"
            )
        })
        .to_string()
    }
}

/// In front of every route of an axum applet, so its `/health` too
/// answers only the gateway. An admitted request's answer carries what its
/// statements read, for the gateway's request log.
pub async fn require_gateway(
    State(gate): State<Arc<Gate>>,
    req: Request,
    next: Next,
) -> Response<Body> {
    // Decided in its own block: a borrow of `req` alive across the
    // `.await` below would make this future `!Send`.
    let admitted = {
        let header = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok());
        gate.admits(header(SECRET_HEADER))
    };
    if !admitted {
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(REFUSAL))
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }
    let refused = {
        let route = req
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str)
            .unwrap_or("");
        (!gate.allows(req.method(), route)).then(|| Gate::refusal(req.method(), route))
    };
    if let Some(body) = refused {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }
    let (mut resp, counted) = datalib_sql_work::counted(next.run(req)).await;
    if let Some(c) = counted {
        resp.headers_mut()
            .insert(datalib_sql_work::ROWS_READ_HEADER, c.rows.into());
        if let Ok(v) = datalib_sql_work::header_value(&c.statements).parse() {
            resp.headers_mut()
                .insert(datalib_sql_work::SQL_WORK_HEADER, v);
        }
    }
    resp
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate() -> Gate {
        Gate {
            secret: "s3cret".into(),
            reads: None,
        }
    }

    #[test]
    fn a_gate_answers_to_what_its_file_holds() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("secret");
        datalib_env::secret_file::write(&file, "s3cret").unwrap();
        let gate = Gate::from_file(&file).unwrap();
        assert!(gate.admits(Some("s3cret")));
        assert!(!gate.admits(Some("other")));
    }

    /// An applet with no secret to compare must not start and answer anyone.
    #[test]
    fn a_missing_secret_file_stops_the_applet_and_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("nothing-here");
        let refused = Gate::from_file(&file).err().expect("refused");
        assert!(
            format!("{refused:#}").contains("nothing-here"),
            "{refused:#}"
        );
    }

    /// The gate sees the route the router matched, so a route with a
    /// parameter is listed once, as the router spells it.
    #[tokio::test]
    async fn a_read_only_gate_answers_only_the_reads_it_lists() {
        use axum::routing::get;
        use tower::ServiceExt;
        let gate = Arc::new(Gate {
            secret: "s3cret".into(),
            reads: Some(vec![(Verb::Get, "/contact/{id}"), (Verb::Post, "/resolve")]),
        });
        let app = axum::Router::new()
            .route(
                "/contact/{id}",
                get(|| async { "read" }).delete(|| async { "gone" }),
            )
            .route("/resolve", axum::routing::post(|| async { "resolved" }))
            .route("/contacts", axum::routing::post(|| async { "made" }))
            .layer(axum::middleware::from_fn_with_state(gate, require_gateway));
        let status = |method: &str, uri: &str| {
            let app = app.clone();
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .header(SECRET_HEADER, "s3cret")
                .body(Body::empty())
                .unwrap();
            async move { app.oneshot(request).await.unwrap().status() }
        };
        assert_eq!(status("GET", "/contact/42").await, StatusCode::OK);
        assert_eq!(status("HEAD", "/contact/42").await, StatusCode::OK);
        assert_eq!(status("POST", "/resolve").await, StatusCode::OK);
        assert_eq!(status("DELETE", "/contact/42").await, StatusCode::FORBIDDEN);
        assert_eq!(status("POST", "/contacts").await, StatusCode::FORBIDDEN);
    }

    #[test]
    fn a_gate_not_read_only_allows_every_route() {
        assert!(gate().allows(&Method::DELETE, "/contact/{id}"));
        assert!(!gate().read_only());
    }

    #[test]
    fn admits_only_the_gateways_own_secret() {
        let g = gate();
        assert!(g.admits(Some("s3cret")));
        assert!(!g.admits(Some("s3cre")));
        assert!(!g.admits(Some("s3cret ")));
        assert!(!g.admits(None));
    }
}
