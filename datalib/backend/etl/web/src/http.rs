//! Shared HTTP transport for every provider's Download step.
//!
//! One entry point, [`latchkey_curl`], in two modes that produce the same
//! `HttpResponse` so callers cannot tell them apart: **live**, which shells
//! out to `latchkey curl`, and **playback** ([`crate::playback`]), which
//! reads a fixture and never touches the network. We never record live
//! traffic into the repo.
//!
//! It is also the single place rate-limit handling lives.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use datalib_etl::upstream::Upstream;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

/// Re-exported so providers can name the settings they forward without
/// taking a direct dependency on the schema crate — they all already
/// depend on this one.
pub use datalib_source_common::LatchkeySettings;

/// HTTP method. We only model the methods any provider currently issues;
/// extend as needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HttpMethod {
    Get,
    Post,
    Propfind,
    Report,
}

impl HttpMethod {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            HttpMethod::Propfind => "PROPFIND",
            HttpMethod::Report => "REPORT",
        }
    }

    fn needs_x_flag(self) -> bool {
        !matches!(self, HttpMethod::Get)
    }
}

/// Which upstream service a request goes to.
///
/// **Not the same vocabulary as `datalib_nodes.provider`**, and the two must
/// not be merged. One provider can speak to two services (`email` uses
/// both [`HttpService::Jmap`] and [`HttpService::Gmail`]; Notion has an
/// official API and an unofficial one), one service can be reached by
/// providers that share no code, and plenty of providers — anything
/// file-backed — never make a request at all. This names the *service*:
/// which latchkey credential applies, which playback-fixture directory
/// the response is stored under, and whether the request needs Chrome
/// impersonation to get past a JA3 wall.
///
/// The strings are directory names under a playback root, so changing
/// one orphans every fixture recorded under the old spelling.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
    strum::Display,
)]
#[strum(serialize_all = "snake_case")]
pub enum HttpService {
    /// The Baby Connect web app (`app.babyconnect.com`), signed in by the
    /// session cookies latchkey captured.
    BabyConnect,
    /// Calendars over CalDAV (Fastmail, iCloud, Nextcloud, …).
    Caldav,
    /// Calendly's REST API (`api.calendly.com`), the `calendar` source's
    /// `calendly` mode.
    Calendly,
    /// Contacts over CardDAV. Named for the protocol because that is
    /// what latchkey registers.
    Carddav,
    Chatgpt,
    Claude,
    /// Discord's API (`discord.com/api`), and, as plain requests, the
    /// signed file links it hands out (`cdn.discordapp.com`).
    Discord,
    /// Garmin Connect (`connectapi.garmin.com`), a latchkey service by
    /// way of its Garmin plugin.
    Garmin,
    Github,
    Gitlab,
    /// The Gmail API, one of the `email` source's three download modes.
    Gmail,
    /// The Google Calendar API, one of the `calendar` source's modes.
    GoogleCalendar,
    /// The Google Chat API (`chat.googleapis.com`), the `google_chat`
    /// source, and the files people uploaded to it.
    GoogleChat,
    /// Drive and the Docs, Sheets and Slides APIs, for `google_drive`.
    /// latchkey signs each host with its own Google service.
    GoogleDrive,
    /// The People API, the `contacts` source's `google` mode.
    GooglePeople,
    /// Granola's MCP server (`mcp.granola.ai/mcp`), reached through
    /// latchkey's `granola-mcp`.
    Granola,
    /// A JMAP server (Fastmail and friends), another `email` mode.
    Jmap,
    /// Linear's GraphQL API (`api.linear.app`).
    Linear,
    /// The official `api.notion.com` REST API. Does **not** impersonate:
    /// the Cloudflare-fronted host was `www.notion.so`, reached only by
    /// the retired unofficial client. `api.notion.com` accepts a vanilla
    /// curl TLS fingerprint, confirmed against a live workspace.
    Notion,
    Slack,
    /// Todoist's API v1 (`api.todoist.com`).
    Todoist,
    /// YoLink's signed-URL CSV downloads (`us.yosmart.com/download/…`):
    /// no credential, the URL itself is signed, so every request goes
    /// out plain.
    Yolink,
    /// Fixture-synthesis tests only.
    #[strum(serialize = "test_provider")]
    Test,
}

impl HttpService {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// Whether this service's requests must carry the
    /// Chrome-impersonation marker, so the router curl hands them to
    /// the impersonating curl: these hosts reject a vanilla curl TLS
    /// fingerprint. Services that return false still go through the
    /// router curl, unmarked, and so use the system curl.
    ///
    /// The single source of truth for which services impersonate.
    pub const fn impersonates(self) -> bool {
        matches!(
            self,
            HttpService::Claude
                | HttpService::Chatgpt
                | HttpService::Slack
                | HttpService::Github
                | HttpService::Gitlab
        )
    }

    /// How many path segments of this service's URLs may be shown, for a
    /// service that signs its URLs in the path rather than the query:
    /// YoLink's `/download/<device>/<signature>` keeps its first two.
    const fn unsigned_path_segments(self) -> Option<usize> {
        match self {
            HttpService::Yolink => Some(2),
            _ => None,
        }
    }
}

/// The part of a request's URL that may be stored or printed: its scheme,
/// host and path. The query, the fragment and any `user:password@` are
/// left off, since a signed URL carries its credential there (S3's
/// `X-Amz-Signature`, Google's export links), and so is the signed end of
/// the path for a service that signs there. Anything that does not parse
/// as `scheme://host…` is shown as nothing at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownUrl(String);

impl ShownUrl {
    pub fn new(service: HttpService, url: &str) -> Self {
        let Some((scheme, rest)) = url.split_once("://") else {
            return Self("(not a URL)".to_string());
        };
        if scheme.is_empty() || !scheme.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Self("(not a URL)".to_string());
        }
        let rest = rest.split(['?', '#']).next().unwrap_or_default();
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let host = authority.rsplit('@').next().unwrap_or_default();
        let path = match service.unsigned_path_segments() {
            None => path.to_string(),
            Some(keep) => {
                let segments: Vec<&str> = path.split('/').skip(1).collect();
                let mut shown: String = segments
                    .iter()
                    .take(keep)
                    .map(|s| format!("/{s}"))
                    .collect();
                if segments.len() > keep {
                    shown.push_str("/…");
                }
                shown
            }
        };
        Self(format!("{scheme}://{host}{path}"))
    }

    pub fn of(req: &HttpRequest) -> Self {
        Self::new(req.service, &req.url)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ShownUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The body is read into memory whole, so a plain request past this
/// is refused rather than held.
pub const DEFAULT_MAX_BYTES: u64 = 1 << 30;

/// A single outbound HTTP request. Do **not** include the Authorization
/// header — that is injected by `latchkey` based on the URL host.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub service: HttpService,
    pub method: HttpMethod,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
    /// Skip the `latchkey` credential-injecting shim and shell out to plain
    /// `curl`, for publicly reachable resources with no auth, which have no
    /// latchkey service registered and would fail the host allowlist. Not part
    /// of [`fixture_key`], so a synthesizer's fixtures match either way.
    pub bypass_latchkey: bool,
    /// The largest body a plain request takes; curl stops past it.
    /// latchkey's own curl is not given it.
    pub max_bytes: u64,
    /// The source's latchkey knobs, forwarded whole from its config's
    /// `latchkey_settings:` block (see
    /// [`datalib_source_common::LatchkeySettings`]) — only which stored
    /// account to run as, but providers pass the struct rather
    /// than the field so a new knob reaches all of them at once.
    pub latchkey: LatchkeySettings,
    /// How many times this request is sent while it fails by itself (no
    /// answer, a 5xx with no `Retry-After`, or an answer classified
    /// [`Retryability::Unexpected`]) before it is handed back to its
    /// caller as that failure. For a request whose failure costs
    /// one record, such as a file: one link that always breaks would
    /// otherwise hold the source until its guard gave up on all of it.
    /// A rate limit is not counted. `None`: tried until the guard gives up.
    pub attempts: Option<u32>,
}

impl HttpRequest {
    pub fn get(service: HttpService, url: impl Into<String>) -> Self {
        Self {
            service,
            method: HttpMethod::Get,
            url: url.into(),
            headers: BTreeMap::new(),
            body: None,
            timeout: Duration::from_secs(60),
            bypass_latchkey: false,
            max_bytes: DEFAULT_MAX_BYTES,
            latchkey: LatchkeySettings::default(),
            attempts: None,
        }
    }

    pub fn post_json(service: HttpService, url: impl Into<String>, body: Vec<u8>) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".into(), "application/json".into());
        Self {
            service,
            method: HttpMethod::Post,
            url: url.into(),
            headers,
            body: Some(body),
            timeout: Duration::from_secs(60),
            bypass_latchkey: false,
            max_bytes: DEFAULT_MAX_BYTES,
            latchkey: LatchkeySettings::default(),
            attempts: None,
        }
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn plain(mut self) -> Self {
        self.bypass_latchkey = true;
        self
    }

    pub fn max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub fn latchkey(mut self, settings: LatchkeySettings) -> Self {
        self.latchkey = settings;
        self
    }

    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = Some(attempts.max(1));
        self
    }
}

/// A fully-captured HTTP response. Header names are normalized to
/// lower-case so callers can probe `response.header("link")` regardless
/// of how the upstream server cased them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    /// Body bytes. Use [`HttpResponse::body_str`] for textual responses.
    pub body: Vec<u8>,
    /// Wall-clock duration of the underlying network exchange. Zero in
    /// playback mode.
    #[serde(default)]
    pub duration_ms: u64,
}

impl HttpResponse {
    pub fn body_str(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(|s| s.as_str())
    }
}

/// Display and `source` are written by hand rather than derived: the
/// source is the [`Upstream`] the failure means, which no field holds.
/// A URL is a [`ShownUrl`], so a signed one prints without its signature.
#[derive(Debug)]
pub enum HttpError {
    Spawn {
        service: HttpService,
        message: String,
    },
    Timeout {
        service: HttpService,
        url: ShownUrl,
        timeout_ms: u64,
    },
    /// `latchkey curl` exited non-zero. This is a transport-level failure
    /// (DNS, TLS, allowlist) — *not* a non-2xx HTTP status. For HTTP
    /// errors, inspect `HttpResponse::status` on the Ok path.
    Curl {
        service: HttpService,
        url: ShownUrl,
        exit: i32,
        failure: CurlFailure,
        /// The start of what latchkey or curl printed: their own one-line
        /// messages, which name no credential.
        stderr: String,
    },
    Malformed {
        service: HttpService,
        url: ShownUrl,
        message: String,
    },
    /// latchkey's permissions, or its gateway's, refused the request
    /// before it reached the service.
    NotPermitted {
        service: HttpService,
        url: ShownUrl,
        message: String,
    },
    PlaybackMiss(String),
    PlaybackInvalid(String),
    /// The shared retry loop respected rate limits / backed off but the
    /// give-up policy ([`crate::retry::RetryGuard`]) tripped
    /// before the request ever succeeded. Terminal — the caller should
    /// surface it as a hard error for this source.
    GaveUp {
        service: HttpService,
        url: ShownUrl,
        reason: String,
        /// The status of the last attempt, when it got an answer.
        last_status: Option<u16>,
    },
    /// A plain request's body was larger than its `max_bytes`, and curl
    /// stopped. The same on every try, so it is not retried.
    TooLarge {
        service: HttpService,
        url: ShownUrl,
        max_bytes: u64,
    },
    /// The step was asked to stop while this request waited to retry.
    /// Terminal for the unit of work that made the request, the same as
    /// `GaveUp`; the fetch loop's next check of the stop flag ends the run.
    Interrupted {
        service: HttpService,
        url: ShownUrl,
    },
}

/// What kind of failure a `latchkey curl` exit was, read off what it
/// printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurlFailure {
    /// latchkey has no service for the URL.
    NoServiceForUrl,
    /// latchkey holds no credential for the service.
    NoCredential,
    /// latchkey holds none under the account the source names.
    NoCredentialForAccount,
    /// latchkey holds several accounts, and the source names none.
    AccountNotNamed,
    /// latchkey's record says the credential has expired.
    Expired,
    /// latchkey's permissions refused the request.
    NotPermitted,
    /// The latchkey gateway did not answer.
    GatewayUnreachable,
    /// latchkey could not get its encryption key: the keychain did not
    /// answer in time (a prompt nobody answered), or holds none.
    Keychain,
    /// curl's own failure; its exit code says which.
    Curl,
    Unrecognised,
}

