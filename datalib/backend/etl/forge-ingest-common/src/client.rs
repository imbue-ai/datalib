//! A forge's REST client. Every request goes through
//! [`datalib_etl_web::http::latchkey_curl_classified`], which handles the
//! latchkey subprocess, the rate-limit and transient retries, and
//! playback from disk fixtures. Latchkey injects the credential for the
//! service — don't add it here.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use datalib_etl::upstream::Upstream;
use datalib_etl_web::http::{
    latchkey_curl_classified, HttpError, HttpRequest, HttpResponse, HttpService, LatchkeySettings,
    Retryability,
};

pub const LATCHKEY_TIMEOUT: Duration = Duration::from_secs(60);
pub const PER_PAGE: u32 = 100;

static LINK_NEXT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<([^>]+)>;\s*rel="next""#).unwrap());

#[derive(thiserror::Error, Debug)]
pub enum ForgeError {
    #[error("{0}")]
    Permanent(String),
    /// The shared retry loop spent the source's give-up budget: no
    /// request after this one will fare better.
    #[error("{0}")]
    GaveUp(String, #[source] Option<Upstream>),
    /// The request never got an answer to judge.
    #[error(transparent)]
    Transport(HttpError),
    #[error("{url}: HTTP {status} body={body:?}")]
    Status {
        url: String,
        status: u16,
        body: String,
        #[source]
        upstream: Option<Upstream>,
    },
}

impl ForgeError {
    /// The forge would not give this credential what it asked for.
    pub fn refused(&self) -> bool {
        matches!(
            self,
            ForgeError::Status {
                status: 401 | 403,
                ..
            }
        )
    }

    pub fn gave_up(&self) -> bool {
        matches!(self, ForgeError::GaveUp(..))
    }

    /// The forge says the thing is not there (any more).
    pub fn gone(&self) -> bool {
        matches!(
            self,
            ForgeError::Status {
                status: 404 | 410,
                ..
            }
        )
    }
}

pub struct ForgeClient {
    service: HttpService,
    /// Which responses the shared loop retries, and after how long.
    classify: fn(&HttpResponse) -> Retryability,
    requests: AtomicU64,
    network_ms: AtomicU64,
    /// The source's latchkey settings, forwarded onto every request this
    /// client issues (see `HttpRequest::latchkey`).
    latchkey: LatchkeySettings,
    /// The `Accept` every request sends, where the forge's default is
    /// not what is wanted (GitHub's bodies as HTML).
    accept: Option<&'static str>,
}

impl ForgeClient {
    pub fn new(
        service: HttpService,
        classify: fn(&HttpResponse) -> Retryability,
        latchkey: LatchkeySettings,
    ) -> Self {
        Self {
            service,
            classify,
            requests: AtomicU64::new(0),
            network_ms: AtomicU64::new(0),
            latchkey,
            accept: None,
        }
    }

    /// This client, sending `accept` as every request's `Accept`.
    pub fn accepting(mut self, accept: &'static str) -> Self {
        self.accept = Some(accept);
        self
    }

    pub fn request_count(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    async fn request_once(
        &self,
        url: &str,
        max_bytes: Option<u64>,
    ) -> Result<HttpResponse, ForgeError> {
        let mut req = HttpRequest::get(self.service, url)
            .latchkey(self.latchkey.clone())
            .timeout(LATCHKEY_TIMEOUT);
        if let Some(accept) = self.accept {
            req = req.header("Accept", accept);
        }
        if let Some(max_bytes) = max_bytes {
            req = req.max_bytes(max_bytes);
        }
        // A `GaveUp` from the shared loop is terminal: it has already
        // waited out every rate limit and transient it could.
        let resp = latchkey_curl_classified(&req, self.classify)
            .await
            .map_err(|e: HttpError| match e {
                HttpError::GaveUp { .. } => ForgeError::GaveUp(e.to_string(), e.upstream()),
                _ => ForgeError::Transport(e),
            })?;
        self.network_ms
            .fetch_add(resp.duration_ms, Ordering::Relaxed);
        self.requests.fetch_add(1, Ordering::Relaxed);
        Ok(resp)
    }

    /// GET and parse the definitive response. Returns the JSON body and
    /// the response headers, so callers can walk the `Link: rel=next`
    /// pagination chain.
    pub async fn get(&self, url: &str) -> Result<(Value, HashMap<String, String>), ForgeError> {
        let resp = self.request_once(url, None).await?;
        let body = resp.body_str().into_owned();
        if (200..300).contains(&resp.status) {
            let value: Value = if body.trim().is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&body).map_err(|e| {
                    let preview: String = body.chars().take(200).collect();
                    ForgeError::Permanent(format!(
                        "{url}: HTTP {} but non-JSON: {e}; body[:200]={preview:?}",
                        resp.status
                    ))
                })?
            };
            let headers: HashMap<String, String> = resp.headers.into_iter().collect();
            return Ok((value, headers));
        }
        Err(ForgeError::Status {
            url: url.to_string(),
            status: resp.status,
            body: body.chars().take(300).collect(),
            upstream: Upstream::of_status(resp.status),
        })
    }

    /// GET a file of at most `max_bytes`, whatever the forge answers.
    pub async fn get_file(&self, url: &str, max_bytes: u64) -> Result<HttpResponse, ForgeError> {
        self.request_once(url, Some(max_bytes)).await
    }

    /// Walk `Link: rel=next` pagination until exhausted, accumulating
    /// items. A page is a top-level array, or GitHub search's
    /// `{"items": [...]}`; any other object is one item, handed back
    /// alone.
    pub async fn paginate(&self, start_url: &str) -> Result<Vec<Value>, ForgeError> {
        Ok(self.search(start_url).await?.items)
    }

    /// [`paginate`](Self::paginate), with what the first page says of
    /// the whole: GitHub search's `total_count`, against which fewer
    /// items than that is the 1000-result cap, and `incomplete_results`.
    pub async fn search(&self, start_url: &str) -> Result<Search, ForgeError> {
        let mut url = start_url.to_string();
        let mut out = Search::default();
        let mut total_count: Option<u64> = None;
        loop {
            let (data, headers) = self.get(&url).await?;
            match &data {
                Value::Array(arr) => out.items.extend(arr.iter().cloned()),
                Value::Object(obj) => match obj.get("items").and_then(|v| v.as_array()) {
                    Some(items) => {
                        if total_count.is_none() {
                            total_count = obj.get("total_count").and_then(Value::as_u64);
                            out.incomplete = obj
                                .get("incomplete_results")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                        }
                        out.items.extend(items.iter().cloned());
                    }
                    None => {
                        out.items.push(data.clone());
                        return Ok(out);
                    }
                },
                _ => return Ok(out),
            }
            let next = headers
                .get("link")
                .and_then(|link| LINK_NEXT_RE.captures(link))
                .map(|m| m.get(1).unwrap().as_str().to_string());
            let Some(next) = next else {
                out.truncated = total_count.is_some_and(|n| n > out.items.len() as u64);
                return Ok(out);
            };
            url = next;
        }
    }
}

/// What one search answered.
#[derive(Debug, Default)]
pub struct Search {
    /// The results, in the order the forge gave them: newest first.
    pub items: Vec<Value>,
    /// The forge has more than it would answer (GitHub's 1000-result
    /// cap): what is older than the oldest item was not listed.
    pub truncated: bool,
    /// The forge says the answer is partial for a reason other than its
    /// cap (GitHub's `incomplete_results`, a search that timed out):
    /// nothing it covers can be vouched for.
    pub incomplete: bool,
}
