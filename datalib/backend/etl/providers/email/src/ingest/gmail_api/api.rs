//! Gmail REST API transport: the handful of endpoints we call, plus the
//! client-side quota throttle.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use tokio::time::Instant;
use tracing::{debug, warn};

use datalib_etl::upstream::Upstream;
use datalib_etl_web::http::{
    json_api_retryability, latchkey_curl_classified, parse_retry_after, percent_encode, HttpError,
    HttpRequest, HttpResponse, HttpService, LatchkeySettings, Retryability,
};

/// Playback key. `HttpService::Gmail.impersonates()` is false — Google
/// does not refuse a request by its TLS fingerprint (JA3), so the API
/// needs no Chrome-impersonating curl.
pub const HTTP_SERVICE: HttpService = HttpService::Gmail;

const BASE: &str = "https://gmail.googleapis.com/gmail/v1/users";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Quota unit costs, from Google's published per-method table. Used by
/// the throttle to spend the per-minute budget accurately rather than
/// counting requests, which would badly misprice a mixed workload.
/// `messages.get` costs three times as much when it carries the message.
pub const UNITS_MESSAGES_GET_RAW: u32 = 60;
pub const UNITS_MESSAGES_GET_MINIMAL: u32 = 20;
pub const UNITS_MESSAGES_LIST: u32 = 5;
pub const UNITS_HISTORY_LIST: u32 = 2;
pub const UNITS_LABELS_LIST: u32 = 1;
pub const UNITS_GET_PROFILE: u32 = 1;

/// What every request carries: the latchkey identity to send as, and the
/// counter the retry classifier bumps on each rate-limit response so the
/// [`QuotaThrottle`] that created it can read the count.
#[derive(Debug, Clone)]
pub struct Client {
    latchkey: LatchkeySettings,
    rate_limited: Arc<AtomicU64>,
}

/// Fraction of the current ceiling the throttle keeps after a request
/// was rate-limited, and the floor it never goes below (as a fraction
/// of the configured ceiling).
const RATE_LIMIT_CUT: f64 = 0.8;
const RATE_LIMIT_FLOOR: f64 = 0.25;

/// What the bucket holds, in seconds of its rate. Google counts a
/// minute at a time, and any minute may spend what the bucket holds at
/// its start plus a minute's refill: a bucket holding the whole minute
/// lets a run's first minute spend twice the ceiling, and the rate limit
/// that follows cuts the ceiling for the rest of the run.
const BURST_SECONDS: f64 = 10.0;

/// The most a bucket refilling at `units_per_minute` holds.
fn bucket_capacity(units_per_minute: u32) -> f64 {
    f64::from(units_per_minute) * BURST_SECONDS / 60.0
}

/// Client-side quota throttle: a leaky bucket over Gmail's per-user
/// "quota units per minute" limit. Google's own answer is the authority:
/// a request it rate-limits lowers the ceiling for the rest of the run,
/// so a long backfill runs below the real limit instead of bumping
/// into it once a minute.
#[derive(Debug)]
pub struct QuotaThrottle {
    configured_units_per_minute: u32,
    units_per_minute: u32,
    /// Units available right now. Refills continuously, not on a minute
    /// boundary, so a burst at 0:59 can't double-spend at 1:01.
    available: f64,
    last_refill: Instant,
    spent_total: u64,
    /// Rate-limit responses the classifier has counted, shared with every
    /// [`Client`] this throttle minted; `rate_limited_seen` is how many
    /// the throttle has already acted on.
    rate_limited: Arc<AtomicU64>,
    rate_limited_seen: u64,
}

impl QuotaThrottle {
    pub fn new(units_per_minute: u32) -> Self {
        let units = units_per_minute.max(1);
        Self {
            configured_units_per_minute: units,
            units_per_minute: units,
            // Start full: a fresh run should not wait before its first
            // request.
            available: bucket_capacity(units),
            last_refill: Instant::now(),
            spent_total: 0,
            rate_limited: Arc::new(AtomicU64::new(0)),
            rate_limited_seen: 0,
        }
    }

    pub fn client(&self, latchkey: LatchkeySettings) -> Client {
        Client {
            latchkey,
            rate_limited: Arc::clone(&self.rate_limited),
        }
    }

    pub fn spent_total(&self) -> u64 {
        self.spent_total
    }

    pub fn units_per_minute(&self) -> u32 {
        self.units_per_minute
    }

    pub async fn acquire(&mut self, cost: u32) {
        self.absorb_rate_limits();
        // A single request costing more than the bucket holds would never
        // be satisfiable; let it through rather than hang.
        let cost = f64::from(cost).min(bucket_capacity(self.units_per_minute));
        loop {
            self.refill();
            if self.available >= cost {
                self.available -= cost;
                self.spent_total += cost as u64;
                return;
            }
            let seconds = wait_seconds(self.available, cost, self.units_per_minute);
            debug!(
                event = "gmail_quota_wait",
                seconds, cost, "throttling to stay under the per-user quota",
            );
            tokio::time::sleep(Duration::from_secs_f64(seconds.max(0.01))).await;
        }
    }