impl CurlFailure {
    /// latchkey's own exit code for a request its permissions refuse
    /// (`PERMISSION_DENIED_EXIT_CODE`).
    const LATCHKEY_NOT_PERMITTED_EXIT: i32 = 126;

    pub fn classify(exit: i32, stderr: &str) -> Self {
        let has = |needle: &str| stderr.contains(needle);
        if exit == Self::LATCHKEY_NOT_PERMITTED_EXIT || has("Error: Request not permitted.") {
            CurlFailure::NotPermitted
        } else if has("Error: No service matches URL") {
            CurlFailure::NoServiceForUrl
        } else if has("Error: No credentials found for") {
            CurlFailure::NoCredential
        } else if has("has no credentials stored for account")
            || has("No credentials stored for account")
        {
            CurlFailure::NoCredentialForAccount
        } else if has("Multiple accounts are stored") {
            CurlFailure::AccountNotNamed
        } else if has("Error: Credentials for ") && has(" are expired.") {
            CurlFailure::Expired
        } else if has("Failed to reach latchkey gateway") {
            CurlFailure::GatewayUnreachable
        } else if has("No encryption key available")
            || has("Failed to decrypt file")
            || has("Could not access the system keyring")
            || has("encryption key was lost from the system keychain")
        {
            CurlFailure::Keychain
        } else if exit != 1 && has("curl: (") {
            CurlFailure::Curl
        } else {
            CurlFailure::Unrecognised
        }
    }
}

/// What a failed request says about the rest of the run, decided here
/// from what latchkey printed, so that no provider reads latchkey's exit
/// code itself: latchkey exits 1 for every failure of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhatFailed {
    /// latchkey holds no credential it will send for this request: none,
    /// none under the account named, an expired one, or no service for
    /// the URL. A person signs in again; until then every request fails
    /// the same way.
    Credential,
    /// latchkey sends nothing, for a reason signing in does not mend: it
    /// could not read its encryption key (a keychain prompt nobody
    /// answered), its gateway did not answer, it could not start, it
    /// holds several accounts and the source names none, or it exited 1
    /// without saying why in words we know. Every request fails the same
    /// way, and latchkey's own message says what to do.
    Latchkey,
    /// The retry guard gave up on the service.
    Service,
    /// This one request: the service did not answer it, or answered it
    /// in a way asking again would not change. The next request may fare
    /// better.
    Request,
}

impl HttpError {
    pub fn what_failed(&self) -> WhatFailed {
        match self {
            HttpError::Spawn { .. } => WhatFailed::Latchkey,
            HttpError::GaveUp { .. } => WhatFailed::Service,
            HttpError::Curl { exit, failure, .. } => match failure {
                CurlFailure::NoServiceForUrl
                | CurlFailure::NoCredential
                | CurlFailure::NoCredentialForAccount
                | CurlFailure::Expired => WhatFailed::Credential,
                CurlFailure::AccountNotNamed
                | CurlFailure::GatewayUnreachable
                | CurlFailure::Keychain => WhatFailed::Latchkey,
                CurlFailure::Unrecognised if *exit == 1 => WhatFailed::Latchkey,
                CurlFailure::NotPermitted | CurlFailure::Curl | CurlFailure::Unrecognised => {
                    WhatFailed::Request
                }
            },
            HttpError::Timeout { .. }
            | HttpError::Malformed { .. }
            | HttpError::NotPermitted { .. }
            | HttpError::PlaybackMiss(_)
            | HttpError::PlaybackInvalid(_)
            | HttpError::TooLarge { .. }
            | HttpError::Interrupted { .. } => WhatFailed::Request,
        }
    }
}

/// The curl exits that asking again cannot change: what was asked for
/// (3 URL, 4 not built in, 43 bad call, 47 redirects, 48
/// option), this machine (2 init, 23 write, 26 read, 27 memory, 77 CA
/// file), a certificate it will not trust (58, 60, 83, 90), and an answer
/// that did come (22 an error status, 61 its encoding, 63 past the limit,
/// 67 the login refused). Any other exit is a connection that failed.
const SAME_EVERY_TIME: [i32; 18] = [
    2, 3, 4, 22, 23, 26, 27, 43, 47, 48, 58, 60, 61, 63, 67, 77, 83, 90,
];

impl HttpError {
    /// `latchkey curl` (or plain `curl`) exiting non-zero with `stderr`.
    pub fn curl_exit(service: HttpService, url: &str, exit: i32, stderr: &str) -> Self {
        HttpError::Curl {
            service,
            url: ShownUrl::new(service, url),
            exit,
            failure: CurlFailure::classify(exit, stderr),
            stderr: stderr.chars().take(400).collect(),
        }
    }

    /// What this failure says about the service. A timeout, and curl
    /// failing in any way but [`SAME_EVERY_TIME`], are the service not
    /// answering, which is also what the retry loop retries. Exit 6 is a
    /// typo'd host as well as a network that is not up yet, as after a
    /// laptop wakes; the guard's budget is what ends the first.
    pub fn upstream(&self) -> Option<Upstream> {
        match self {
            HttpError::Timeout { .. } => Some(Upstream::Unavailable),
            HttpError::Curl {
                exit,
                failure: CurlFailure::Curl,
                ..
            } if !SAME_EVERY_TIME.contains(exit) => Some(Upstream::Unavailable),
            HttpError::Curl {
                failure: CurlFailure::NotPermitted,
                ..
            } => Some(Upstream::NotPermitted),
            HttpError::Curl { .. } if self.what_failed() == WhatFailed::Credential => {
                Some(Upstream::CredentialRefused)
            }
            HttpError::NotPermitted { .. } => Some(Upstream::NotPermitted),
            HttpError::GaveUp {
                last_status: Some(429),
                ..
            } => Some(Upstream::RateLimited),
            _ => None,
        }
    }
}

/// A latchkey gateway's refusal: every 403 it sends itself, marked
/// `latchkeyError`, is its permission check (no credentials allowed, the
/// request not permitted, the check failing). The service's own 403 has
/// no such marker and stays the caller's to read.
fn gateway_refusal(req: &HttpRequest, resp: &HttpResponse) -> Option<HttpError> {
    if resp.status != 403 {
        return None;
    }
    let body: serde_json::Value = serde_json::from_slice(&resp.body).ok()?;
    if body
        .get("latchkeyError")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        return None;
    }
    Some(HttpError::NotPermitted {
        service: req.service,
        url: ShownUrl::of(req),
        message: body
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Spawn { service, message } => {
                write!(f, "{service}: spawn latchkey failed: {message}")
            }
            HttpError::Timeout {
                service,
                url,
                timeout_ms,
            } => write!(
                f,
                "{service}: latchkey curl timed out after {timeout_ms}ms ({url})"
            ),
            HttpError::Curl {
                service,
                url,
                exit,
                stderr,
                ..
            } => write!(f, "{service}: latchkey curl exit {exit} ({url}): {stderr}"),
            HttpError::Malformed {
                service,
                url,
                message,
            } => write!(
                f,
                "{service}: malformed response from latchkey curl ({url}): {message}"
            ),
            HttpError::NotPermitted {
                service,
                url,
                message,
            } => write!(
                f,
                "{service}: latchkey did not permit this request ({url}): {message}"
            ),
            HttpError::PlaybackMiss(m) => write!(f, "playback miss: {m}"),
            HttpError::PlaybackInvalid(m) => write!(f, "playback fixture invalid: {m}"),
            HttpError::GaveUp {
                service,
                url,
                reason,
                ..
            } => write!(f, "{service}: gave up retrying ({url}): {reason}"),
            HttpError::TooLarge {
                service,
                url,
                max_bytes,
            } => write!(
                f,
                "{service}: {url} is larger than {} MiB, the most one request takes",
                max_bytes >> 20
            ),
            HttpError::Interrupted { service, url } => {
                write!(f, "{service}: interrupted while waiting to retry ({url})")
            }
        }
    }
}

impl std::error::Error for HttpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self.upstream()? {
            Upstream::CredentialRefused => Some(&Upstream::CredentialRefused),
            Upstream::NotPermitted => Some(&Upstream::NotPermitted),
            Upstream::RateLimited => Some(&Upstream::RateLimited),
            Upstream::Unavailable => Some(&Upstream::Unavailable),
        }
    }
}

/// A single `Retry-After` wait is capped here so one pathological header
/// (or a far-future `x-ratelimit-reset`) can't park a source for hours. The
/// give-up policy ([`crate::retry::RetryGuard`]) still bounds total effort;
/// this just keeps any *single* sleep sane. Realistic values (seconds to a
/// few minutes) are respected exactly. A classifier that trusts the
/// service's wait whatever its length says so with
/// [`Retryability::RetryAfterUncapped`].
const MAX_RETRY_AFTER: Duration = Duration::from_secs(600);

/// How many more times a request is sent after an answer classified
/// [`Retryability::Unexpected`], before that answer is handed back.
pub const UNEXPECTED_RETRIES: u32 = 2;

/// The most a request waits in all between the sends that follow an
/// [`Retryability::Unexpected`] answer.
pub const MAX_UNEXPECTED_WAIT: Duration = Duration::from_secs(30);

/// What the retry loop should do with one completed attempt's response.
/// Returned by the response classifier passed to [`latchkey_curl_classified`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retryability {
    /// Definitive — hand the response back to the caller unchanged (any 2xx,
    /// and 4xx the caller wants to inspect like 401/404).
    Accept,
    /// Rate-limited / transient — back off and retry, honoring `retry_after`
    /// (from `Retry-After` or a provider-specific reset header) when known.
    Retry { retry_after: Option<Duration> },
    /// Retry after exactly this long, however long, uncapped by
    /// [`MAX_RETRY_AFTER`]: the service named when the request will be
    /// admitted, and sending earlier only meets another refusal.
    RetryAfterUncapped(Duration),
    /// A failure no service documents as transient, but which may be: an
    /// HTTP 500, an unassigned 5xx (509, or 512 and above), or an answer
    /// not in the API's format. Sent again up to
    /// [`UNEXPECTED_RETRIES`] times, then handed back to the caller as it
    /// came. These sends do not count toward the retry guard's limits.
    Unexpected,
}

/// Default response classifier: HTTP 429 and 502–504 are retried until the
/// retry guard gives up (honoring `Retry-After`); a 500, and an unassigned
/// 5xx (509, or 512 and above), is [`Retryability::Unexpected`];
/// everything else is accepted: every 4xx, and the 5xx HTTP defines as
/// lasting ([`LASTING_5XX`]). Providers whose rate-limit signal isn't visible by status
/// code — Slack's HTTP-200 `error:"ratelimited"`, GitHub's `403`s — wrap
/// this and call [`latchkey_curl_classified`].
pub fn default_retryability(resp: &HttpResponse) -> Retryability {
    match resp.status {
        429 | 502 | 503 | 504 => Retryability::Retry {
            retry_after: parse_retry_after(resp.header("retry-after")),
        },
        status if LASTING_5XX.contains(&status) => Retryability::Accept,
        500..=599 => Retryability::Unexpected,
        _ => Retryability::Accept,
    }
}

/// The 5xx HTTP defines for a condition that sending again does not
/// change: 501 Not Implemented, 505 HTTP Version Not Supported, 506
/// Variant Also Negotiates, 507 Insufficient Storage, 508 Loop Detected,
/// 510 Not Extended, 511 Network Authentication Required.
const LASTING_5XX: [u16; 7] = [501, 505, 506, 507, 508, 510, 511];

/// [`default_retryability`] for an API that answers only JSON: a 2xx whose
/// body is not JSON, such as a proxy's HTML error page, is also
/// [`Retryability::Unexpected`]. An empty body is not, since a 204 has none.
pub fn json_api_retryability(resp: &HttpResponse) -> Retryability {
    match default_retryability(resp) {
        Retryability::Accept if (200..300).contains(&resp.status) && !is_json(&resp.body) => {
            Retryability::Unexpected
        }
        other => other,
    }
}

