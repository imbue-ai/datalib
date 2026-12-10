//! Google Chat's API (`chat.googleapis.com/v1`) through `latchkey curl`,
//! which adds the account's own credential. Every request is a GET and
//! every one is built here, so a test's playback tape is keyed the way
//! the download sends it.

use std::time::Duration;

use serde_json::Value;

use datalib_etl::upstream::Upstream;
use datalib_etl_web::http::{
    latchkey_curl_classified, percent_encode, HttpError, HttpRequest, HttpResponse, HttpService,
    LatchkeySettings, WhatFailed,
};

pub const BASE: &str = "https://chat.googleapis.com/v1";
/// Who is signed in. The Chat API never says; latchkey's `google-chat`
/// sends this with the same credential, whose sign-in always asks for
/// `userinfo.email` and `userinfo.profile`.
pub const USERINFO: &str = "https://openidconnect.googleapis.com/v1/userinfo";
pub const HTTP_SERVICE: HttpService = HttpService::GoogleChat;
pub const LATCHKEY_SERVICE: &str = "google-chat";

const TIMEOUT: Duration = Duration::from_secs(60);
const FILE_TIMEOUT: Duration = Duration::from_secs(300);
/// A file that breaks this many times in a row fails alone, and stays
/// owed for the next run, rather than holding up every file after it.
const FILE_ATTEMPTS: u32 = 5;

/// The most messages Google answers at once.
pub const MESSAGES_PER_PAGE: u32 = 100;
/// The most spaces, members or events Google answers at once.
pub const LIST_PAGE: u32 = 1000;

/// Every kind of event a space's feed is asked for. Google sends each
/// kind's batch form on its own.
pub const EVENT_TYPES: &[&str] = &[
    "google.workspace.chat.message.v1.created",
    "google.workspace.chat.message.v1.updated",
    "google.workspace.chat.message.v1.deleted",
    "google.workspace.chat.reaction.v1.created",
    "google.workspace.chat.reaction.v1.deleted",
    "google.workspace.chat.membership.v1.created",
    "google.workspace.chat.membership.v1.updated",
    "google.workspace.chat.membership.v1.deleted",
];

/// What Google says when no Chat app is configured in the project of the
/// OAuth client: the change feed answers nothing else then.
const NO_CHAT_APP: &str = "Google Chat app not found";
/// The reason a 403 gives for a credential without the scope asked for.
const SCOPE_INSUFFICIENT: &str = "ACCESS_TOKEN_SCOPE_INSUFFICIENT";

#[derive(thiserror::Error, Debug)]
pub enum ChatError {
    /// No credential latchkey will send, or one Google refused: nothing
    /// else this run asks will work.
    #[error("{0}")]
    Unauthorized(String),
    /// latchkey sends nothing, for a reason signing in does not mend:
    /// nothing else this run asks will work either.
    #[error(transparent)]
    Latchkey(HttpError),
    /// The shared retry guard gave up on the service.
    #[error("{0}")]
    GaveUp(String, Option<Upstream>),
    /// The request never got an answer to judge.
    #[error(transparent)]
    Transport(HttpError),
    /// The account may not read this one thing: a direct message with a
    /// deleted account answers this for everything but its messages.
    #[error("{0}")]
    NoAccess(String),
    /// Google has no such thing.
    #[error("{0}")]
    Gone(String),
    /// The project of latchkey's OAuth client has no Chat app configured,
    /// so no space's change feed answers.
    #[error("{0}")]
    NoChatApp(String),
    /// About this one request.
    #[error("{0}")]
    Permanent(String),
}

impl ChatError {
    /// Going on would only fail every request left.
    pub fn ends_the_run(&self) -> bool {
        matches!(
            self,
            Self::Unauthorized(_) | Self::Latchkey(_) | Self::GaveUp(..)
        )
    }

    /// Asking again would be answered the same.
    pub fn retrying_changes_nothing(&self) -> bool {
        matches!(self, Self::NoAccess(_) | Self::Gone(_) | Self::NoChatApp(_))
    }

    pub fn upstream(&self) -> Option<Upstream> {
        match self {
            Self::Unauthorized(_) => Some(Upstream::CredentialRefused),
            Self::GaveUp(_, why) => *why,
            Self::Latchkey(e) | Self::Transport(e) => e.upstream(),
            Self::NoAccess(_) | Self::Gone(_) | Self::NoChatApp(_) | Self::Permanent(_) => None,
        }
    }
}

fn get(path: &str) -> HttpRequest {
    HttpRequest::get(HTTP_SERVICE, format!("{BASE}/{path}"))
        .header("Accept", "application/json")
        .timeout(TIMEOUT)
}

fn page(token: Option<&str>) -> String {
    token
        .map(|t| format!("&pageToken={}", percent_encode(t)))
        .unwrap_or_default()
}