    /// One cut per rate-limited *request*, however many attempts it took,
    /// and an empty bucket: the request the HTTP layer just retried went
    /// out at the old rate, and the next one must not be another burst.
    fn absorb_rate_limits(&mut self) {
        let seen = self.rate_limited.load(Ordering::Relaxed);
        let hits = seen.saturating_sub(self.rate_limited_seen);
        if hits == 0 {
            return;
        }
        self.rate_limited_seen = seen;
        let floor = f64::from(self.configured_units_per_minute) * RATE_LIMIT_FLOOR;
        let ceiling = (f64::from(self.units_per_minute) * RATE_LIMIT_CUT).max(floor);
        self.units_per_minute = (ceiling.round() as u32).max(1);
        self.available = 0.0;
        self.last_refill = Instant::now();
        warn!(
            event = "gmail_quota_lowered",
            rate_limit_responses = hits,
            units_per_minute = self.units_per_minute,
            configured = self.configured_units_per_minute,
            floor = floor.round() as u32,
            "Google rate-limited {hits} request(s); the client-side ceiling is now {} units/min \
             for the rest of the run (configured {}, floor {}), and the bucket is empty",
            self.units_per_minute,
            self.configured_units_per_minute,
            floor.round() as u32
        );
    }

    fn refill(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        if elapsed <= 0.0 {
            return;
        }
        self.last_refill = now;
        self.available = (self.available + elapsed * f64::from(self.units_per_minute) / 60.0)
            .min(bucket_capacity(self.units_per_minute));
    }
}

fn wait_seconds(available: f64, cost: f64, units_per_minute: u32) -> f64 {
    let deficit = cost - available;
    if deficit <= 0.0 {
        return 0.0;
    }
    deficit * 60.0 / f64::from(units_per_minute.max(1))
}

/// Gmail's rate-limit signal is not one status code. Google answers a
/// per-user overrun with 429 `rateLimitExceeded` *or* 403
/// `userRateLimitExceeded`, and a transient backend failure with 500
/// `backendError`; its guidance for all three is exponential backoff.
/// The default classifier sees only the 429, so the rest are named here.
/// A 403 that is not a rate limit (scope, revoked token) stays terminal —
/// retrying would only delay the message that says how to fix it.
fn gmail_retryability(resp: &HttpResponse) -> Retryability {
    if is_rate_limited(resp) {
        return Retryability::Retry {
            retry_after: parse_retry_after(resp.header("retry-after")),
        };
    }
    if resp.status == 500 {
        return Retryability::Retry { retry_after: None };
    }
    json_api_retryability(resp)
}

fn is_rate_limited(resp: &HttpResponse) -> bool {
    resp.status == 429 || (resp.status == 403 && body_names_a_rate_limit(&resp.body_str()))
}

/// Matches `rateLimitExceeded`, `userRateLimitExceeded` and the newer
/// `RATE_LIMIT_EXCEEDED` in `ErrorInfo.reason`, and not
/// `dailyLimitExceeded`, which no backoff shorter than a day can wait out.
fn body_names_a_rate_limit(body: &str) -> bool {
    let normalized: String = body
        .chars()
        .filter(|c| *c != '_')
        .flat_map(char::to_lowercase)
        .collect();
    normalized.contains("ratelimitexceeded")
}

/// True for the error the shared retry loop returns once it has backed
/// off as long as the run's give-up bounds allow.
pub fn is_gave_up(e: &anyhow::Error) -> bool {
    e.downcast_ref::<HttpError>()
        .is_some_and(|e| matches!(e, HttpError::GaveUp { .. }))
}

/// Nothing after this will fare better, so a caller stops the run rather
/// than walking on to fail every remaining message the same way: the
/// retry loop gave up, Google refused the credential, or the day's
/// quota is spent.
pub fn is_terminal(e: &anyhow::Error) -> bool {
    is_gave_up(e)
        || e.downcast_ref::<GmailApiError>()
            .is_some_and(|e| matches!(e, GmailApiError::Refused(_) | GmailApiError::DailyQuota(_)))
}

async fn get_json(url: &str, client: &Client) -> Result<Value> {
    let req = HttpRequest::get(HTTP_SERVICE, url)
        .timeout(REQUEST_TIMEOUT)
        .latchkey(client.latchkey.clone());
    let resp = latchkey_curl_classified(&req, |resp| {
        if is_rate_limited(resp) {
            client.rate_limited.fetch_add(1, Ordering::Relaxed);
        }
        gmail_retryability(resp)
    })
    .await?;
    if !(200..300).contains(&resp.status) {
        return Err(api_error(url, &resp));
    }
    serde_json::from_slice(&resp.body).with_context(|| format!("parsing the response to {url}"))
}