fn is_json(body: &[u8]) -> bool {
    body.is_empty() || serde_json::from_slice::<serde::de::IgnoredAny>(body).is_ok()
}

/// `d` less up to half of it at random, so that requests which failed
/// together are not all sent again at the same moment.
fn jittered(d: Duration) -> Duration {
    use std::hash::BuildHasher;
    let random = std::collections::hash_map::RandomState::new().hash_one(0u8);
    let fraction = random as f64 / u64::MAX as f64;
    d.mul_f64(1.0 - fraction / 2.0)
}

/// Parse a `Retry-After` header value into a wait duration. Supports the
/// delta-seconds form (`"120"`) and the HTTP-date form
/// (`"Wed, 21 Oct 2015 07:28:00 GMT"`). Capped at [`MAX_RETRY_AFTER`].
/// Returns `None` when absent or unparseable (the loop then backs off).
pub fn parse_retry_after(value: Option<&str>) -> Option<Duration> {
    let v = value?.trim();
    if let Ok(secs) = v.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER));
    }
    if let Ok(when) = chrono::DateTime::parse_from_rfc2822(v) {
        let delta = when.with_timezone(&chrono::Utc) - chrono::Utc::now();
        let secs = delta.num_seconds().max(0) as u64;
        return Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER));
    }
    None
}

/// The marker header the router curl routes on (`latchkey-curl-router`
/// in github.com/imbue-ai/latchkey-curl-shims). The pinned router ignores
/// the value; on a gateway's later router, `1` means its default profile.
pub const IMPERSONATE_MARKER_HEADER: &str = "X-Imbue-Impersonate: 1";

/// Issue an HTTP request and return the full response, with the shared retry
/// policy applied — 429, 502–504 and transient transport failures, honoring
/// `Retry-After` else backing off exponentially, bounded by the ambient
/// [`crate::retry::RetryGuard`]; a 500 or an unassigned 5xx (509, or 512
/// and above) a few times
/// ([`Retryability::Unexpected`]).
///
/// The entry point for every provider whose rate-limit signal is expressible
/// by status code; the rest wrap [`default_retryability`] and call
/// [`latchkey_curl_classified`].
pub async fn latchkey_curl(req: &HttpRequest) -> Result<HttpResponse, HttpError> {
    latchkey_curl_classified(req, default_retryability).await
}

/// Like [`latchkey_curl`], but the caller supplies a response classifier so
/// a provider can mark responses the status code alone can't (e.g. Slack's
/// HTTP-200 `ratelimited` body) as retryable. Transport-level transients
/// (a connection that failed, timeouts) are always retried regardless of the
/// classifier, since there is no response to classify.
pub async fn latchkey_curl_classified<F>(
    req: &HttpRequest,
    classify: F,
) -> Result<HttpResponse, HttpError>
where
    F: Fn(&HttpResponse) -> Retryability,
{
    // Resolve the current source's give-up guard (or a default-bounded
    // throwaway outside any download scope). It owns both the give-up limits
    // and the backoff schedule.
    let guard = crate::retry::current_or_default();
    let mut backoff = guard.backoff_now();
    let mut failed_alone = 0u32;
    let mut unexpected = 0u32;
    let mut unexpected_waited = Duration::ZERO;
    loop {
        // Held for the attempt only, never through a backoff, so a request
        // waiting to retry leaves its slot to one that can go now.
        let slot = guard.request_slot().await;
        // A source that gave up asks for nothing more this run: every other
        // request would meet the same dead service, and a loop that went
        // on would fail each of its units in turn and still end
        // `succeeded`. The stop ends every loop at its next boundary,
        // sealed, and the step ends `incomplete` saying why. It waits for
        // this request, not the one that gave up, so that one's caller
        // still reports it as itself.
        if let Some(why) = guard.gave_up() {
            guard.stop().give_up(why);
        }
        // Once the step is asked to stop, no new request leaves. Every
        // page loop in every API provider funnels through here, so this
        // is what ends a half-walked channel or thread without each loop
        // carrying the flag; the unit fails as `Interrupted`, the loop
        // above it sees the flag, and the run ends at the last unit that
        // completed.
        if guard.stop().requested() {
            return Err(HttpError::Interrupted {
                service: req.service,
                url: ShownUrl::of(req),
            });
        }
        // Count every outbound *attempt* against the current source's
        // download metrics (no-op outside an download scope). This is the
        // single transport chokepoint every provider's API call funnels
        // through, so the per-source API-call total is captured here with
        // zero provider-side code. File-based ingestion never reaches this
        // path, so it correctly reports zero requests.
        datalib_etl::download_metrics::record_api_request();
        let in_flight = datalib_etl::download_metrics::request_in_flight();
        let started = std::time::Instant::now();
        let playback = crate::playback::current();
        let left_the_machine = playback.is_none();
        let outcome = match playback {
            None => live::send(req).await,
            Some(playback) => playback.answer(req, guard.stop()).await,
        };
        let outcome = match outcome {
            Ok(resp) => gateway_refusal(req, &resp).map_or(Ok(resp), Err),
            Err(e) => Err(e),
        };
        drop((slot, in_flight));
        log_attempt(req, &outcome, started.elapsed(), left_the_machine);

        // Decide whether this attempt is retryable. `None` = accept (success
        // or a definitive response/error → hand back to the caller as-is);
        // `Some((retry_after, capped))` = retryable failure.
        let retry: Option<(Option<Duration>, bool)> = match &outcome {
            Ok(resp) => match classify(resp) {
                Retryability::Accept => None,
                Retryability::Retry { retry_after } => Some((retry_after, true)),
                Retryability::RetryAfterUncapped(wait) => Some((Some(wait), false)),
                Retryability::Unexpected => {
                    unexpected += 1;
                    let Some(wait) =
                        unexpected_wait(req, &guard, resp, unexpected, unexpected_waited)
                    else {
                        return outcome;
                    };
                    if guard.stop().sleep_unless_stopped(wait).await {
                        return Err(HttpError::Interrupted {
                            service: req.service,
                            url: ShownUrl::of(req),
                        });
                    }
                    unexpected_waited += wait;
                    continue;
                }
            },
            // The service did not answer: retry without a server-specified
            // delay. Everything else is terminal and returned as-is.
            Err(e) if e.upstream() == Some(Upstream::Unavailable) => Some((None, true)),
            Err(_) => None,
        };

        let Some((retry_after, capped)) = retry else {
            // Accepted: hand it back untouched. Only an answer is
            // progress; a terminal error is not, or a source whose every
            // request fails at once would never run out of time.
            if outcome.is_ok() {
                guard.on_progress();
            }
            return outcome;
        };

        // Retryable failure: consult the give-up guard before sleeping.
        if let crate::retry::GuardVerdict::GiveUp(reason) = guard.on_failure() {
            let detail = match &outcome {
                Ok(resp) => format!("HTTP {}", resp.status),
                Err(e) => e.to_string(),
            };
            guard.give_up(format!(
                "gave up on {} after {reason}; last attempt: {detail}",
                req.service
            ));
            return Err(HttpError::GaveUp {
                service: req.service,
                url: ShownUrl::of(req),
                reason: format!("{reason}; last attempt: {detail}"),
                last_status: outcome.as_ref().ok().map(|resp| resp.status),
            });
        }

        let alone = retry_after.is_none()
            && match &outcome {
                Ok(resp) => resp.status >= 500,
                Err(_) => true,
            };
        failed_alone += u32::from(alone);
        if req.attempts.is_some_and(|n| failed_alone >= n) {
            tracing::warn!(
                service = %req.service,
                url = %ShownUrl::of(req),
                attempts = failed_alone,
                "{} failed {failed_alone} times by itself: handing it back to its caller",
                ShownUrl::of(req),
            );
            return outcome;
        }

        let wait = match retry_after {
            Some(d) if capped => d.min(MAX_RETRY_AFTER),
            Some(d) => d,
            None => backoff,
        };
        let next_backoff = std::cmp::min(backoff * 2, guard.max_backoff());
        // Only the retryable shapes reach here: a classified response, a
        // timeout, or one of the transient curl exits.
        let what = match &outcome {
            Ok(resp) => format!("HTTP {}", resp.status),
            Err(HttpError::Timeout { timeout_ms, .. }) => format!("timeout after {timeout_ms}ms"),
            Err(HttpError::Curl { exit, .. }) => format!("curl exit {exit}"),
            Err(e) => e.to_string(),
        };
        let wait_from = match retry_after {
            Some(_) => "the server's Retry-After",
            None => "our backoff",
        };
        let budget = guard.budget();
        tracing::warn!(
            service = %req.service,
            url = %ShownUrl::of(req),
            status = %what,
            wait_ms = wait.as_millis() as u64,
            retry_after_ms = retry_after.map(|d| d.as_millis() as u64),
            backoff_ms = backoff.as_millis() as u64,
            next_backoff_ms = next_backoff.as_millis() as u64,
            max_backoff_ms = guard.max_backoff().as_millis() as u64,
            sequential_failures = budget.sequential_failures,
            max_sequential_failures = budget.max_sequential_failures,
            time_without_progress_s = budget.time_without_progress.as_secs(),
            max_time_without_progress_s = budget.max_time_without_progress.as_secs(),
            "{what} from {}: waiting {:.1}s ({wait_from}; backoff {:.1}s, next {:.1}s, max {}s) \
             before retrying; {} of {} sequential failures, {}s of {}s without progress",
            req.service,
            wait.as_secs_f64(),
            backoff.as_secs_f64(),
            next_backoff.as_secs_f64(),
            guard.max_backoff().as_secs(),
            budget.sequential_failures,
            budget.max_sequential_failures,
            budget.time_without_progress.as_secs(),
            budget.max_time_without_progress.as_secs(),
        );
        if guard.stop().sleep_unless_stopped(wait).await {
            return Err(HttpError::Interrupted {
                service: req.service,
                url: ShownUrl::of(req),
            });
        }
        backoff = next_backoff;
    }
}

/// How long to wait before sending `req` again after its `nth` answer
/// classified [`Retryability::Unexpected`], or `None` once it has been
/// sent as often as it may be. The waits double from the guard's first
/// backoff, less a random part ([`jittered`]), and stop at
/// [`MAX_UNEXPECTED_WAIT`] in all. A request with attempts of its own
/// ([`HttpRequest::attempts`]) is sent no more often than they allow.
fn unexpected_wait(
    req: &HttpRequest,
    guard: &crate::retry::RetryGuard,
    resp: &HttpResponse,
    nth: u32,
    waited: Duration,
) -> Option<Duration> {
    let sends = (1 + UNEXPECTED_RETRIES).min(req.attempts.unwrap_or(u32::MAX));
    let left = MAX_UNEXPECTED_WAIT.saturating_sub(waited);
    if nth >= sends || left.is_zero() {
        tracing::warn!(
            service = %req.service,
            url = %ShownUrl::of(req),
            status = resp.status,
            sends = nth,
            "HTTP {} from {} {nth} times: handing it back to its caller",
            resp.status,
            ShownUrl::of(req),
        );
        return None;
    }
    let doubled = guard
        .initial_backoff()
        .saturating_mul(2u32.saturating_pow(nth - 1));
    let wait = jittered(doubled).min(left);
    tracing::warn!(
        service = %req.service,
        url = %ShownUrl::of(req),
        status = resp.status,
        wait_ms = wait.as_millis() as u64,
        "unexpected HTTP {} from {}: waiting {:.1}s before sending it again ({nth} of {sends} sends)",
        resp.status,
        req.service,
        wait.as_secs_f64(),
    );
    Some(wait)
}

/// A plain request whose body passed `max_bytes`, as the transport and
/// playback both report it.
pub(crate) fn too_large(req: &HttpRequest, max_bytes: u64) -> HttpError {
    HttpError::TooLarge {
        service: req.service,
        url: ShownUrl::of(req),
        max_bytes,
    }
}

