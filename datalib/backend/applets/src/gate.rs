//! What an applet requires of a request before answering it: the secret
//! the gateway left for it.
//!
//! The applet listens on a unix socket in a directory only its user can
//! enter, but any process of that user can still connect. The gateway
//! keeps its own routes behind the API token; without this gate the
//! applet would be a second, open door to the same data. The variable's
//! and the header's names are `datalib_env`'s, shared with the gateway.

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, Response, StatusCode};
use axum::middleware::Next;
use std::path::Path;
use std::sync::Arc;

pub const ENV_SECRET_FILE: &str = datalib_env::DATALIB_APPLET_SECRET_FILE;
pub const SECRET_HEADER: &str = datalib_env::APPLET_SECRET_HEADER;
pub const REFUSAL: &str = r#"{"error":"this socket answers only to the Datalib gateway"}"#;

pub struct Gate {
    secret: String,
}

impl Gate {
    pub fn from_env() -> Result<Self> {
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
        Ok(Self { secret })
    }

    pub fn admits(&self, secret: Option<&str>) -> bool {
        secret.is_some_and(|s| constant_time_eq(s, &self.secret))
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

    #[test]
    fn admits_only_the_gateways_own_secret() {
        let g = gate();
        assert!(g.admits(Some("s3cret")));
        assert!(!g.admits(Some("s3cre")));
        assert!(!g.admits(Some("s3cret ")));
        assert!(!g.admits(None));
    }
}