/// Distinguish the failures a caller has to act on differently from the
/// ones it can only report.
fn api_error(url: &str, resp: &HttpResponse) -> anyhow::Error {
    if resp.status == 404 {
        return anyhow::Error::new(GmailApiError::NotFound);
    }
    if resp.status == 403 && resp.body_str().contains("dailyLimitExceeded") {
        return anyhow::Error::new(Upstream::RateLimited).context(GmailApiError::DailyQuota(
            format!(
                "Gmail API {url} → HTTP 403: the project's daily quota is spent. It resets at \
                 midnight Pacific time; the next run resumes where this one stopped."
            ),
        ));
    }
    if resp.status == 401 || resp.status == 403 {
        let body = resp.body_str();
        // Scope problems and expired tokens both land here and have very
        // different fixes, so quote Google rather than guessing.
        warn!(
            event = "gmail_auth_error",
            status = resp.status,
            url,
            "the Gmail API refused the credential"
        );
        return anyhow::Error::new(Upstream::CredentialRefused).context(GmailApiError::Refused(
            format!(
                "Gmail API {url} → HTTP {}: {body}\n{}.",
                resp.status,
                datalib_etl_web::latchkey::sign_in_advice(&format!(
                    "If this says ACCESS_TOKEN_SCOPE_INSUFFICIENT, re-run \
                     `{}` and approve every scope. \
                     If it says the credential is missing, run that command for the first time",
                    datalib_runtime::latchkey_login::browser_login_command("google-gmail")
                )),
            ),
        ));
    }
    Upstream::error(
        Upstream::of_status(resp.status),
        format!(
            "Gmail API {url} → HTTP {}: {}",
            resp.status,
            resp.body_str()
        ),
    )
}

#[derive(Debug, thiserror::Error)]
pub enum GmailApiError {
    /// Google answered 404. What that means is the caller's to decide,
    /// and the two callers read it differently: from `history.list` it
    /// says the stored `historyId` has aged out of Google's retention
    /// window, so a full sync is required; from `messages.get` it says
    /// the message was deleted between the list and the get.
    #[error("Gmail API returned HTTP 404")]
    NotFound,
    /// A 401, or a 403 that is not a rate limit: the token is expired,
    /// revoked or missing a scope.
    #[error("{0}")]
    Refused(String),
    /// The project's daily quota is spent; no backoff shorter than a day
    /// waits it out.
    #[error("{0}")]
    DailyQuota(String),
}

pub async fn get_profile(user_id: &str, client: &Client) -> Result<Profile> {
    let v = get_json(&format!("{BASE}/{user_id}/profile"), client).await?;
    Ok(Profile {
        email_address: str_field(&v, "emailAddress")
            .ok_or_else(|| anyhow!("users.getProfile returned no emailAddress"))?,
        history_id: str_field(&v, "historyId"),
        messages_total: v.get("messagesTotal").and_then(Value::as_u64),
    })
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub email_address: String,
    pub history_id: Option<String>,
    pub messages_total: Option<u64>,
}