/// One debug line per attempt, so a slow step's log says which calls
/// its time went to. A request played back from a test's tape left nothing
/// behind it, so it is not counted or called outbound. The `info` lines
/// are the counts ([`crate::outbound`]), which cannot be read off these:
/// a root logging at `info` never makes them.
fn log_attempt(
    req: &HttpRequest,
    outcome: &Result<HttpResponse, HttpError>,
    took: Duration,
    left_the_machine: bool,
) {
    let (status, bytes) = match outcome {
        Ok(resp) => (resp.status.to_string(), resp.body.len()),
        Err(HttpError::Timeout { .. }) => ("timeout".to_string(), 0),
        Err(HttpError::Curl { exit, .. }) => (format!("curl exit {exit}"), 0),
        Err(HttpError::Interrupted { .. }) => ("interrupted".to_string(), 0),
        Err(HttpError::TooLarge { .. }) => ("too large".to_string(), 0),
        Err(_) => ("error".to_string(), 0),
    };
    let url = ShownUrl::of(req);
    let url = url.as_str();
    if !left_the_machine {
        tracing::debug!(
            event = "http_request",
            service = %req.service,
            method = req.method.as_str(),
            url,
            status,
            bytes,
            duration_ms = took.as_millis() as u64,
            "played back {} {url} {status} in {}ms",
            req.method.as_str(),
            took.as_millis(),
        );
        return;
    }
    tracing::debug!(
        target: datalib_log_filter::OUTBOUND_TARGET,
        event = "http_request",
        service = %req.service,
        method = req.method.as_str(),
        url,
        status,
        bytes,
        duration_ms = took.as_millis() as u64,
        "outbound: {} {url} {status} in {}ms",
        req.method.as_str(),
        took.as_millis(),
    );
    let ending = match outcome {
        Ok(resp) => crate::outbound::Ending::of_status(resp.status),
        Err(_) => crate::outbound::Ending::Failed,
    };
    crate::outbound::record(
        crate::outbound::host_of(url),
        crate::outbound::Attempt {
            ending,
            bytes: bytes as u64,
            took,
        },
    );
}

// Live mode: shell out to `latchkey curl`.

mod live {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    pub(super) async fn send(req: &HttpRequest) -> Result<HttpResponse, HttpError> {
        let body_file = tempfile::NamedTempFile::new().map_err(|e| HttpError::Spawn {
            service: req.service,
            message: format!("tempfile: {e}"),
        })?;
        let body_path = body_file.path().to_path_buf();

        // `latchkey curl …` for the credential-injecting shim, or plain
        // `curl …` when the caller opted out (public, auth-free fetch).
        let mut cmd = if req.bypass_latchkey {
            let mut curl = tokio::process::Command::new("curl");
            curl.args(plain_curl_guards(req.max_bytes));
            curl
        } else {
            // `latchkey [--account <acct>] curl` — the account selector is a
            // latchkey *global* option and so must precede the subcommand;
            // `latchkey_curl_command` is the one place that knows that.
            crate::latchkey::latchkey_curl_command(&req.latchkey).map_err(|e| HttpError::Spawn {
                service: req.service,
                message: format!("{e:#}"),
            })?
        };
        let _curl_home = if req.bypass_latchkey {
            None
        } else {
            Some(without_curlrc(&mut cmd).map_err(|e| HttpError::Spawn {
                service: req.service,
                message: format!("curl home: {e}"),
            })?)
        };
        cmd.args(request_args(req, &body_path));
        let t0 = std::time::Instant::now();
        let proc = run(cmd, req).await?;
        let duration_ms = t0.elapsed().as_millis() as u64;

        if !proc.status.success() {
            let stderr = String::from_utf8_lossy(&proc.stderr);
            let exit = proc.status.code().unwrap_or(-1);
            if req.bypass_latchkey && past_the_cap(exit, &stderr) {
                return Err(too_large(req, req.max_bytes));
            }
            return Err(HttpError::curl_exit(req.service, &req.url, exit, &stderr));
        }

        let header_dump = String::from_utf8_lossy(&proc.stdout).into_owned();
        let (status, headers) =
            parse_header_block(&header_dump).ok_or_else(|| HttpError::Malformed {
                service: req.service,
                url: ShownUrl::of(req),
                // Not the dump itself: its headers can set a cookie.
                message: "no HTTP status line in curl's header dump".to_string(),
            })?;
        let body = std::fs::read(&body_path).map_err(|e| HttpError::Malformed {
            service: req.service,
            url: ShownUrl::of(req),
            message: format!("read body tempfile: {e}"),
        })?;

        Ok(HttpResponse {
            status,
            headers,
            body,
            duration_ms,
        })
    }

    async fn run(
        mut cmd: tokio::process::Command,
        req: &HttpRequest,
    ) -> Result<std::process::Output, HttpError> {
        let writes_body_to_stdin = req.body.is_some();
        if writes_body_to_stdin {
            cmd.stdin(Stdio::piped());
        }
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        // Reaches latchkey, not the curl it started: that one stops at
        // its own `--max-time`. Both stay in the step's process group,
        // which the runner signals to stop a step.
        cmd.kill_on_drop(true);

        let timeout_ms = req.timeout.as_millis() as u64;
        let proc_result = tokio::time::timeout(req.timeout, async {
            let mut child = cmd.spawn().map_err(|e| HttpError::Spawn {
                service: req.service,
                message: e.to_string(),
            })?;
            if writes_body_to_stdin {
                if let (Some(mut stdin), Some(payload)) = (child.stdin.take(), req.body.as_ref()) {
                    stdin
                        .write_all(payload)
                        .await
                        .map_err(|e| HttpError::Spawn {
                            service: req.service,
                            message: format!("write stdin: {e}"),
                        })?;
                    stdin.shutdown().await.map_err(|e| HttpError::Spawn {
                        service: req.service,
                        message: format!("close stdin: {e}"),
                    })?;
                }
            }
            child
                .wait_with_output()
                .await
                .map_err(|e| HttpError::Spawn {
                    service: req.service,
                    message: e.to_string(),
                })
        })
        .await
        .map_err(|_| HttpError::Timeout {
            service: req.service,
            url: ShownUrl::of(req),
            timeout_ms,
        })?;
        proc_result
    }

    /// What curl is told after the program that runs it: the same on
    /// both paths. `--globoff`, because a URL upstream wrote can hold
    /// `[1-9]` or `{a,b}`, which curl would otherwise send as many
    /// requests, none of them the URL latchkey checked. `--max-time`,
    /// the request's timeout rounded up to whole seconds, because
    /// latchkey's curl outlives the kill of latchkey in `run`.
    pub(super) fn request_args(req: &HttpRequest, body_path: &Path) -> Vec<OsString> {
        let max_time = req.timeout.as_secs() + u64::from(req.timeout.subsec_nanos() > 0);
        let mut args: Vec<OsString> = vec![
            "-sS".into(),
            "--globoff".into(),
            "--max-time".into(),
            max_time.max(1).to_string().into(),
        ];
        // -D - dumps the response header block to stdout so we can
        // parse every header. -o <path> writes the body to a tempfile
        // so headers and body are cleanly separated (no need to split
        // on a CRLFCRLF boundary).
        args.extend(["-D".into(), "-".into(), "-o".into(), body_path.into()]);
        if req.method.needs_x_flag() {
            args.extend(["-X".into(), req.method.as_str().into()]);
        }
        for (k, v) in &req.headers {
            args.extend(["-H".into(), format!("{}: {}", k, v).into()]);
        }
        // Route CF-fronted providers to the impersonating curl via the
        // router curl's marker header. Only on the latchkey path -- a
        // bypass_latchkey request uses plain curl, which has no router
        // curl to act on the marker and would just send it upstream.
        // The Chrome profile advertises compression. A gateway's router can
        // hand the reply on as the server sent it, so the decoding is this
        // curl's, with the header dump describing the wire body. The router
        // we pin adds the flag itself, and giving it twice is harmless.
        if !req.bypass_latchkey && req.service.impersonates() {
            args.extend([
                "--compressed".into(),
                "-H".into(),
                IMPERSONATE_MARKER_HEADER.into(),
            ]);
        }
        if req.body.is_some() {
            // `@-` reads the request body from stdin so we don't smuggle
            // it through argv (avoids ARG_MAX and lets binary payloads
            // round-trip cleanly).
            args.extend(["--data-binary".into(), "@-".into()]);
        }
        if req.bypass_latchkey {
            // A URL someone else wrote cannot be read as an option.
            args.push("--url".into());
        }
        args.push(req.url.as_str().into());
        args
    }

    /// Points the curl `cmd` starts at a `CURL_HOME` holding an empty
    /// `.curlrc`, so it reads no `~/.curlrc`: latchkey puts its own
    /// arguments first, where `-q` would have to be. An empty `CURL_HOME`
    /// is not enough, since curl then goes on to `$XDG_CONFIG_HOME` and
    /// `$HOME`. The directory must outlive the process.
    pub(super) fn without_curlrc(
        cmd: &mut tokio::process::Command,
    ) -> std::io::Result<tempfile::TempDir> {
        let home = tempfile::tempdir()?;
        std::fs::File::create(home.path().join(".curlrc"))?;
        cmd.env("CURL_HOME", home.path());
        Ok(home)
    }

    /// What plain curl is told first, for a URL that carries its own
    /// authority and so came from upstream: no `~/.curlrc` (`-q` works
    /// only as the first argument), https and nothing else, and a body
    /// no larger than the request allows.
    pub(super) fn plain_curl_guards(max_bytes: u64) -> Vec<String> {
        [
            "-q",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-filesize",
        ]
        .into_iter()
        .map(String::from)
        .chain([max_bytes.to_string()])
        .collect()
    }

    /// curl's exit for a body past `--max-filesize`: 63 when the
    /// response named its size (`Content-Length`), 56 when it did not,
    /// which is also a dropped connection, so the message tells the two
    /// apart.
    fn past_the_cap(exit: i32, stderr: &str) -> bool {
        exit == 63 || (exit == 56 && stderr.contains("maximum allowed file size"))
    }