/// The signed-in account, as OpenID userinfo: `sub`, which is the
/// account's Chat user id, `email`, `name` and the rest.
pub fn account_request() -> HttpRequest {
    HttpRequest::get(HTTP_SERVICE, USERINFO)
        .header("Accept", "application/json")
        .timeout(TIMEOUT)
}

/// The spaces the account is in, direct messages among them.
pub fn spaces_request(token: Option<&str>) -> HttpRequest {
    get(&format!("spaces?pageSize={LIST_PAGE}{}", page(token)))
}

/// Who is in `space` (`spaces/<id>`).
pub fn members_request(space: &str, token: Option<&str>) -> HttpRequest {
    get(&format!(
        "{space}/members?pageSize={LIST_PAGE}{}",
        page(token)
    ))
}

/// A page of a space's messages, newest first: the newest there are, or
/// those made before `before` (microseconds since 1970). Thread replies
/// come with the rest.
pub fn messages_request(space: &str, before: Option<u64>) -> HttpRequest {
    let filter = before
        .map(|b| {
            let f = format!("createTime < \"{}\"", super::times::rfc3339(b));
            format!("&filter={}", percent_encode(&f))
        })
        .unwrap_or_default();
    get(&format!(
        "{space}/messages?pageSize={MESSAGES_PER_PAGE}&orderBy={}{filter}",
        percent_encode("createTime desc")
    ))
}

/// One message (`spaces/<id>/messages/<id>`), as it is now.
pub fn message_request(name: &str) -> HttpRequest {
    get(name)
}

/// What happened in `space` after `start` (exclusive) up to `end`
/// (inclusive), oldest first. Google keeps 28 days of it.
pub fn events_request(space: &str, start: u64, end: u64, token: Option<&str>) -> HttpRequest {
    let types: Vec<String> = EVENT_TYPES
        .iter()
        .map(|t| format!("eventTypes:\"{t}\""))
        .collect();
    let filter = format!(
        "startTime=\"{}\" AND endTime=\"{}\" AND ({})",
        super::times::rfc3339(start),
        super::times::rfc3339(end),
        types.join(" OR ")
    );
    get(&format!(
        "{space}/spaceEvents?pageSize={LIST_PAGE}&filter={}{}",
        percent_encode(&filter),
        page(token)
    ))
}

/// The bytes of a file a person uploaded, by its attachment's
/// `attachmentDataRef.resourceName`, each segment of which is encoded, so
/// no name reaches outside the media path. `None` for a name with an
/// empty segment or a dot segment.
pub fn media_request(resource_name: &str, max_bytes: Option<u64>) -> Option<HttpRequest> {
    let segments: Vec<&str> = resource_name.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return None;
    }
    let path: Vec<String> = segments.iter().map(|s| percent_encode(s)).collect();
    let req = HttpRequest::get(
        HTTP_SERVICE,
        format!("{BASE}/media/{}?alt=media", path.join("/")),
    )
    .timeout(FILE_TIMEOUT)
    .attempts(FILE_ATTEMPTS);
    Some(match max_bytes {
        Some(max) => req.max_bytes(max),
        None => req,
    })
}

/// `req` sent, and its answer as JSON.
pub async fn send(req: HttpRequest, latchkey: &LatchkeySettings) -> Result<Value, ChatError> {
    let req = req.latchkey(latchkey.clone());
    let resp = latchkey_curl_classified(&req, datalib_etl_web::google::retryability)
        .await
        .map_err(|e| transport_error(e, &req.url))?;
    if !(200..300).contains(&resp.status) {
        return Err(status_error(&req.url, &resp));
    }
    serde_json::from_slice(&resp.body)
        .map_err(|e| ChatError::Permanent(format!("{}: the answer is not JSON: {e}", req.url)))
}

fn transport_error(e: HttpError, url: &str) -> ChatError {
    match e.what_failed() {
        WhatFailed::Credential => ChatError::Unauthorized(format!("{url}: {e}. {}", sign_in())),
        WhatFailed::Latchkey => ChatError::Latchkey(e),
        WhatFailed::Service => ChatError::GaveUp(e.to_string(), e.upstream()),
        WhatFailed::Request => ChatError::Transport(e),
    }
}

pub fn sign_in() -> String {
    datalib_etl_web::latchkey::sign_in_advice(&format!(
        "Sign in with `{}`",
        datalib_runtime::latchkey_login::browser_login_command(LATCHKEY_SERVICE)
    ))
}

fn prepare() -> String {
    format!(
        "Run `latchkey auth browser-prepare {LATCHKEY_SERVICE}` again: it configures the Chat \
         app Google requires. Until then each space's edits, reactions and deletions are \
         found by reading its newest messages again."
    )
}