pub async fn list_labels(user_id: &str, client: &Client) -> Result<Vec<Label>> {
    let v = get_json(&format!("{BASE}/{user_id}/labels"), client).await?;
    let labels = v
        .get("labels")
        .and_then(Value::as_array)
        .context("labels.list answered without a `labels` list")?;
    Ok(labels.iter().filter_map(Label::from_json).collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    pub id: String,
    pub name: String,
    /// Google reports `"system"` or `"user"`. It matters: a *user* label
    /// literally named `INBOX` must not be folded onto the system inbox.
    pub is_system: bool,
}

impl Label {
    fn from_json(v: &Value) -> Option<Self> {
        Some(Label {
            id: str_field(v, "id")?,
            name: str_field(v, "name")?,
            is_system: str_field(v, "type").as_deref() == Some("system"),
        })
    }
}

/// One page of `users.messages.list`.
#[derive(Debug, Clone, Default)]
pub struct MessagePage {
    pub ids: Vec<String>,
    /// `(message, thread)`, in Gmail's hex, for each id the page names
    /// with its thread.
    pub members: Vec<(String, String)>,
    pub next_page_token: Option<String>,
    /// Google's guess at how many messages the whole walk will list,
    /// repeated on every page. The only whole-walk number Gmail offers,
    /// and an estimate — never what the walk decides to stop at.
    pub result_size_estimate: Option<u64>,
}

// One label, not many: Gmail intersects repeated `labelIds`, so a
// request naming three labels returns only messages carrying all three.
// A union over several labels is several walks — see `walk_unlisted_scopes`.
// `after` is epoch seconds: Gmail reads a date in `after:` at midnight
// Pacific, and seconds as the instant they name.
fn messages_list_url(
    user_id: &str,
    page_token: Option<&str>,
    page_size: u32,
    label_id: Option<&str>,
    after: Option<i64>,
) -> String {
    // A `since` before 1970 would be negative seconds, which Gmail's
    // `after:` is not known to accept (Slack's API answered them with
    // nothing, #1048). No mail is older than the epoch, so 0 loses none.
    let q = after.map(|secs| format!("after:{}", secs.max(0)));
    search_url(user_id, page_token, page_size, label_id, q.as_deref())
}

fn search_url(
    user_id: &str,
    page_token: Option<&str>,
    page_size: u32,
    label_id: Option<&str>,
    q: Option<&str>,
) -> String {
    let mut url = format!("{BASE}/{user_id}/messages?maxResults={page_size}&includeSpamTrash=true");
    if let Some(id) = label_id {
        url.push_str("&labelIds=");
        url.push_str(&percent_encode(id));
    }
    if let Some(q) = q {
        url.push_str("&q=");
        url.push_str(&percent_encode(q));
    }
    if let Some(token) = page_token {
        url.push_str("&pageToken=");
        url.push_str(&percent_encode(token));
    }
    url
}

pub async fn list_messages(
    user_id: &str,
    client: &Client,
    page_token: Option<&str>,
    page_size: u32,
    label_id: Option<&str>,
    after: Option<i64>,
) -> Result<MessagePage> {
    let v = get_json(
        &messages_list_url(user_id, page_token, page_size, label_id, after),
        client,
    )
    .await?;
    Ok(message_page(&v))
}

/// A page of the messages of the muted threads. Muting is no label: it is
/// absent from `labels.list` and `labelIds=MUTED` is refused, so a search
/// is the one way to ask.
pub async fn list_muted(
    user_id: &str,
    client: &Client,
    page_token: Option<&str>,
    page_size: u32,
) -> Result<MessagePage> {
    let url = search_url(user_id, page_token, page_size, None, Some("is:muted"));
    Ok(message_page(&get_json(&url, client).await?))
}

fn message_page(v: &Value) -> MessagePage {
    let messages = v.get("messages").and_then(Value::as_array);
    MessagePage {
        ids: messages
            .map(|a| a.iter().filter_map(|m| str_field(m, "id")).collect())
            .unwrap_or_default(),
        members: messages
            .map(|a| {
                a.iter()
                    .filter_map(|m| Some((str_field(m, "id")?, str_field(m, "threadId")?)))
                    .collect()
            })
            .unwrap_or_default(),
        next_page_token: str_field(v, "nextPageToken"),
        result_size_estimate: v.get("resultSizeEstimate").and_then(Value::as_u64),
    }
}

pub async fn get_message_raw(user_id: &str, client: &Client, id: &str) -> Result<GmailMessage> {
    let v = get_json(
        &format!("{BASE}/{user_id}/messages/{id}?format=RAW"),
        client,
    )
    .await?;
    let mut msg = GmailMessage::from_json(&v)?;
    let encoded =
        str_field(&v, "raw").ok_or_else(|| anyhow!("messages.get({id}) returned no raw field"))?;
    msg.raw = decode_base64url(&encoded)
        .with_context(|| format!("decoding the raw field of message {id}"))?;
    Ok(msg)
}

/// Everything `messages.get` says of a message but the message: its
/// labels and thread, at a third of the price. `raw` comes back empty.
pub async fn get_message_minimal(user_id: &str, client: &Client, id: &str) -> Result<GmailMessage> {
    let v = get_json(
        &format!("{BASE}/{user_id}/messages/{id}?format=MINIMAL"),
        client,
    )
    .await?;
    GmailMessage::from_json(&v)
}

/// A Gmail API message, minus the parsed payload we never ask for.
#[derive(Debug, Clone)]
pub struct GmailMessage {
    pub id: String,
    pub thread_id: String,
    pub label_ids: Vec<String>,
    pub history_id: Option<String>,
    /// `internalDate`, epoch **milliseconds** as a string.
    pub internal_date_ms: Option<i64>,
    pub size_estimate: Option<u64>,
    /// Gmail's `snippet` as plain text; `None` when it had nothing to say.
    pub preview: Option<String>,
    /// The decoded RFC 5322 source.
    pub raw: Vec<u8>,
}

/// Gmail's `snippet` is HTML-escaped (`it&#39;s`), though it is no HTML.
fn snippet_as_text(snippet: &str) -> Option<String> {
    Some(mail_parser::html_to_text(snippet).trim().to_string()).filter(|text| !text.is_empty())
}

impl GmailMessage {
    fn from_json(v: &Value) -> Result<Self> {
        let id = str_field(v, "id").ok_or_else(|| anyhow!("messages.get returned no id"))?;
        Ok(GmailMessage {
            raw: Vec::new(),
            thread_id: str_field(v, "threadId").unwrap_or_else(|| id.clone()),
            label_ids: v
                .get("labelIds")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default(),
            history_id: str_field(v, "historyId"),
            internal_date_ms: str_field(v, "internalDate").and_then(|s| s.parse().ok()),
            size_estimate: v.get("sizeEstimate").and_then(Value::as_u64),
            preview: str_field(v, "snippet").as_deref().and_then(snippet_as_text),
            id,
        })
    }
}

/// What changed since a `historyId`.
#[derive(Debug, Clone, Default)]
pub struct HistoryPage {
    /// Message ids whose content is new to us (`messagesAdded`).
    pub added: Vec<String>,
    /// Message ids removed from the mailbox (`messagesDeleted`).
    pub deleted: Vec<String>,
    /// Message ids whose labels moved (`labelsAdded` / `labelsRemoved`).
    /// The bodies are unchanged, so only the envelope needs re-reading.
    pub relabeled: Vec<String>,
    /// `(message, thread)`, in Gmail's hex, for every message added or
    /// relabeled: `history.list` names the thread with the message.
    pub members: Vec<(String, String)>,
    pub next_page_token: Option<String>,
    pub history_id: Option<String>,
}

pub async fn list_history(
    user_id: &str,
    client: &Client,
    start_history_id: &str,
    page_token: Option<&str>,
) -> Result<HistoryPage> {
    let mut url = format!("{BASE}/{user_id}/history?startHistoryId={start_history_id}");
    if let Some(token) = page_token {
        url.push_str("&pageToken=");
        url.push_str(&percent_encode(token));
    }
    let v = get_json(&url, client).await?;
    Ok(parse_history(&v))
}

pub fn parse_history(v: &Value) -> HistoryPage {
    let mut page = HistoryPage {
        next_page_token: str_field(v, "nextPageToken"),
        history_id: str_field(v, "historyId"),
        ..Default::default()
    };
    let Some(records) = v.get("history").and_then(Value::as_array) else {
        return page;
    };
    for record in records {
        let members = &mut page.members;
        collect_ids(record, "messagesAdded", &mut page.added, members);
        collect_ids(
            record,
            "messagesDeleted",
            &mut page.deleted,
            &mut Vec::new(),
        );
        collect_ids(record, "labelsAdded", &mut page.relabeled, members);
        collect_ids(record, "labelsRemoved", &mut page.relabeled, members);
    }
    // A message added and then deleted inside one history window must not
    // be fetched: the id is gone and `messages.get` would 404.
    page.added.retain(|id| !page.deleted.contains(id));
    page.relabeled
        .retain(|id| !page.deleted.contains(id) && !page.added.contains(id));
    dedupe(&mut page.added);
    dedupe(&mut page.deleted);
    dedupe(&mut page.relabeled);
    page.members.retain(|(id, _)| !page.deleted.contains(id));
    page
}

fn collect_ids(
    record: &Value,
    key: &str,
    out: &mut Vec<String>,
    members: &mut Vec<(String, String)>,
) {
    let Some(items) = record.get(key).and_then(Value::as_array) else {
        return;
    };
    for message in items.iter().filter_map(|item| item.get("message")) {
        let Some(id) = str_field(message, "id") else {
            continue;
        };
        if let Some(thread) = str_field(message, "threadId") {
            members.push((id.clone(), thread));
        }
        out.push(id);
    }
}

fn dedupe(ids: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// base64url → bytes. Gmail's `raw` field is base64url (RFC 4648 §5,
/// `-`/`_` instead of `+`/`/`) and unpadded, which the standard alphabet
/// would reject outright.
pub fn decode_base64url(s: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for (i, c) in s.bytes().enumerate() {
        // Gmail wraps long values with newlines in some responses.
        if c == b'\n' || c == b'\r' || c == b'=' {
            continue;
        }
        let six = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            // Accept the standard alphabet too: costs nothing, and makes
            // a hand-pasted fixture that used `+`/`/` work.
            b'+' => 62,
            b'/' => 63,
            other => return Err(anyhow!("invalid base64url byte {other:#x} at offset {i}")),
        };
        acc = (acc << 6) | u32::from(six);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((acc >> bits) as u8);
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The whole point of `messages_list_url` taking one label: Google
    /// ANDs repeated `labelIds`, so a request naming two labels asks for
    /// their intersection. Configs name several labels meaning "any of",
    /// and that request answers a different question.
    #[test]
    fn asks_for_the_muted_messages_by_a_search() {
        assert_eq!(
            search_url("me", None, 500, None, Some("is:muted")),
            format!("{BASE}/me/messages?maxResults=500&includeSpamTrash=true&q=is%3Amuted")
        );
    }

    /// On a real account 7 of 25 snippets carried an entity. A list of
    /// mail showing `&#39;` is the bug.
    #[test]
    fn a_snippet_is_stored_as_the_text_it_stands_for() {
        let v = json!({
            "id": "1", "threadId": "1",
            "snippet": "Captain&#39;s log: tea &amp; biscuits &lt;hot&gt;",
        });
        assert_eq!(
            GmailMessage::from_json(&v).unwrap().preview.as_deref(),
            Some("Captain's log: tea & biscuits <hot>")
        );
    }

    /// An empty snippet is no answer: the preview is then made from the
    /// message.
    #[test]
    fn an_empty_or_absent_snippet_is_no_preview() {
        for v in [
            json!({ "id": "1", "snippet": "" }),
            json!({ "id": "1", "snippet": " " }),
            json!({ "id": "1" }),
        ] {
            assert_eq!(GmailMessage::from_json(&v).unwrap().preview, None, "{v}");
        }
    }

    #[test]
    fn asks_for_at_most_one_label_per_request() {
        let filtered = messages_list_url("me", None, 500, Some("Label_7"), None);
        assert_eq!(filtered.matches("labelIds=").count(), 1, "{filtered}");
        assert!(filtered.contains("labelIds=Label_7"), "{filtered}");

        // No filter is no `labelIds` at all, which Gmail reads as the
        // whole mailbox. An empty one would mean the same, but only by
        // accident.
        let unfiltered = messages_list_url("me", None, 500, None, None);
        assert!(!unfiltered.contains("labelIds"), "{unfiltered}");
    }

    /// A user label can be named anything, including characters that
    /// would end the query string.
    #[test]
    fn escapes_a_label_id_into_the_query() {
        let url = messages_list_url("me", Some("tok&en"), 500, Some("a/b c"), None);
        assert!(url.contains("labelIds=a%2Fb%20c"), "{url}");
        assert!(url.contains("pageToken=tok%26en"), "{url}");
    }

    /// `since` reaches Gmail as a search for the instant in epoch
    /// seconds; without one the URL is what it always was, so a playback
    /// recorded before `since` existed still answers.
    #[test]
    fn a_window_asks_gmail_for_mail_after_its_start() {
        let url = messages_list_url("me", None, 500, Some("INBOX"), Some(1_788_220_800));
        assert!(
            url.ends_with("&labelIds=INBOX&q=after%3A1788220800"),
            "{url}"
        );
        assert!(!messages_list_url("me", None, 500, None, None).contains("q="));
    }

    /// A `since` before 1970 asks from the epoch, as Slack's does, rather
    /// than sending a negative `after:`.
    #[test]
    fn a_window_from_before_the_epoch_asks_from_the_epoch() {
        let url = messages_list_url("me", None, 500, None, Some(-2_208_988_800));
        assert!(url.ends_with("&q=after%3A0"), "{url}");
    }

    #[test]
    fn decodes_gmails_unpadded_base64url() {
        // "From: a@b\r\n\r\nhi" — the `-`/`_` alphabet, no padding.
        let raw = b"From: a@b\r\n\r\nhi".to_vec();
        let encoded = {
            // Encode with the same alphabet so the test is self-contained.
            const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut out = String::new();
            for chunk in raw.chunks(3) {
                let b = [
                    chunk[0],
                    *chunk.get(1).unwrap_or(&0),
                    *chunk.get(2).unwrap_or(&0),
                ];
                let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
                for i in 0..=chunk.len() {
                    out.push(A[((n >> (18 - 6 * i)) & 0x3f) as usize] as char);
                }
            }
            out
        };
        assert_eq!(decode_base64url(&encoded).unwrap(), raw);
    }

    /// The URL-safe alphabet is the whole point: `-` and `_` are byte 62
    /// and 63, not errors.
    #[test]
    fn accepts_the_url_safe_alphabet() {
        assert_eq!(decode_base64url("--__").unwrap(), vec![0xfb, 0xef, 0xff]);
        assert!(decode_base64url("!!!!").is_err());
    }

    #[test]
    fn tolerates_padding_and_wrapping() {
        let a = decode_base64url("aGVsbG8=").unwrap();
        let b = decode_base64url("aGVs\r\nbG8").unwrap();
        assert_eq!(a, b"hello");
        assert_eq!(a, b);
    }

    fn history(records: Value) -> Value {
        json!({ "history": records, "historyId": "9999" })
    }

    fn msg(id: &str) -> Value {
        json!({ "message": { "id": id } })
    }

    #[test]
    fn parses_the_four_history_record_types() {
        let page = parse_history(&history(json!([
            { "messagesAdded":   [msg("a1")] },
            { "messagesDeleted": [msg("d1")] },
            { "labelsAdded":     [msg("r1")] },
            { "labelsRemoved":   [msg("r2")] },
        ])));
        assert_eq!(page.added, vec!["a1"]);
        assert_eq!(page.deleted, vec!["d1"]);
        assert_eq!(page.relabeled, vec!["r1", "r2"]);
        assert_eq!(page.history_id.as_deref(), Some("9999"));
    }

    /// A message added and then deleted within one window no longer
    /// exists; fetching it would 404 and fail the run.
    #[test]
    fn does_not_fetch_a_message_deleted_in_the_same_window() {
        let page = parse_history(&history(json!([
            { "messagesAdded":   [msg("x")] },
            { "messagesDeleted": [msg("x")] },
        ])));
        assert!(page.added.is_empty());
        assert_eq!(page.deleted, vec!["x"]);
    }

    /// A message that was added *and* relabeled needs one full fetch, not
    /// a fetch plus a redundant envelope refresh.
    #[test]
    fn prefers_a_full_fetch_over_a_relabel_for_the_same_id() {
        let page = parse_history(&history(json!([
            { "messagesAdded": [msg("x")] },
            { "labelsAdded":   [msg("x")] },
        ])));
        assert_eq!(page.added, vec!["x"]);
        assert!(page.relabeled.is_empty());
    }

    #[test]
    fn dedupes_repeated_ids_across_records() {
        let page = parse_history(&history(json!([
            { "labelsAdded": [msg("x"), msg("x")] },
            { "labelsRemoved": [msg("x")] },
        ])));
        assert_eq!(page.relabeled, vec!["x"]);
    }

    /// An empty history response means "nothing changed", not an error.
    #[test]
    fn reads_an_empty_history_as_no_changes() {
        let page = parse_history(&json!({ "historyId": "5" }));
        assert!(page.added.is_empty() && page.deleted.is_empty() && page.relabeled.is_empty());
        assert_eq!(page.history_id.as_deref(), Some("5"));
    }

    /// A page token is opaque and may contain characters that would
    /// otherwise terminate the parameter or start a new one.
    #[test]
    fn percent_encodes_query_values() {
        assert_eq!(percent_encode("Label_479427920"), "Label_479427920");
        assert_eq!(percent_encode("a&b=c"), "a%26b%3Dc");
        assert_eq!(percent_encode("tok+en/x=="), "tok%2Ben%2Fx%3D%3D");
        // Unreserved characters must survive untouched.
        assert_eq!(percent_encode("-_.~"), "-_.~");
    }

    #[test]
    fn reads_a_label_list() {
        let labels: Vec<Label> = json!([
            { "id": "INBOX", "name": "INBOX", "type": "system" },
            { "id": "Label_7", "name": "Work/Projects", "type": "user" },
            { "id": "no-name" },
        ])
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Label::from_json)
        .collect();
        assert_eq!(labels.len(), 2, "a label with no name is unusable");
        assert!(labels[0].is_system);
        assert!(!labels[1].is_system);
        assert_eq!(labels[1].name, "Work/Projects");
    }

    /// A fresh throttle must not make the first request wait.
    #[tokio::test]
    async fn lets_the_first_request_through_immediately() {
        let mut t = QuotaThrottle::new(6_000);
        let start = std::time::Instant::now();
        t.acquire(UNITS_MESSAGES_GET_RAW).await;
        assert!(start.elapsed() < Duration::from_millis(50));
        assert_eq!(t.spent_total(), u64::from(UNITS_MESSAGES_GET_RAW));
    }

    /// The arithmetic behind the wait. At Gmail's real 6000 units/minute,
    /// a `messages.get` that carries the message costs 60, so a
    /// fully-drained bucket owes 0.6s — ~100 messages/minute, the number
    /// the docs give.
    #[test]
    fn prices_the_wait_off_the_refill_rate() {
        assert_eq!(wait_seconds(0.0, 60.0, 6_000), 0.6);
        assert_eq!(wait_seconds(0.0, 6_000.0, 6_000), 60.0);
        // Halving the ceiling doubles the wait.
        assert_eq!(wait_seconds(0.0, 60.0, 3_000), 1.2);
    }

    /// Units already in the bucket are spent before any waiting.
    #[test]
    fn does_not_wait_while_the_bucket_still_covers_the_cost() {
        assert_eq!(wait_seconds(100.0, 20.0, 6_000), 0.0);
        assert_eq!(wait_seconds(20.0, 20.0, 6_000), 0.0);
        // Partial cover shortens the wait rather than ignoring it.
        assert!(wait_seconds(10.0, 20.0, 6_000) > 0.0);
        assert!(wait_seconds(10.0, 20.0, 6_000) < wait_seconds(0.0, 20.0, 6_000));
    }

    /// A run's first minute once spent the full bucket and a minute's
    /// refill, nearly twice the ceiling; Google rate-limited it, and the
    /// lowered ceiling halved the rest of the backfill. With the default
    /// ceiling, no minute may spend more than Google's 6000.
    #[test]
    fn no_minute_spends_more_than_google_allows() {
        let most_in_a_minute =
            bucket_capacity(datalib_etl_email_config::DEFAULT_QUOTA_UNITS_PER_MINUTE)
                + f64::from(datalib_etl_email_config::DEFAULT_QUOTA_UNITS_PER_MINUTE);
        assert!(most_in_a_minute <= 6_000.0, "{most_in_a_minute}");
    }

    /// A fresh throttle lets through what the bucket holds, and no more.
    #[tokio::test]
    async fn starts_with_a_bucket_of_ten_seconds() {
        let mut t = QuotaThrottle::new(6_000);
        let start = std::time::Instant::now();
        t.acquire(1_000).await;
        assert!(start.elapsed() < Duration::from_millis(50));
        t.acquire(20).await;
        assert!(
            start.elapsed() >= Duration::from_millis(150),
            "did not throttle: waited {:?}",
            start.elapsed()
        );
    }

    /// Spending the whole bucket must actually block the next request, or
    /// the throttle is decorative. Sized so the wait is real but short:
    /// 20 units at 6000/min is 0.2s.
    #[tokio::test]
    async fn blocks_once_the_bucket_is_spent() {
        let mut t = QuotaThrottle::new(6_000);
        t.acquire(6_000).await;
        let start = std::time::Instant::now();
        t.acquire(20).await;
        assert!(
            start.elapsed() >= Duration::from_millis(150),
            "did not throttle: waited {:?}",
            start.elapsed()
        );
    }

    /// A cost larger than the entire per-minute budget would otherwise
    /// loop forever, since the bucket can never hold that much.
    #[tokio::test]
    async fn does_not_hang_on_a_cost_above_the_whole_budget() {
        let mut t = QuotaThrottle::new(6_000);
        t.acquire(1_000_000).await;
        assert!(t.spent_total() > 0);
    }

    fn response(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: std::collections::BTreeMap::new(),
            body: body.as_bytes().to_vec(),
            duration_ms: 0,
        }
    }

    const RATE_LIMIT_403: &str = r#"{"error":{"code":403,"errors":[{"domain":"usageLimits",
        "reason":"userRateLimitExceeded","message":"User-rate limit exceeded."}]}}"#;
    const SCOPE_403: &str = r#"{"error":{"code":403,"status":"PERMISSION_DENIED",
        "details":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#;

    /// Google's per-user rate limit arrives as a 403 as often as a 429,
    /// and a 403 read as an auth failure left the cursor where it was and
    /// went on: the run "succeeded" with every remaining message marked
    /// failed.
    #[test]
    fn retries_the_403_that_is_really_a_rate_limit() {
        assert!(matches!(
            gmail_retryability(&response(403, RATE_LIMIT_403)),
            Retryability::Retry { .. }
        ));
        assert!(matches!(
            gmail_retryability(&response(
                429,
                r#"{"error":{"reason":"rateLimitExceeded"}}"#
            )),
            Retryability::Retry { .. }
        ));
        // The newer error shape spells it in ErrorInfo.reason.
        assert!(body_names_a_rate_limit(
            r#"{"error":{"details":[{"reason":"RATE_LIMIT_EXCEEDED"}]}}"#
        ));
    }

    /// A scope or token problem is fixed by a person, not by waiting;
    /// retrying it for half an hour only delays the message that says so.
    #[test]
    fn does_not_retry_a_403_about_scopes_or_the_daily_quota() {
        assert_eq!(
            gmail_retryability(&response(403, SCOPE_403)),
            Retryability::Accept
        );
        assert_eq!(
            gmail_retryability(&response(403, r#"{"reason":"dailyLimitExceeded"}"#)),
            Retryability::Accept
        );
        assert_eq!(gmail_retryability(&response(401, "")), Retryability::Accept);
    }

    /// Google documents 500 `backendError` as transient; the default
    /// classifier stops at 502.
    #[test]
    fn retries_a_500_as_transient() {
        assert!(matches!(
            gmail_retryability(&response(500, r#"{"error":{"reason":"backendError"}}"#)),
            Retryability::Retry { .. }
        ));
        // ...but a 500 is not a rate limit, and must not slow the throttle.
        assert!(!is_rate_limited(&response(500, "")));
        assert!(is_rate_limited(&response(403, RATE_LIMIT_403)));
    }

    /// The point of the counter: a rate-limited request lowers the
    /// ceiling for the rest of the run and empties the bucket, so the
    /// next request is not another burst at the rate Google just refused.
    #[tokio::test]
    async fn lowers_the_ceiling_after_a_rate_limit_response() {
        let mut t = QuotaThrottle::new(6_000);
        let client = t.client(LatchkeySettings::default());
        assert_eq!(t.units_per_minute(), 6_000);

        client.rate_limited.fetch_add(1, Ordering::Relaxed);
        let start = std::time::Instant::now();
        t.acquire(UNITS_MESSAGES_GET_MINIMAL).await;
        assert_eq!(t.units_per_minute(), 4_800);
        // The bucket was emptied: 20 units at 4800/min is 0.25s.
        assert!(
            start.elapsed() >= Duration::from_millis(200),
            "did not drain the bucket: waited {:?}",
            start.elapsed()
        );

        // One cut per rate-limited request, however many attempts the
        // HTTP layer made, and never below the floor.
        client.rate_limited.fetch_add(5, Ordering::Relaxed);
        t.acquire(0).await;
        assert_eq!(t.units_per_minute(), 3_840);
        for _ in 0..20 {
            client.rate_limited.fetch_add(1, Ordering::Relaxed);
            t.acquire(0).await;
        }
        assert_eq!(t.units_per_minute(), 1_500);
    }
}