    fn parse_header_block(dump: &str) -> Option<(u16, BTreeMap<String, String>)> {
        let normalized = dump.replace("\r\n", "\n");
        let blocks: Vec<&str> = normalized
            .split("\n\n")
            .filter(|b| !b.trim().is_empty())
            .collect();
        let last = blocks.last()?;
        let mut lines = last.lines();
        let status_line = lines.next()?;
        let parts: Vec<&str> = status_line.split_whitespace().collect();
        if parts.len() < 2 {
            return None;
        }
        let status: u16 = parts[1].parse().ok()?;
        let mut headers = BTreeMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        Some((status, headers))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn plain_curl_reads_no_curlrc_and_speaks_only_https() {
            let args = plain_curl_guards(1234);
            assert_eq!(args[0], "-q");
            let joined = args.join(" ");
            assert!(joined.contains("--proto =https"), "{joined}");
            assert!(joined.contains("--proto-redir =https"), "{joined}");
            assert!(joined.ends_with("--max-filesize 1234"), "{joined}");
        }

        fn plain(url: &str) -> HttpRequest {
            HttpRequest::get(HttpService::Notion, url).plain()
        }

        /// A signed URL comes from upstream; plain curl took an http
        /// one, and connected to whatever it named.
        #[tokio::test]
        async fn plain_curl_refuses_http_before_connecting() {
            // Port 1 answers nothing: a connection attempt is exit 7.
            match send(&plain("http://127.0.0.1:1/x")).await {
                Err(HttpError::Curl { exit, stderr, .. }) => {
                    assert_eq!(exit, 1, "{stderr}");
                }
                other => panic!("expected curl to refuse the protocol, got {other:?}"),
            }
        }

        /// A body past the cap is the same on every try: curl's exit
        /// 56 for it, when the size was not known up front, read as a
        /// dropped connection and was retried until the guard gave up.
        /// It is its own error now, which a source can record as a skip.
        #[test]
        fn a_body_past_the_cap_is_its_own_error() {
            let exceeded = "curl: (56) Exceeded the maximum allowed file size (100) with 100 bytes";
            assert!(past_the_cap(56, exceeded));
            assert!(past_the_cap(63, ""));
            assert!(!past_the_cap(
                56,
                "curl: (56) Recv failure: Connection reset by peer"
            ));
            let e = too_large(
                &plain("https://files.example/x?X-Amz-Signature=s"),
                100 << 20,
            );
            assert_eq!(e.upstream(), None);
            let said = e.to_string();
            assert!(said.contains("100 MiB"), "{said}");
            assert!(!said.contains("Signature"), "{said}");
        }

        /// A URL that starts with `-` was an option to curl: this one
        /// printed curl's version and exited 0.
        #[tokio::test]
        async fn plain_curl_reads_a_url_as_a_url() {
            match send(&plain("--version")).await {
                Err(HttpError::Curl { .. }) => {}
                other => panic!("expected curl to refuse the url, got {other:?}"),
            }
        }

        /// A brace in a URL was a glob to curl, which would have sent
        /// one request per expansion; an unmatched one it refused with
        /// exit 3 before connecting. Port 1 answers nothing, so reaching
        /// the connect means curl took the URL as one.
        #[tokio::test]
        async fn plain_curl_reads_a_brace_in_a_url_as_a_brace() {
            match send(&plain("https://127.0.0.1:1/x{a")).await {
                Err(HttpError::Curl { exit, stderr, .. }) => {
                    assert_ne!(exit, 3, "curl read the url as a glob: {stderr}");
                }
                other => panic!("expected curl to fail to connect, got {other:?}"),
            }
        }

        #[test]
        fn both_paths_turn_globbing_off() {
            let path = Path::new("/body");
            let url = "https://api.notion.com/v1/[1-9]";
            for req in [HttpRequest::get(HttpService::Notion, url), plain(url)] {
                let args = request_args(&req, path);
                assert!(
                    args.iter().any(|a| a == "--globoff"),
                    "bypass_latchkey={}: {args:?}",
                    req.bypass_latchkey
                );
            }
        }

        /// curl behind latchkey read `~/.curlrc`, where a `verbose` line
        /// would have put the credential's header in its stderr, which an
        /// error keeps.
        #[tokio::test]
        async fn the_latchkey_path_reads_no_curlrc() {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(
                home.path().join(".curlrc"),
                "write-out = \"read-the-curlrc\"\n",
            )
            .unwrap();
            let body = home.path().join("body");
            std::fs::write(&body, "x").unwrap();
            let curl = || {
                let mut cmd = tokio::process::Command::new("curl");
                cmd.env("HOME", home.path())
                    .env_remove("CURL_HOME")
                    .env_remove("XDG_CONFIG_HOME")
                    .args(["-sS", "-o", "/dev/null"])
                    .arg(format!("file://{}", body.display()));
                cmd
            };
            let stdout = |out: std::process::Output| {
                assert!(out.status.success(), "{out:?}");
                String::from_utf8(out.stdout).unwrap()
            };

            let unguarded = stdout(curl().output().await.unwrap());
            assert_eq!(unguarded, "read-the-curlrc", "the .curlrc was not read");

            let mut guarded = curl();
            let _curl_home = without_curlrc(&mut guarded).unwrap();
            assert_eq!(stdout(guarded.output().await.unwrap()), "");
        }

        /// A request the server never answered was given up on at its
        /// timeout, but latchkey and the curl it started kept running,
        /// curl holding the connection open: one such pair lived an hour.
        /// The stand-in for latchkey starts curl as its child, in the
        /// same process group, as latchkey's `spawnSync` does.
        #[tokio::test]
        async fn a_request_given_up_on_leaves_nothing_running() {
            use tokio::io::AsyncReadExt;

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/never-answered", listener.local_addr().unwrap());
            let req =
                HttpRequest::get(HttpService::Notion, url).timeout(Duration::from_millis(500));
            let dir = tempfile::tempdir().unwrap();
            let pids = dir.path().join("pid");
            let mut latchkey = tokio::process::Command::new("/bin/sh");
            latchkey
                .arg("-c")
                .arg(r#"echo $$ > "$0.latchkey"; "$@" & echo $! > "$0.curl"; wait $!"#)
                .arg(&pids)
                .arg("curl")
                .args(request_args(&req, &dir.path().join("body")));

            let accepted = tokio::spawn(async move { listener.accept().await.unwrap().0 });
            match run(latchkey, &req).await {
                Err(HttpError::Timeout { .. }) => {}
                other => panic!("expected the request to time out, got {other:?}"),
            }
            let mut connection = accepted.await.unwrap();
            let pid = |of: &str| -> libc::pid_t {
                let file = pids.with_extension(of);
                std::fs::read_to_string(&file)
                    .unwrap_or_else(|e| panic!("{}: {e}", file.display()))
                    .trim()
                    .parse()
                    .unwrap()
            };
            let (latchkey, curl) = (pid("latchkey"), pid("curl"));
            assert_ne!(latchkey, curl);

            let mut rest = Vec::new();
            let closed =
                tokio::time::timeout(Duration::from_secs(20), connection.read_to_end(&mut rest))
                    .await;
            assert!(
                closed.is_ok(),
                "curl {curl} still held the connection 20s after the request timed out"
            );

            let alive = |pid: libc::pid_t| {
                rustix::process::Pid::from_raw(pid)
                    .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
            };
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while alive(latchkey) || alive(curl) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "still running 20s after the request timed out: latchkey {latchkey} \
                     alive={}, curl {curl} alive={}",
                    alive(latchkey),
                    alive(curl),
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        #[test]
        fn parses_simple_header_block() {
            let dump = "HTTP/2 200\r\ncontent-type: application/json\r\nx-ratelimit-remaining: 4999\r\n\r\n";
            let (status, headers) = parse_header_block(dump).unwrap();
            assert_eq!(status, 200);
            assert_eq!(headers.get("content-type").unwrap(), "application/json");
            assert_eq!(headers.get("x-ratelimit-remaining").unwrap(), "4999");
        }

        #[test]
        fn keeps_last_block_after_continue() {
            let dump = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nlink: <next>; rel=\"next\"\r\n\r\n";
            let (status, headers) = parse_header_block(dump).unwrap();
            assert_eq!(status, 200);
            assert!(headers.get("link").unwrap().contains("rel=\"next\""));
        }
    }
}

/// Stable filename a request maps to in the playback root. Used both by
/// `latchkey_curl` (to look up fixtures) and by per-provider synthesizers
/// (to write them). Format: `<METHOD>-<blake3-prefix>.json`. The blake3
/// digest folds in the canonicalized URL, the headers (other than ones
/// latchkey injects), and the body — so two POSTs to the same endpoint
/// with different payloads land in different files.
pub fn fixture_key(req: &HttpRequest) -> String {
    let mut h = blake3::Hasher::new();
    h.update(req.method.as_str().as_bytes());
    h.update(b"\n");
    h.update(canonical_url(&req.url).as_bytes());
    h.update(b"\n");
    for (k, v) in &req.headers {
        h.update(k.to_ascii_lowercase().as_bytes());
        h.update(b": ");
        h.update(v.as_bytes());
        h.update(b"\n");
    }
    h.update(b"\n");
    if let Some(body) = &req.body {
        h.update(body);
    }
    let digest = h.finalize();
    // 32 hex chars (128 bits) — plenty to avoid collisions in any
    // realistic fixture set, short enough to read in a directory listing.
    let hex: String = digest
        .as_bytes()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("{}-{hex}.json", req.method.as_str())
}

/// Percent-encode a path segment or query value: every byte but RFC
/// 3986's unreserved ones, as `%XX`.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Canonicalize a URL for fixture-key hashing: sort query parameters by
/// key. Order shouldn't change a server's response, but client code may
/// emit params in different orders across versions; canonicalizing keeps
/// fixtures stable.
fn canonical_url(url: &str) -> String {
    let Some((base, query)) = url.split_once('?') else {
        return url.to_string();
    };
    if query.is_empty() {
        return base.to_string();
    }
    let mut params: Vec<(&str, &str)> = query
        .split('&')
        .map(|p| p.split_once('=').unwrap_or((p, "")))
        .collect();
    params.sort_by(|a, b| a.0.cmp(b.0).then(a.1.cmp(b.1)));
    let rebuilt = params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    format!("{base}?{rebuilt}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::{self, Playback};

    /// latchkey exits 1 for every error of its own, so only its refusal
    /// to send counts as a credential problem. A gateway that could not
    /// be reached is not one, though it exits 1 the same way.
    #[test]
    fn only_latchkeys_refusals_to_send_are_a_refused_credential() {
        let curl = |stderr: &str| {
            HttpError::curl_exit(
                HttpService::Slack,
                "https://slack.com/api/auth.test",
                1,
                stderr,
            )
        };
        for refused in [
            "Error: No service matches URL: https://slack.com/api/auth.test",
            "Error: No credentials found for slack.\nRun 'latchkey auth browser slack' first.",
            "Error: Credentials for slack are expired.\nRun 'latchkey auth browser slack'.",
        ] {
            assert_eq!(
                curl(refused).upstream(),
                Some(Upstream::CredentialRefused),
                "{refused}"
            );
        }
        assert_eq!(curl("Error: Upstream request failed.").upstream(), None);
        let unreachable = HttpError::curl_exit(
            HttpService::Slack,
            "https://slack.com/api/auth.test",
            7,
            "curl: (7) Failed to connect",
        );
        assert_eq!(unreachable.upstream(), Some(Upstream::Unavailable));
    }

    /// latchkey's own words for each failure, as `latchkey curl` 3.25
    /// prints them (`errorMessages.js`, `keychain.js`, `cli.js`), and the
    /// one decision each comes to. Every latchkey failure exits 1, so the
    /// exit cannot tell a refused credential from a keychain prompt nobody
    /// answered; each provider read it as a refused credential, and told
    /// the person to sign in again.
    #[test]
    fn each_failure_is_judged_once_by_what_latchkey_said() {
        let url = "https://discord.com/api/v9/users/@me";
        let curl =
            |exit: i32, stderr: &str| HttpError::curl_exit(HttpService::Discord, url, exit, stderr);
        let sign_in = [
            "Error: No credentials found for discord.\nRun 'latchkey auth browser discord' or \
             'latchkey auth set discord' first.",
            "Error: No credentials found for discord (account 'picard').\nRun 'latchkey \
             --account picard auth browser discord' or 'latchkey --account picard auth set \
             discord' first.",
            "Error: Credentials for discord are expired.\nRun 'latchkey auth browser discord' or \
             'latchkey auth set discord' to refresh them.",
            "Error: No service matches URL: https://discord.com/api/v9/users/@me",
            "Error: Service 'discord' has no credentials stored for account 'picard'.",
        ];
        for said in sign_in {
            let e = curl(1, said);
            assert_eq!(e.what_failed(), WhatFailed::Credential, "{said}");
            assert_eq!(e.upstream(), Some(Upstream::CredentialRefused), "{said}");
        }
        let latchkey = [
            "Error: Could not access the system keyring within 30 seconds \u{2014} it may be \
             locked or unavailable.",
            "No encryption key available.\n\nLatchkey needs an encryption key to store \
             credentials securely.",
            "Error: The encryption key was lost from the system keychain and encrypted data \
             already exists.",
            "Error: Failed to reach latchkey gateway at http://127.0.0.1:1989/latchkey: fetch \
             failed",
            "Multiple accounts are stored for service 'discord': picard, riker. Specify which \
             one to use with --account.",
            "file:///latchkey/dist/src/cli.js:93\n    throw error;\n    ^\nTypeError: fetch failed",
        ];
        for said in latchkey {
            let e = curl(1, said);
            assert_eq!(e.what_failed(), WhatFailed::Latchkey, "{said}");
            assert_ne!(e.upstream(), Some(Upstream::CredentialRefused), "{said}");
        }
        assert_eq!(
            CurlFailure::classify(1, latchkey[0]),
            CurlFailure::Keychain,
            "a keychain prompt that timed out"
        );
        let spawn = HttpError::Spawn {
            service: HttpService::Discord,
            message: "no bundled runtime for latchkey".into(),
        };
        assert_eq!(spawn.what_failed(), WhatFailed::Latchkey);

        // The service did not answer this one request; it is retried.
        let unanswered = curl(7, "curl: (7) Failed to connect to discord.com port 443");
        assert_eq!(unanswered.what_failed(), WhatFailed::Request);
        assert_eq!(unanswered.upstream(), Some(Upstream::Unavailable));
        // The same every time: an error status curl was told to fail on,
        // a certificate it will not trust, latchkey's permissions.
        for (exit, said) in [
            (22, "curl: (22) The requested URL returned error: 404"),
            (
                60,
                "curl: (60) SSL certificate problem: unable to get local issuer certificate",
            ),
            (126, "Error: Request not permitted."),
        ] {
            let e = curl(exit, said);
            assert_eq!(e.what_failed(), WhatFailed::Request, "{said}");
            assert_ne!(e.upstream(), Some(Upstream::Unavailable), "{said}");
            assert_ne!(e.upstream(), Some(Upstream::CredentialRefused), "{said}");
        }

        let gave_up = HttpError::GaveUp {
            service: HttpService::Discord,
            url: ShownUrl::new(HttpService::Discord, url),
            reason: "5 sequential failed requests".into(),
            last_status: Some(503),
        };
        assert_eq!(gave_up.what_failed(), WhatFailed::Service);
    }

    /// Google Calendar's one listing died on curl exit 16 (HTTP/2 framing)
    /// over a phone link and was never asked again: only a short list of
    /// exits was retried, and every other one was final.
    #[test]
    fn a_connection_that_died_is_retried_whatever_exit_curl_gave_it() {
        let upstream = |exit: i32| {
            HttpError::curl_exit(
                HttpService::GoogleCalendar,
                "https://www.googleapis.com/calendar/v3/users/me/calendarList",
                exit,
                &format!("curl: ({exit}) said so"),
            )
            .upstream()
        };
        for exit in [5, 6, 7, 16, 18, 28, 35, 52, 55, 56, 92, 95] {
            assert_eq!(upstream(exit), Some(Upstream::Unavailable), "exit {exit}");
        }
        // The same every time it is asked, so waiting cannot mend it.
        for exit in [3, 23, 26, 27, 47, 60, 63, 77] {
            assert_eq!(upstream(exit), None, "exit {exit}");
        }
    }

    /// latchkey's own message is what a failed request says, after the
    /// URL it was asked for without its query.
    #[test]
    fn a_curl_failure_says_what_latchkey_said() {
        let e = HttpError::curl_exit(
            HttpService::Notion,
            "https://s3.test/f.pdf?X-Amz-Signature=s3cret",
            1,
            "Error: No credentials found for notion.",
        );
        assert_eq!(
            e.to_string(),
            "notion: latchkey curl exit 1 (https://s3.test/f.pdf): \
             Error: No credentials found for notion."
        );
        assert_eq!(e.upstream(), Some(Upstream::CredentialRefused));
    }

    /// A URL is stored and printed without what signs it: the query,
    /// user info, a fragment, and the signed end of a YoLink path.
    #[test]
    fn a_shown_url_keeps_scheme_host_and_path_only() {
        let shown = |service, url: &str| ShownUrl::new(service, url).to_string();
        assert_eq!(
            shown(
                HttpService::Notion,
                "https://prod-files-secure.s3.us-west-2.amazonaws.com/a/b/file.pdf\
                 ?X-Amz-Signature=deadbeef&X-Amz-Credential=AKIA"
            ),
            "https://prod-files-secure.s3.us-west-2.amazonaws.com/a/b/file.pdf"
        );
        assert_eq!(
            shown(HttpService::Caldav, "https://picard:tea@dav.test/cal/#frag"),
            "https://dav.test/cal/"
        );
        assert_eq!(
            shown(
                HttpService::Yolink,
                "https://us.yosmart.com/download/ncc1701/c2lnbmF0dXJl?start=1&end=2"
            ),
            "https://us.yosmart.com/download/ncc1701/…"
        );
        assert_eq!(shown(HttpService::Slack, "api_key=s3cret"), "(not a URL)");
        assert_eq!(
            shown(HttpService::Slack, "https://slack.com"),
            "https://slack.com"
        );
    }

    /// A refusal, a give-up and a timeout print the shown URL, never the
    /// query a presigned link carries.
    #[test]
    fn no_error_prints_the_query() {
        let req = HttpRequest::get(
            HttpService::GoogleDrive,
            "https://docs.google.com/export?id=1&X-Amz-Signature=s3cret",
        );
        for e in [
            HttpError::Timeout {
                service: req.service,
                url: ShownUrl::of(&req),
                timeout_ms: 1,
            },
            HttpError::NotPermitted {
                service: req.service,
                url: ShownUrl::of(&req),
                message: "Error: Request not permitted.".into(),
            },
            HttpError::curl_exit(req.service, &req.url, 28, ""),
        ] {
            assert!(!e.to_string().contains("s3cret"), "{e}");
        }
    }

    #[test]
    fn fixture_key_is_stable_under_query_param_order() {
        let a = HttpRequest::get(
            HttpService::Slack,
            "https://slack.com/api/conversations.history?channel=C1&limit=100",
        );
        let b = HttpRequest::get(
            HttpService::Slack,
            "https://slack.com/api/conversations.history?limit=100&channel=C1",
        );
        assert_eq!(fixture_key(&a), fixture_key(&b));
    }

    #[test]
    fn fixture_key_distinguishes_methods() {
        let g = HttpRequest::get(HttpService::Notion, "https://api.notion.com/v1/search");
        let p = HttpRequest::post_json(
            HttpService::Notion,
            "https://api.notion.com/v1/search",
            b"{}".to_vec(),
        );
        assert_ne!(fixture_key(&g), fixture_key(&p));
    }

    #[test]
    fn fixture_key_distinguishes_post_bodies() {
        let a = HttpRequest::post_json(
            HttpService::Notion,
            "https://api.notion.com/v1/search",
            b"{\"q\":\"a\"}".to_vec(),
        );
        let b = HttpRequest::post_json(
            HttpService::Notion,
            "https://api.notion.com/v1/search",
            b"{\"q\":\"b\"}".to_vec(),
        );
        assert_ne!(fixture_key(&a), fixture_key(&b));
    }

    /// latchkey's answer when its permissions refuse a request: a 403
    /// from the gateway, exit 126 from a local latchkey. Both read as the
    /// service refusing the credential, so the advice was to sign in
    /// again, which cannot help; granting the permission does.
    #[tokio::test]
    async fn a_request_latchkey_does_not_permit_is_its_own_failure() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://www.googleapis.com/calendar/v3/users/me/calendarList";
        let req = HttpRequest::get(HttpService::GoogleCalendar, url);
        let answer = |status: u16, body: &str| HttpResponse {
            status,
            headers: BTreeMap::from([("content-type".into(), "application/json".into())]),
            body: body.as_bytes().to_vec(),
            duration_ms: 0,
        };
        let tape = |resp: &HttpResponse| {
            let at = dir.path().join(HttpService::GoogleCalendar.as_str());
            std::fs::create_dir_all(&at).unwrap();
            std::fs::write(
                at.join(fixture_key(&req)),
                serde_json::to_vec(resp).unwrap(),
            )
            .unwrap();
        };

        tape(&answer(
            403,
            r#"{"error":"Error: Request not permitted.","latchkeyError":true}"#,
        ));
        let err = playback::scope(dir.path(), latchkey_curl(&req))
            .await
            .unwrap_err();
        assert_eq!(err.upstream(), Some(Upstream::NotPermitted), "{err}");

        // The service's own 403 is the caller's to read.
        tape(&answer(
            403,
            r#"{"error":{"code":403,"message":"Forbidden"}}"#,
        ));
        let got = playback::scope(dir.path(), latchkey_curl(&req))
            .await
            .unwrap();
        assert_eq!(got.status, 403);

        let local = HttpError::curl_exit(
            HttpService::GoogleCalendar,
            url,
            126,
            "Error: Request not permitted.",
        );
        assert_eq!(local.upstream(), Some(Upstream::NotPermitted));
    }

    #[tokio::test]
    async fn playback_miss_returns_named_error() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        let err = playback::scope(dir.path(), latchkey_curl(&req))
            .await
            .unwrap_err();
        match err {
            HttpError::PlaybackMiss(msg) => assert!(msg.contains("auth.test"), "{msg}"),
            other => panic!("expected PlaybackMiss, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn playback_round_trips_a_synthetic_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        let key = fixture_key(&req);
        let provider_dir = dir.path().join("slack");
        std::fs::create_dir_all(&provider_dir).unwrap();
        let response = HttpResponse {
            status: 200,
            headers: {
                let mut h = BTreeMap::new();
                h.insert("content-type".into(), "application/json".into());
                h
            },
            body: br#"{"ok":true,"team":"Test"}"#.to_vec(),
            duration_ms: 0,
        };
        std::fs::write(
            provider_dir.join(&key),
            serde_json::to_vec(&response).unwrap(),
        )
        .unwrap();
        let got = playback::scope(dir.path(), latchkey_curl(&req))
            .await
            .unwrap();
        assert_eq!(got.status, 200);
        assert_eq!(got.header("content-type"), Some("application/json"));
        assert_eq!(got.body_str(), r#"{"ok":true,"team":"Test"}"#);
    }

    #[test]
    fn parse_retry_after_handles_seconds_and_garbage() {
        assert_eq!(parse_retry_after(Some("7")), Some(Duration::from_secs(7)));
        assert_eq!(
            parse_retry_after(Some("  12 ")),
            Some(Duration::from_secs(12))
        );
        // Capped at MAX_RETRY_AFTER.
        assert_eq!(parse_retry_after(Some("100000")), Some(MAX_RETRY_AFTER));
        assert_eq!(parse_retry_after(None), None);
        assert_eq!(parse_retry_after(Some("soon")), None);
    }

    #[test]
    fn default_retryability_classifies_status() {
        let mk = |status: u16, ra: Option<&str>| {
            let mut headers = BTreeMap::new();
            if let Some(v) = ra {
                headers.insert("retry-after".to_string(), v.to_string());
            }
            HttpResponse {
                status,
                headers,
                body: Vec::new(),
                duration_ms: 0,
            }
        };
        assert_eq!(default_retryability(&mk(200, None)), Retryability::Accept);
        assert_eq!(default_retryability(&mk(404, None)), Retryability::Accept);
        assert_eq!(
            default_retryability(&mk(429, Some("5"))),
            Retryability::Retry {
                retry_after: Some(Duration::from_secs(5))
            }
        );
        assert_eq!(
            default_retryability(&mk(503, None)),
            Retryability::Retry { retry_after: None }
        );
        for status in [500, 509, 512, 520, 599] {
            assert_eq!(
                default_retryability(&mk(status, None)),
                Retryability::Unexpected,
                "{status}"
            );
        }
        for status in [400, 401, 403, 409, 422, 501, 505, 506, 507, 508, 510, 511] {
            assert_eq!(
                default_retryability(&mk(status, None)),
                Retryability::Accept,
                "{status}"
            );
        }
    }

    #[test]
    fn a_json_api_sends_again_an_answer_that_is_not_json() {
        let mk = |status: u16, body: &str| HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: body.as_bytes().to_vec(),
            duration_ms: 0,
        };
        assert_eq!(
            json_api_retryability(&mk(200, "<!DOCTYPE html><html>502 Bad Gateway</html>")),
            Retryability::Unexpected
        );
        assert_eq!(
            json_api_retryability(&mk(200, r#"{"ok":true}"#)),
            Retryability::Accept
        );
        assert_eq!(json_api_retryability(&mk(204, "")), Retryability::Accept);
        assert_eq!(
            json_api_retryability(&mk(404, "<html>Not Found</html>")),
            Retryability::Accept,
            "a 4xx is the caller's whatever its body"
        );
    }

    #[test]
    fn a_jittered_wait_is_between_half_and_all_of_it() {
        let d = Duration::from_secs(4);
        for _ in 0..100 {
            let w = jittered(d);
            assert!(w >= d / 2 && w <= d, "{w:?}");
        }
    }

    /// Answers every request with `status` until the classifier has seen
    /// it `times` times, then with 200, by rewriting the tape inside the
    /// classifier, which runs before the next send.
    fn answer_then_ok(
        dir: &std::path::Path,
        req: &HttpRequest,
        status: u16,
        times: usize,
    ) -> impl Fn(&HttpResponse) -> Retryability {
        let tape = dir.join("slack").join(fixture_key(req));
        std::fs::create_dir_all(tape.parent().unwrap()).unwrap();
        let write = move |status: u16| {
            let resp = HttpResponse {
                status,
                headers: BTreeMap::new(),
                body: b"{}".to_vec(),
                duration_ms: 0,
            };
            std::fs::write(&tape, serde_json::to_vec(&resp).unwrap()).unwrap();
        };
        write(status);
        let seen = std::sync::atomic::AtomicUsize::new(0);
        move |resp: &HttpResponse| {
            if resp.status == status
                && seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 >= times
            {
                write(200);
            }
            default_retryability(resp)
        }
    }

    async fn send_counted(
        dir: &std::path::Path,
        req: &HttpRequest,
        guard: std::sync::Arc<crate::retry::RetryGuard>,
        classify: impl Fn(&HttpResponse) -> Retryability,
        asked: playback::Asked,
    ) -> (Result<HttpResponse, HttpError>, usize) {
        let playback = playback::Playback::at(dir).asked(asked.clone());
        let outcome = playback::scope(
            playback,
            crate::retry::scope(guard, latchkey_curl_classified(req, classify)),
        )
        .await;
        (outcome, asked.count("auth.test"))
    }

    fn fast_guard(stop: datalib_etl::stop::StopFlag) -> std::sync::Arc<crate::retry::RetryGuard> {
        let fast = Duration::from_millis(1);
        crate::retry::RetryGuard::new(Duration::from_secs(3600), 100, fast, fast, stop)
    }

    /// A v0.58.0 Linear run met one HTTP 500 on a page and failed that page
    /// at once. One 500 is now sent again, and the next answer is the one
    /// the caller gets.
    #[tokio::test]
    async fn a_single_500_is_sent_again_and_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        let classify = answer_then_ok(dir.path(), &req, 500, 1);
        let guard = fast_guard(datalib_etl::stop::StopFlag::default());
        let (outcome, sends) = send_counted(
            dir.path(),
            &req,
            guard.clone(),
            classify,
            Default::default(),
        )
        .await;
        assert_eq!(outcome.unwrap().status, 200);
        assert_eq!(sends, 2);
        assert_eq!(
            guard.budget().sequential_failures,
            0,
            "an unexpected answer does not count toward the guard's limits"
        );
    }

    /// A 500 that does not go away is handed back after the limit as the
    /// 500 itself, as it was before it was retried, so its caller records
    /// the same problem.
    #[tokio::test]
    async fn a_persistent_500_is_handed_back_after_its_retries() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        let classify = answer_then_ok(dir.path(), &req, 500, usize::MAX);
        let stop = datalib_etl::stop::StopFlag::new();
        let (outcome, sends) = send_counted(
            dir.path(),
            &req,
            fast_guard(stop.clone()),
            classify,
            Default::default(),
        )
        .await;
        assert_eq!(outcome.unwrap().status, 500);
        assert_eq!(sends, 1 + UNEXPECTED_RETRIES as usize);
        assert_eq!(stop.gave_up(), None, "the source goes on");
    }

    /// A request with attempts of its own is sent no more often than they
    /// allow.
    #[tokio::test]
    async fn a_requests_own_attempts_bound_its_unexpected_retries() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        let classify = answer_then_ok(dir.path(), &req, 500, usize::MAX);
        let guard = fast_guard(datalib_etl::stop::StopFlag::default());
        let (outcome, sends) = send_counted(
            dir.path(),
            &req.attempts(1),
            guard,
            classify,
            Default::default(),
        )
        .await;
        assert_eq!(outcome.unwrap().status, 500);
        assert_eq!(sends, 1);
    }

    /// A 4xx fails the same way every time: it is handed back at once.
    #[tokio::test]
    async fn a_4xx_is_not_sent_again() {
        for status in [400, 401, 403, 404] {
            let dir = tempfile::tempdir().unwrap();
            let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
            let classify = answer_then_ok(dir.path(), &req, status, usize::MAX);
            let guard = fast_guard(datalib_etl::stop::StopFlag::default());
            let (outcome, sends) =
                send_counted(dir.path(), &req, guard, classify, Default::default()).await;
            assert_eq!(outcome.unwrap().status, status);
            assert_eq!(sends, 1, "{status}");
        }
    }

    /// A stop requested while a request waits to be sent again after a 500
    /// ends the wait at once, as `Interrupted`.
    #[tokio::test]
    async fn a_stop_cuts_an_unexpected_answers_wait_short() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        let classify = answer_then_ok(dir.path(), &req, 500, usize::MAX);
        let stop = datalib_etl::stop::StopFlag::new();
        // A first wait long enough that only the stop can end this test in time.
        let long = Duration::from_secs(600);
        let guard =
            crate::retry::RetryGuard::new(Duration::from_secs(3600), 100, long, long, stop.clone());
        let asked = playback::Asked::default();
        let started = std::time::Instant::now();
        let request = send_counted(dir.path(), &req, guard, classify, asked.clone());
        tokio::pin!(request);
        // Stop once the first send has gone, so the stop lands in the wait.
        let (outcome, sends) = loop {
            tokio::select! {
                done = &mut request => break done,
                _ = tokio::time::sleep(Duration::from_millis(5)) => {
                    if asked.count("auth.test") > 0 {
                        stop.request();
                    }
                }
            }
        };
        assert!(
            matches!(outcome, Err(HttpError::Interrupted { .. })),
            "got {outcome:?}"
        );
        assert_eq!(sends, 1);
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the wait must end on the stop, not run its course"
        );
    }