/// What a non-2xx answer means. Google's errors are JSON with an
/// `error.message`, an `error.status` and, in `error.details`, a reason.
pub fn status_error(url: &str, resp: &HttpResponse) -> ChatError {
    let body = resp.body_str();
    let parsed: Option<Value> = serde_json::from_str(&body).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/message")?.as_str())
        .map(String::from);
    let reason = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/details")?.as_array())
        .into_iter()
        .flatten()
        .find_map(|d| d.get("reason")?.as_str());
    let said = message
        .clone()
        .unwrap_or_else(|| body.chars().take(300).collect());
    let said = format!("{url}: HTTP {}: {said}", resp.status);
    match resp.status {
        401 => ChatError::Unauthorized(format!("{said}. {}", sign_in())),
        403 if reason == Some(SCOPE_INSUFFICIENT) => {
            ChatError::Unauthorized(format!("{said}. {}", sign_in()))
        }
        403 => ChatError::NoAccess(said),
        404 if message.as_deref().is_some_and(|m| m.contains(NO_CHAT_APP)) => {
            ChatError::NoChatApp(format!("{said}. {}", prepare()))
        }
        404 => ChatError::Gone(said),
        _ => ChatError::Permanent(said),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn resp(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: body.as_bytes().to_vec(),
            duration_ms: 0,
        }
    }

    #[test]
    fn a_page_is_the_newest_or_what_was_made_before() {
        assert_eq!(
            messages_request("spaces/AAAA", None).url,
            "https://chat.googleapis.com/v1/spaces/AAAA/messages?pageSize=100\
             &orderBy=createTime%20desc"
        );
        let before = super::super::times::parse("2364-01-01T00:00:00Z").unwrap();
        assert_eq!(
            messages_request("spaces/AAAA", Some(before)).url,
            "https://chat.googleapis.com/v1/spaces/AAAA/messages?pageSize=100\
             &orderBy=createTime%20desc\
             &filter=createTime%20%3C%20%222364-01-01T00%3A00%3A00.000000Z%22"
        );
    }

    #[test]
    fn the_feed_names_its_window_and_every_kind_of_event() {
        let url = events_request("spaces/AAAA", 1_000_000, 2_000_000, Some("t")).url;
        assert!(url.starts_with("https://chat.googleapis.com/v1/spaces/AAAA/spaceEvents?"));
        assert!(url.ends_with("&pageToken=t"), "{url}");
        assert!(url.contains("startTime%3D%221970-01-01T00%3A00%3A01.000000Z%22"));
        assert!(url.contains("membership.v1.deleted"));
    }

    /// The bodies as the live API answered them: a direct message with a
    /// deleted account refuses everything but its messages, a project
    /// with no Chat app has no change feed, and a credential without a
    /// scope costs the run.
    #[test]
    fn a_refusal_is_the_spaces_the_feeds_or_the_runs() {
        let denied = r#"{"error": {"code": 403, "message": "The caller does not have permission",
                         "status": "PERMISSION_DENIED"}}"#;
        let e = status_error("u", &resp(403, denied));
        assert!(
            matches!(e, ChatError::NoAccess(_)) && !e.ends_the_run(),
            "{e}"
        );

        let no_app = r#"{"error": {"code": 404, "message": "Google Chat app not found. To create a Chat app, you must turn on the Chat API and configure the app in the Google Cloud console.", "status": "NOT_FOUND"}}"#;
        let e = status_error("u", &resp(404, no_app));
        assert!(matches!(e, ChatError::NoChatApp(_)), "{e}");
        assert!(e.to_string().contains("browser-prepare google-chat"), "{e}");

        let gone =
            r#"{"error": {"code": 404, "message": "Message not found.", "status": "NOT_FOUND"}}"#;
        assert!(matches!(
            status_error("u", &resp(404, gone)),
            ChatError::Gone(_)
        ));

        let scope = r#"{"error": {"code": 403, "message": "Request had insufficient authentication scopes.", "status": "PERMISSION_DENIED", "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#;
        for e in [
            status_error("u", &resp(403, scope)),
            status_error("u", &resp(401, "{}")),
        ] {
            assert!(e.ends_the_run(), "{e}");
            assert_eq!(e.upstream(), Some(Upstream::CredentialRefused));
            assert!(e.to_string().contains("google-chat"), "{e}");
        }
    }

    #[test]
    fn a_file_is_asked_for_by_its_resource_name() {
        let req = media_request("AAAA/bridge plan?", Some(9)).unwrap();
        assert_eq!(
            req.url,
            "https://chat.googleapis.com/v1/media/AAAA/bridge%20plan%3F?alt=media"
        );
        assert_eq!(req.max_bytes, 9);
        assert!(
            !req.bypass_latchkey,
            "a file needs the account's credential"
        );
        for no in ["", "AAAA//b", "../v2/spaces", "AAAA/."] {
            assert!(media_request(no, None).is_none(), "{no}");
        }
    }
}