    /// What the lines come to is only true if a root logging at `info` sees
    /// them: it never makes the per-request `debug` line, and the count must
    /// not depend on it. A played-back request left nothing to count.
    #[test]
    fn a_root_at_info_still_hears_who_a_step_reached() {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::filter::LevelFilter;
        use tracing_subscriber::layer::{Context, SubscriberExt};

        #[derive(Clone, Default)]
        struct Lines(Arc<Mutex<Vec<(String, String)>>>);
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Lines {
            fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
                let mut message = Message(String::new());
                event.record(&mut message);
                self.0
                    .lock()
                    .unwrap()
                    .push((event.metadata().target().to_string(), message.0));
            }
        }

        let lines = Lines::default();
        let subscriber = tracing_subscriber::registry()
            .with(LevelFilter::INFO)
            .with(lines.clone());
        let req = HttpRequest::get(
            HttpService::Slack,
            "https://outbound-test.example/api?token=secret",
        );
        let answer: Result<HttpResponse, HttpError> = Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: b"hello".to_vec(),
            duration_ms: 5,
        });
        tracing::subscriber::with_default(subscriber, || {
            log_attempt(&req, &answer, Duration::from_millis(5), false);
            log_attempt(&req, &answer, Duration::from_millis(5), true);
        });

        let lines = lines.0.lock().unwrap();
        assert_eq!(lines.len(), 1, "{lines:#?}");
        assert_eq!(lines[0].0, "http.outbound");
        assert!(
            lines[0]
                .1
                .starts_with("outbound: 1 request to outbound-test.example: 0 failed"),
            "{lines:#?}"
        );
        assert!(!lines[0].1.contains("secret"), "{lines:#?}");
    }

    /// The wait the retry loop sleeps after one 429, as it logs it; the
    /// layer that reads it stops the request then, so nothing sleeps.
    async fn wait_after_one_429(classify: fn(&HttpResponse) -> Retryability) -> Duration {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::layer::{Context, SubscriberExt};

        struct WaitMs(Option<u64>);
        impl tracing::field::Visit for WaitMs {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                if field.name() == "wait_ms" {
                    self.0 = Some(value);
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        struct StopOnWait {
            waited: Arc<Mutex<Option<u64>>>,
            stop: datalib_etl::stop::StopFlag,
        }
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StopOnWait {
            fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
                let mut wait = WaitMs(None);
                event.record(&mut wait);
                if let Some(ms) = wait.0 {
                    *self.waited.lock().unwrap() = Some(ms);
                    self.stop.request();
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Linear, "https://api.linear.app/graphql");
        let provider_dir = dir.path().join("linear");
        std::fs::create_dir_all(&provider_dir).unwrap();
        let response = HttpResponse {
            status: 429,
            headers: BTreeMap::new(),
            body: Vec::new(),
            duration_ms: 0,
        };
        std::fs::write(
            provider_dir.join(fixture_key(&req)),
            serde_json::to_vec(&response).unwrap(),
        )
        .unwrap();
        let stop = datalib_etl::stop::StopFlag::default();
        let waited = Arc::new(Mutex::new(None));
        let _subscriber =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(StopOnWait {
                waited: waited.clone(),
                stop: stop.clone(),
            }));
        let guard = crate::retry::RetryGuard::new(
            Duration::from_secs(3600),
            3,
            Duration::from_millis(1),
            Duration::from_millis(1),
            stop,
        );
        let outcome = playback::scope(
            dir.path(),
            crate::retry::scope(guard, latchkey_curl_classified(&req, classify)),
        )
        .await;
        assert!(
            matches!(outcome, Err(HttpError::Interrupted { .. })),
            "{outcome:?}"
        );
        let ms = waited.lock().unwrap().expect("the loop logged its wait");
        Duration::from_millis(ms)
    }

    /// A wait a classifier names is capped at ten minutes unless it asks
    /// for the wait uncapped, as Linear's does: a refusal that asked for an
    /// hour was otherwise retried after ten minutes into another refusal.
    #[tokio::test]
    async fn only_an_uncapped_wait_is_slept_past_the_cap() {
        let hour = Duration::from_secs(3600);
        assert_eq!(
            wait_after_one_429(|_| Retryability::Retry {
                retry_after: Some(Duration::from_secs(3600))
            })
            .await,
            MAX_RETRY_AFTER
        );
        assert_eq!(
            wait_after_one_429(|_| Retryability::RetryAfterUncapped(Duration::from_secs(3600)))
                .await,
            hour
        );
    }

    /// A playback fixture that always returns 429 should be retried until
    /// the ambient guard's sequential-failure limit trips, then surface as
    /// `GaveUp`. Uses near-zero backoff so the test is fast.
    #[tokio::test]
    async fn retries_429_then_gives_up_per_guard() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        let key = fixture_key(&req);
        let provider_dir = dir.path().join("slack");
        std::fs::create_dir_all(&provider_dir).unwrap();
        let response = HttpResponse {
            status: 429,
            headers: BTreeMap::new(),
            body: b"slow down".to_vec(),
            duration_ms: 0,
        };
        std::fs::write(
            provider_dir.join(&key),
            serde_json::to_vec(&response).unwrap(),
        )
        .unwrap();

        let fast = Duration::from_millis(1);
        let guard = crate::retry::RetryGuard::new(
            Duration::from_secs(3600),
            3,
            fast,
            fast,
            datalib_etl::stop::StopFlag::default(),
        );
        let err = playback::scope(
            dir.path(),
            crate::retry::scope(guard, async { latchkey_curl(&req).await }),
        )
        .await
        .unwrap_err();
        match err {
            HttpError::GaveUp { reason, .. } => {
                assert!(reason.contains("sequential failed requests"), "{reason}");
                assert!(reason.contains("HTTP 429"), "{reason}");
            }
            other => panic!("expected GaveUp, got {other:?}"),
        }
    }

    /// A laptop waking from sleep has no DNS for a few seconds, and curl
    /// says exit 6. That failed the request at once, so a source failed
    /// each of its units in turn and still ended `succeeded`. It is
    /// retried now, and succeeds once the network comes back.
    #[tokio::test]
    async fn a_host_that_does_not_resolve_yet_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        ok_fixture(dir.path(), &req);
        let offline = dir.path().join("offline");
        std::fs::write(&offline, "").unwrap();

        let stop = datalib_etl::stop::StopFlag::new();
        let fast = Duration::from_millis(1);
        let guard = crate::retry::RetryGuard::new(Duration::from_secs(3600), 100, fast, fast, stop);
        let back = offline.clone();
        let answer = playback::scope(
            playback::Playback::at(dir.path()).offline(&offline),
            crate::retry::scope(guard.clone(), async {
                let request = latchkey_curl(&req);
                tokio::pin!(request);
                // Back online once the request has failed at least once.
                loop {
                    tokio::select! {
                        answer = &mut request => break answer,
                        _ = tokio::time::sleep(Duration::from_millis(5)) => {
                            if guard.budget().sequential_failures > 0 {
                                let _ = std::fs::remove_file(&back);
                            }
                        }
                    }
                }
            }),
        )
        .await;
        assert_eq!(answer.unwrap().status, 200);
    }

    /// When the guard gives up, the whole source stops, not only the
    /// request that tripped it: every other unit would meet the same dead
    /// network, fail on its first request, and the run would still end
    /// `succeeded`. The stop says why, so the step ends `incomplete`.
    #[tokio::test]
    async fn a_give_up_stops_the_source_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        ok_fixture(dir.path(), &req);
        let offline = dir.path().join("offline");
        std::fs::write(&offline, "").unwrap();

        let stop = datalib_etl::stop::StopFlag::new();
        let fast = Duration::from_millis(1);
        let guard =
            crate::retry::RetryGuard::new(Duration::from_secs(3600), 3, fast, fast, stop.clone());
        let playback = playback::Playback::at(dir.path()).offline(&offline);
        let (first, second) = playback::scope(
            playback,
            crate::retry::scope(guard, async {
                let first = latchkey_curl(&req).await;
                // Back online: the source has stopped all the same.
                std::fs::remove_file(&offline).unwrap();
                (first, latchkey_curl(&req).await)
            }),
        )
        .await;
        assert!(
            matches!(first, Err(HttpError::GaveUp { .. })),
            "the request that gave up fails as itself, for its caller to report; got {first:?}"
        );
        let why = stop.gave_up().expect("the next request stopped the source");
        assert!(why.contains("gave up on slack"), "{why}");
        assert!(why.contains("Could not resolve host"), "{why}");
        assert!(
            matches!(second, Err(HttpError::Interrupted { .. })),
            "no request leaves after a give-up; got {second:?}"
        );
    }

    /// One Discord file whose link broke every time held the whole
    /// download for the guard's thirty minutes, and then the source gave
    /// up on every file after it. A request with attempts of its own is
    /// handed back as its failure once they are used, the source goes on,
    /// and the failures still count toward the source's streak.
    #[tokio::test]
    async fn a_request_that_fails_alone_is_handed_back_after_its_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        ok_fixture(dir.path(), &req);
        let offline = dir.path().join("offline");
        std::fs::write(&offline, "").unwrap();

        let stop = datalib_etl::stop::StopFlag::new();
        let fast = Duration::from_millis(1);
        let guard =
            crate::retry::RetryGuard::new(Duration::from_secs(3600), 100, fast, fast, stop.clone());
        let playback = playback::Playback::at(dir.path()).offline(&offline);
        let (first, streak, second) = playback::scope(
            playback,
            crate::retry::scope(guard.clone(), async {
                let first = latchkey_curl(&req.clone().attempts(3)).await;
                let streak = guard.budget().sequential_failures;
                std::fs::remove_file(&offline).unwrap();
                (first, streak, latchkey_curl(&req).await)
            }),
        )
        .await;
        assert!(
            matches!(first, Err(HttpError::Curl { .. })),
            "handed back as its own failure, not a give-up; got {first:?}"
        );
        assert_eq!(streak, 3, "each attempt counts toward the source's streak");
        assert_eq!(stop.gave_up(), None, "the source did not give up");
        assert_eq!(second.unwrap().status, 200, "the next request still goes");
    }

    /// A rate limit is about the service, not the request: it does not use
    /// up a request's own attempts, and the guard alone decides.
    #[tokio::test]
    async fn a_rate_limit_does_not_use_up_a_requests_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        always_429(dir.path(), &req);
        let fast = Duration::from_millis(1);
        let guard = crate::retry::RetryGuard::new(
            Duration::from_secs(3600),
            5,
            fast,
            fast,
            datalib_etl::stop::StopFlag::default(),
        );
        let err = playback::scope(
            dir.path(),
            crate::retry::scope(guard, async {
                latchkey_curl(&req.clone().attempts(2)).await
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, HttpError::GaveUp { .. }), "got {err:?}");
    }

    /// A request that fails for good (here a tape with no answer) is not
    /// progress: it used to reset the no-progress clock, so a source whose
    /// every request failed that way never ran out of time.
    #[tokio::test]
    async fn a_terminal_failure_is_not_progress() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        let fast = Duration::from_millis(1);
        let guard = crate::retry::RetryGuard::new(
            Duration::from_secs(3600),
            100,
            fast,
            fast,
            datalib_etl::stop::StopFlag::default(),
        );
        let before = guard.budget().time_without_progress;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let err = playback::scope(
            dir.path(),
            crate::retry::scope(guard.clone(), async { latchkey_curl(&req).await }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, HttpError::PlaybackMiss(_)), "got {err:?}");
        assert!(
            guard.budget().time_without_progress > before + Duration::from_millis(15),
            "the clock kept running"
        );
    }

    fn always_429(dir: &std::path::Path, req: &HttpRequest) {
        let provider_dir = dir.join("slack");
        std::fs::create_dir_all(&provider_dir).unwrap();
        let response = HttpResponse {
            status: 429,
            headers: BTreeMap::new(),
            body: b"slow down".to_vec(),
            duration_ms: 0,
        };
        std::fs::write(
            provider_dir.join(fixture_key(req)),
            serde_json::to_vec(&response).unwrap(),
        )
        .unwrap();
    }

    /// A stop requested while a request sits in its backoff ends the wait
    /// at once, as `Interrupted` — a rate-limited provider's minute-long
    /// backoff is otherwise exactly what eats the step's grace.
    #[tokio::test]
    async fn a_stop_cuts_a_backoff_short() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        always_429(dir.path(), &req);

        let stop = datalib_etl::stop::StopFlag::new();
        // A backoff long enough that only the stop can end this test in time.
        let long = Duration::from_secs(600);
        let guard =
            crate::retry::RetryGuard::new(Duration::from_secs(3600), 100, long, long, stop.clone());
        let stopper = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            stopper.request();
        });
        let started = std::time::Instant::now();
        let err = playback::scope(
            dir.path(),
            crate::retry::scope(guard, async { latchkey_curl(&req).await }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, HttpError::Interrupted { .. }), "got {err:?}");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the backoff must end on the stop, not run its course"
        );
    }

    fn ok_fixture(dir: &std::path::Path, req: &HttpRequest) {
        let provider_dir = dir.join("slack");
        std::fs::create_dir_all(&provider_dir).unwrap();
        let response = HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: b"{}".to_vec(),
            duration_ms: 0,
        };
        std::fs::write(
            provider_dir.join(fixture_key(req)),
            serde_json::to_vec(&response).unwrap(),
        )
        .unwrap();
    }

    /// A held tape answers nothing until the hold file is gone, then
    /// answers at once.
    #[tokio::test]
    async fn a_hold_file_parks_a_replayed_request_until_removed() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        ok_fixture(dir.path(), &req);
        let hold = dir.path().join("hold");
        std::fs::write(&hold, b"").unwrap();

        let fast = Duration::from_millis(1);
        let guard = crate::retry::RetryGuard::new(
            Duration::from_secs(3600),
            3,
            fast,
            fast,
            datalib_etl::stop::StopFlag::default(),
        );
        let releaser = hold.clone();
        let released_at = std::sync::Arc::new(std::sync::Mutex::new(None));
        let stamp = released_at.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            *stamp.lock().unwrap() = Some(std::time::Instant::now());
            std::fs::remove_file(&releaser).unwrap();
        });
        let resp = playback::scope(
            Playback::at(dir.path()).hold(&hold),
            crate::retry::scope(guard, async { latchkey_curl(&req).await }),
        )
        .await
        .unwrap();
        assert_eq!(resp.status, 200);
        let released = released_at.lock().unwrap().expect("the release ran first");
        assert!(
            released.elapsed() < Duration::from_secs(5),
            "the answer must follow the release, not a timer"
        );
    }

    /// A source's requests wait for one of its slots, however many its
    /// download starts at once: Google Drive's nested fan-out had 31
    /// `latchkey curl` processes out together, 1.7 GB between them.
    #[tokio::test]
    async fn a_source_has_no_more_requests_out_than_its_slots() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        ok_fixture(dir.path(), &req);
        let hold = dir.path().join("hold");
        std::fs::write(&hold, b"").unwrap();

        let fast = Duration::from_millis(1);
        let guard = crate::retry::RetryGuard::new_with_requests_at_once(
            Duration::from_secs(3600),
            3,
            fast,
            fast,
            2,
            datalib_etl::stop::StopFlag::default(),
        );
        let metrics = datalib_etl::download_metrics::DownloadMetrics::new();
        let calls = futures::future::join_all((0..5).map(|_| latchkey_curl(&req)));
        let watch = async {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while metrics.api_requests() < 2 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "two requests never reached the held tape"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let out_while_held = metrics.api_requests();
            std::fs::remove_file(&hold).unwrap();
            out_while_held
        };
        let (answers, out_while_held) = playback::scope(
            Playback::at(dir.path()).hold(&hold),
            crate::retry::scope(
                guard,
                datalib_etl::download_metrics::scope(metrics.clone(), async {
                    tokio::join!(calls, watch)
                }),
            ),
        )
        .await;
        assert_eq!(out_while_held, 2, "only the two slots' requests went out");
        assert!(answers.iter().all(|a| a.as_ref().unwrap().status == 200));
        assert_eq!(metrics.api_requests(), 5, "the rest went once a slot freed");
    }

    /// A stop while the tape is held ends the wait as `Interrupted`, so a
    /// held step still stops in its grace.
    #[tokio::test]
    async fn a_stop_ends_a_hold() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        ok_fixture(dir.path(), &req);
        let hold = dir.path().join("hold");
        std::fs::write(&hold, b"").unwrap();

        let stop = datalib_etl::stop::StopFlag::new();
        let fast = Duration::from_millis(1);
        let guard =
            crate::retry::RetryGuard::new(Duration::from_secs(3600), 3, fast, fast, stop.clone());
        let stopper = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stopper.request();
        });
        let err = playback::scope(
            Playback::at(dir.path()).hold(&hold),
            crate::retry::scope(guard, async { latchkey_curl(&req).await }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, HttpError::Interrupted { .. }), "got {err:?}");
        assert!(
            hold.exists(),
            "the hold was never released; only the stop ended the wait"
        );
    }

    /// Once the process has sealed, the after-seal hold holds a request
    /// exactly like the plain one. The streaming e2e relies on it to keep
    /// a download in flight after its first checkpoint.
    #[tokio::test]
    async fn a_sealed_hold_parks_a_request_once_a_checkpoint_has_landed() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        ok_fixture(dir.path(), &req);
        let hold = dir.path().join("hold");
        std::fs::write(&hold, b"").unwrap();
        datalib_etl::raw_store::record_seal();

        let fast = Duration::from_millis(1);
        let guard = crate::retry::RetryGuard::new(
            Duration::from_secs(3600),
            3,
            fast,
            fast,
            datalib_etl::stop::StopFlag::default(),
        );
        let releaser = hold.clone();
        let released_at = std::sync::Arc::new(std::sync::Mutex::new(None));
        let stamp = released_at.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            *stamp.lock().unwrap() = Some(std::time::Instant::now());
            std::fs::remove_file(&releaser).unwrap();
        });
        let resp = playback::scope(
            Playback::at(dir.path()).hold_sealed(&hold),
            crate::retry::scope(guard, async { latchkey_curl(&req).await }),
        )
        .await
        .unwrap();
        assert_eq!(resp.status, 200);
        assert!(
            released_at.lock().unwrap().is_some(),
            "answered while the hold file was still there"
        );
    }

    /// Once stopping, no new request leaves: a page loop that does not
    /// read the flag ends at its next request instead of walking on.
    #[tokio::test]
    async fn no_request_leaves_after_a_stop() {
        let dir = tempfile::tempdir().unwrap();
        let req = HttpRequest::get(HttpService::Slack, "https://slack.com/api/auth.test");
        // No fixture written: a request that left would fail as a playback
        // miss, not as Interrupted.
        let stop = datalib_etl::stop::StopFlag::new();
        stop.request();
        let fast = Duration::from_millis(1);
        let guard = crate::retry::RetryGuard::new(Duration::from_secs(3600), 3, fast, fast, stop);
        let err = playback::scope(
            dir.path(),
            crate::retry::scope(guard, async { latchkey_curl(&req).await }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, HttpError::Interrupted { .. }), "got {err:?}");
    }
}
