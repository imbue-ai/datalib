//! The Google APIs this source reads, and how their answers are judged.
//! Every request is built here, so a test's playback fixture is keyed
//! the way the download asks. latchkey signs each by its host: Drive
//! with any of its four Google services, `docs.googleapis.com` with
//! `google-docs`, and so on. An image link the native JSON carries is
//! signed already and goes out plain.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

use datalib_etl::upstream::Upstream;
use datalib_etl_google_drive_config::{ExportFormat, FileKind};
use datalib_etl_web::google::{is_google_image_link, is_googleusercontent, retryability};
use datalib_etl_web::http::{
    latchkey_curl_classified, percent_encode, HttpError, HttpRequest, HttpResponse, HttpService,
    LatchkeySettings, ShownUrl, WhatFailed,
};

pub const HTTP_SERVICE: HttpService = HttpService::GoogleDrive;
pub const DRIVE: &str = "https://www.googleapis.com/drive/v3";
pub const DOCS: &str = "https://docs.googleapis.com/v1";
pub const SHEETS: &str = "https://sheets.googleapis.com/v4";
pub const SLIDES: &str = "https://slides.googleapis.com/v1";

/// A native Sheet runs to several MB, and an export can be 10.
pub const TIMEOUT: Duration = Duration::from_secs(300);

pub const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
pub const SHORTCUT_MIME: &str = "application/vnd.google-apps.shortcut";

/// What a folder's listing entry keeps: enough to name it and say what
/// it is in.
const FOLDER_FIELDS: &str = "id,name,parents,driveId";

/// What a shortcut's listing entry keeps: the folders it is in and the
/// file it stands for.
const SHORTCUT_FIELDS: &str = "id,parents,shortcutDetails(targetId)";

/// Drive's page sizes are capped per endpoint.
const LIST_PAGE: u32 = 1000;
const DRIVES_PAGE: u32 = 100;
const REVISIONS_PAGE: u32 = 1000;
const COMMENTS_PAGE: u32 = 100;

/// What each kind is called on the wire, and who signs its native API.
pub struct KindInfo {
    pub kind: FileKind,
    pub mime_type: &'static str,
    pub latchkey_service: &'static str,
}

pub const KINDS: &[KindInfo] = &[
    KindInfo {
        kind: FileKind::Document,
        mime_type: "application/vnd.google-apps.document",
        latchkey_service: "google-docs",
    },
    KindInfo {
        kind: FileKind::Spreadsheet,
        mime_type: "application/vnd.google-apps.spreadsheet",
        latchkey_service: "google-sheets",
    },
    KindInfo {
        kind: FileKind::Presentation,
        mime_type: "application/vnd.google-apps.presentation",
        latchkey_service: "google-slides",
    },
];

pub fn kind_info(kind: FileKind) -> &'static KindInfo {
    KINDS
        .iter()
        .find(|k| k.kind == kind)
        .expect("KINDS names every FileKind")
}

pub fn kind_of_mime(mime_type: &str) -> Option<FileKind> {
    KINDS
        .iter()
        .find(|k| k.mime_type == mime_type)
        .map(|k| k.kind)
}

/// The MIME type Drive exports `kind` as in `format`, and the extension
/// the part is named with.
pub fn export_type(kind: FileKind, format: ExportFormat) -> (&'static str, &'static str) {
    use ExportFormat::*;
    use FileKind::*;
    match (kind, format) {
        (Document, Odf) => ("application/vnd.oasis.opendocument.text", "odt"),
        (Spreadsheet, Odf) => ("application/vnd.oasis.opendocument.spreadsheet", "ods"),
        (Presentation, Odf) => ("application/vnd.oasis.opendocument.presentation", "odp"),
        (Document, Ooxml) => (
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "docx",
        ),
        (Spreadsheet, Ooxml) => (
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "xlsx",
        ),
        (Presentation, Ooxml) => (
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "pptx",
        ),
        (_, Pdf) => ("application/pdf", "pdf"),
    }
}

// ── URLs ─────────────────────────────────────────────────────────────

/// One page of the listing: every file of `kinds` not in the trash,
/// shared drives included, the account's own only when `owned_only`.
pub fn list_url(kinds: &[FileKind], owned_only: bool, page_token: Option<&str>) -> String {
    let types: Vec<String> = kinds
        .iter()
        .map(|k| format!("mimeType='{}'", kind_info(*k).mime_type))
        .collect();
    let mut q = format!("({}) and trashed=false", types.join(" or "));
    if owned_only {
        q.push_str(" and 'me' in owners");
    }
    let mut url = format!(
        "{DRIVE}/files?q={}&pageSize={LIST_PAGE}&fields={}&orderBy={}\
         &includeItemsFromAllDrives=true&supportsAllDrives=true",
        percent_encode(&q),
        percent_encode("nextPageToken,incompleteSearch,files(*)"),
        percent_encode("modifiedTime desc"),
    );
    push_page_token(&mut url, page_token);
    url
}

/// One page of every folder not in the trash, shared drives included,
/// whoever owns it: a file the account owns can sit in a folder it does
/// not.
pub fn folders_url(page_token: Option<&str>) -> String {
    let q = format!("mimeType='{FOLDER_MIME}' and trashed=false");
    let mut url = format!(
        "{DRIVE}/files?q={}&pageSize={LIST_PAGE}&fields={}\
         &includeItemsFromAllDrives=true&supportsAllDrives=true",
        percent_encode(&q),
        percent_encode(&format!(
            "nextPageToken,incompleteSearch,files({FOLDER_FIELDS})"
        )),
    );
    push_page_token(&mut url, page_token);
    url
}

/// One page of every shortcut not in the trash, shared drives included,
/// whoever owns it. Drive's query cannot ask by what a shortcut points
/// at, so shortcuts to folders and to files this source does not mirror
/// come too.
pub fn shortcuts_url(page_token: Option<&str>) -> String {
    let q = format!("mimeType='{SHORTCUT_MIME}' and trashed=false");
    let mut url = format!(
        "{DRIVE}/files?q={}&pageSize={LIST_PAGE}&fields={}\
         &includeItemsFromAllDrives=true&supportsAllDrives=true",
        percent_encode(&q),
        percent_encode(&format!(
            "nextPageToken,incompleteSearch,files({SHORTCUT_FIELDS})"
        )),
    );
    push_page_token(&mut url, page_token);
    url
}

/// My Drive's root folder, which no listing names.
pub fn root_url() -> String {
    format!(
        "{DRIVE}/files/root?fields={}",
        percent_encode(FOLDER_FIELDS)
    )
}

/// One page of the shared drives the account belongs to.
pub fn drives_url(page_token: Option<&str>) -> String {
    let mut url = format!(
        "{DRIVE}/drives?pageSize={DRIVES_PAGE}&fields={}",
        percent_encode("nextPageToken,drives(id,name)"),
    );
    push_page_token(&mut url, page_token);
    url
}

/// One named file's listing entry, for a config that names files.
pub fn file_url(file_id: &str) -> String {
    format!("{DRIVE}/files/{file_id}?fields=*&supportsAllDrives=true")
}

pub fn revisions_url(file_id: &str, page_token: Option<&str>) -> String {
    let mut url = format!(
        "{DRIVE}/files/{file_id}/revisions?pageSize={REVISIONS_PAGE}&fields={}",
        percent_encode("nextPageToken,revisions(*)"),
    );
    push_page_token(&mut url, page_token);
    url
}

pub fn comments_url(file_id: &str, page_token: Option<&str>) -> String {
    let mut url = format!(
        "{DRIVE}/files/{file_id}/comments?includeDeleted=true&pageSize={COMMENTS_PAGE}&fields={}",
        percent_encode("nextPageToken,comments(*)"),
    );
    push_page_token(&mut url, page_token);
    url
}

pub fn export_url(file_id: &str, mime_type: &str) -> String {
    format!(
        "{DRIVE}/files/{file_id}/export?mimeType={}",
        percent_encode(mime_type)
    )
}

/// The whole file in its native API's form: every tab of a Doc, every
/// cell of a Sheet, every page of a deck. A Doc's suggestions come inline
/// when the account may comment on it. The Docs API refuses them (403)
/// to an account that may only view, so that Doc is asked for in
/// Google's default mode, which for a viewer leaves them out.
pub fn native_url(kind: FileKind, file_id: &str, can_comment: bool) -> String {
    match kind {
        FileKind::Document if can_comment => format!(
            "{DOCS}/documents/{file_id}?includeTabsContent=true\
             &suggestionsViewMode=SUGGESTIONS_INLINE"
        ),
        FileKind::Document => format!("{DOCS}/documents/{file_id}?includeTabsContent=true"),
        FileKind::Spreadsheet => {
            format!("{SHEETS}/spreadsheets/{file_id}?includeGridData=true")
        }
        FileKind::Presentation => format!("{SLIDES}/presentations/{file_id}"),
    }
}

fn push_page_token(url: &mut String, page_token: Option<&str>) {
    if let Some(token) = page_token {
        url.push_str("&pageToken=");
        url.push_str(&percent_encode(token));
    }
}

// ── Requests ─────────────────────────────────────────────────────────

pub fn req_json(url: &str) -> HttpRequest {
    HttpRequest::get(HTTP_SERVICE, url)
        .header("Accept", "application/json")
        .timeout(TIMEOUT)
}

pub fn req_bytes(url: &str) -> HttpRequest {
    HttpRequest::get(HTTP_SERVICE, url).timeout(TIMEOUT)
}

/// A URL that carries its own authority (an image link from the native
/// JSON, a revision export's redirect): signed already, so no latchkey.
pub fn req_signed(url: &str) -> HttpRequest {
    req_bytes(url).plain()
}

/// Why a request came to nothing.
#[derive(thiserror::Error, Debug)]
pub enum ApiError {
    /// Nothing else on this service will fare better: latchkey holds no
    /// sign-in it will send, the credential was refused, a scope was not
    /// granted, or the API is off for the OAuth project; or latchkey sends
    /// nothing at all, for a reason signing in does not mend.
    #[error("{0}")]
    Service(String, #[source] Option<Upstream>),
    /// Google declined to export a file this large (10 MB).
    #[error("{0}")]
    ExportTooLarge(String),
    /// Google will not export this file to this account at all: its
    /// owner turned off download for those who may not edit.
    #[error("{0}")]
    ExportNotAllowed(String),
    /// 404: no such file, or not one this account can see.
    #[error("{0}")]
    NotFound(String),
    /// A plain download larger than one request takes.
    #[error("{0}")]
    TooLarge(String),
    /// About this one request: a file this account cannot read, a 5xx
    /// past its retries, a network failure.
    #[error("{0}")]
    Request(String),
}

pub fn is_service(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<ApiError>(), Some(ApiError::Service(..)))
}

pub fn is_too_large(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<ApiError>(), Some(ApiError::TooLarge(_)))
}

pub fn is_not_found(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref::<ApiError>(), Some(ApiError::NotFound(_)))
}

pub fn is_export_too_large(e: &anyhow::Error) -> bool {
    matches!(
        e.downcast_ref::<ApiError>(),
        Some(ApiError::ExportTooLarge(_))
    )
}

pub fn is_export_not_allowed(e: &anyhow::Error) -> bool {
    matches!(
        e.downcast_ref::<ApiError>(),
        Some(ApiError::ExportNotAllowed(_))
    )
}

pub async fn get_json(url: &str, lk: &LatchkeySettings) -> Result<Value> {
    let body = get(req_json(url).latchkey(lk.clone())).await?;
    serde_json::from_slice(&body)
        .with_context(|| format!("parse JSON from {}", ShownUrl::new(HTTP_SERVICE, url)))
}

/// The body as received, for bytes we keep verbatim.
pub async fn get_bytes(url: &str, lk: &LatchkeySettings) -> Result<Vec<u8>> {
    get(req_bytes(url).latchkey(lk.clone())).await
}

/// An image link from the native JSON, as the request that fetches it:
/// `None` for a link on any host but Google's content hosts, which is
/// never asked.
pub fn image_request(url: &str) -> Option<HttpRequest> {
    is_google_image_link(url).then(|| req_signed(url))
}

/// An image's bytes and the type its response names.
pub async fn get_image(req: HttpRequest) -> Result<(Vec<u8>, Option<String>)> {
    let resp = get_ok(req).await?;
    let content_type = resp.header("content-type").map(str::to_string);
    Ok((resp.body, content_type))
}

/// A revision's export. Its link answers with a redirect to a signed
/// download, which goes out plain, so the credential never follows it
/// to another host.
pub async fn get_revision_export(url: &str, lk: &LatchkeySettings) -> Result<Vec<u8>> {
    let req = req_bytes(url).latchkey(lk.clone());
    let resp = latchkey_curl_classified(&req, retryability)
        .await
        .map_err(|e| transport_error(e, url))?;
    match resp.status {
        200 => Ok(resp.body),
        301 | 302 | 303 | 307 | 308 => {
            let shown = ShownUrl::new(HTTP_SERVICE, url);
            let to = resp
                .header("location")
                .ok_or_else(|| anyhow!("GET {shown}: {} with no Location", resp.status))?;
            if !is_googleusercontent(to) {
                bail!(
                    "GET {shown}: redirected to {}, not an https googleusercontent.com link",
                    ShownUrl::new(HTTP_SERVICE, to)
                );
            }
            get(req_signed(to)).await
        }
        _ => Err(status_error(url, &resp).into()),
    }
}

/// The link a revision's `exportLinks` gives for `format`. A revision
/// names ODS `application/x-vnd.oasis.opendocument.spreadsheet`, where
/// `files.export` takes it without the `x-`.
pub fn export_link(kind: FileKind, format: ExportFormat, links: &Value) -> Option<String> {
    let (mime, _) = export_type(kind, format);
    let x_mime = mime.replacen("application/", "application/x-", 1);
    links
        .get(mime)
        .or_else(|| links.get(x_mime.as_str()))
        .and_then(Value::as_str)
        .map(str::to_string)
}

async fn get(req: HttpRequest) -> Result<Vec<u8>> {
    Ok(get_ok(req).await?.body)
}

async fn get_ok(req: HttpRequest) -> Result<HttpResponse> {
    let resp = latchkey_curl_classified(&req, retryability)
        .await
        .map_err(|e| transport_error(e, &req.url))?;
    if resp.status == 200 {
        return Ok(resp);
    }
    Err(status_error(&req.url, &resp).into())
}

fn transport_error(e: HttpError, url: &str) -> ApiError {
    let shown = ShownUrl::new(HTTP_SERVICE, url);
    match e.what_failed() {
        WhatFailed::Credential => ApiError::Service(
            format!("GET {shown}: {e}{}", sign_in_hint(url)),
            Some(Upstream::CredentialRefused),
        ),
        WhatFailed::Latchkey => ApiError::Service(format!("GET {shown}: {e}"), e.upstream()),
        WhatFailed::Service | WhatFailed::Request => match e {
            HttpError::TooLarge { .. } => ApiError::TooLarge(e.to_string()),
            other => ApiError::Request(other.to_string()),
        },
    }
}

pub fn status_error(url: &str, resp: &HttpResponse) -> ApiError {
    let body = resp.body_str();
    let message = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.chars().take(300).collect());
    let said = format!(
        "GET {}: {}: {message}",
        ShownUrl::new(HTTP_SERVICE, url),
        resp.status
    );
    let service_wide = resp.status == 401
        || (resp.status == 403
            && [
                "ACCESS_TOKEN_SCOPE_INSUFFICIENT",
                "accessNotConfigured",
                "SERVICE_DISABLED",
            ]
            .iter()
            .any(|reason| body.contains(reason)));
    if service_wide {
        ApiError::Service(
            format!("{said}{}", sign_in_hint(url)),
            Some(Upstream::CredentialRefused),
        )
    } else if resp.status == 403 && body.contains("exportSizeLimitExceeded") {
        ApiError::ExportTooLarge(said)
    } else if resp.status == 403 && body.contains("cannotExportFile") {
        ApiError::ExportNotAllowed(said)
    } else if resp.status == 404 {
        ApiError::NotFound(said)
    } else {
        ApiError::Request(said)
    }
}

/// Which latchkey service to sign in to again for `url`'s host.
fn sign_in_hint(url: &str) -> String {
    let service = KINDS
        .iter()
        .find(|k| url.starts_with(native_base(k.kind)))
        .map_or("google-drive", |k| k.latchkey_service);
    let local = format!(
        "Sign in with `latchkey auth browser {service}` and approve every scope it \
         asks for; if latchkey says it requires preparation, give it an OAuth client \
         first (`latchkey auth browser-prepare {service}`), and if Google says the API \
         is not enabled, turn it on in that client's Cloud project"
    );
    format!(". {}", datalib_etl_web::latchkey::sign_in_advice(&local))
}

fn native_base(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Document => DOCS,
        FileKind::Spreadsheet => SHEETS,
        FileKind::Presentation => SLIDES,
    }
}

/// The JSON a page of a Drive list answered, with its items under `key`
/// and the token of the next page. A page without `key` is not a
/// listing at all.
pub fn page_items(v: &Value, key: &str) -> Result<(Vec<Value>, Option<String>)> {
    let items = v
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| anyhow!("the reply carried no `{key}` list"))?;
    let next = v
        .get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    Ok((items, next))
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
    fn a_request_latchkey_will_not_send_is_service_wide() {
        let e = transport_error(
            HttpError::curl_exit(
                HTTP_SERVICE,
                &native_url(FileKind::Spreadsheet, "x", true),
                1,
                "Error: No credentials found for google-sheets.",
            ),
            &native_url(FileKind::Spreadsheet, "x", true),
        );
        assert!(matches!(e, ApiError::Service(..)), "{e}");
        assert!(e.to_string().contains("google-sheets"), "{e}");

        let url = native_url(FileKind::Document, "x", true);
        let keychain = transport_error(
            HttpError::curl_exit(
                HTTP_SERVICE,
                &url,
                1,
                "Error: Could not access the system keyring within 30 seconds \u{2014} it may be \
                 locked or unavailable.",
            ),
            &url,
        );
        assert!(matches!(keychain, ApiError::Service(_, None)), "{keychain}");
        assert!(!keychain.to_string().contains("Sign in"), "{keychain}");
    }

    #[test]
    fn a_network_failure_is_one_request() {
        let e = transport_error(HttpError::curl_exit(HTTP_SERVICE, "u", 7, ""), "u");
        assert!(matches!(e, ApiError::Request(_)), "{e}");
    }

    #[test]
    fn statuses_are_judged_by_what_they_say() {
        let url = native_url(FileKind::Document, "x", true);
        assert!(matches!(
            status_error(&url, &resp(401, "{}")),
            ApiError::Service(..)
        ));
        let scope = r#"{"error":{"code":403,"message":"Request had insufficient authentication scopes.","details":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}}"#;
        let e = status_error(&url, &resp(403, scope));
        assert!(matches!(e, ApiError::Service(..)), "{e}");
        assert!(e.to_string().contains("google-docs"), "{e}");
        let big = r#"{"error":{"code":403,"message":"This file is too large to be exported.","errors":[{"reason":"exportSizeLimitExceeded"}]}}"#;
        assert!(matches!(
            status_error(&url, &resp(403, big)),
            ApiError::ExportTooLarge(_)
        ));
        let refused = r#"{"error":{"code":403,"message":"This file cannot be exported by the user.","errors":[{"reason":"cannotExportFile"}]}}"#;
        assert!(matches!(
            status_error(&url, &resp(403, refused)),
            ApiError::ExportNotAllowed(_)
        ));
        let denied = r#"{"error":{"code":403,"message":"The caller does not have permission"}}"#;
        assert!(matches!(
            status_error(&url, &resp(403, denied)),
            ApiError::Request(_)
        ));
        assert!(matches!(
            status_error(&url, &resp(404, "{}")),
            ApiError::NotFound(_)
        ));
    }

    #[test]
    fn the_listing_asks_for_the_kinds_named() {
        let url = list_url(&[FileKind::Document], true, Some("tok"));
        assert!(
            url.contains("application%2Fvnd.google-apps.document"),
            "{url}"
        );
        assert!(!url.contains("spreadsheet"), "{url}");
        assert!(url.contains("%27me%27%20in%20owners"), "{url}");
        assert!(url.ends_with("&pageToken=tok"), "{url}");
    }

    #[test]
    fn a_revision_s_link_is_found_under_either_spelling() {
        let links = serde_json::json!({
            "application/x-vnd.oasis.opendocument.spreadsheet": "https://docs.google.com/spreadsheets/export?id=x&revision=2&exportFormat=ods",
            "application/pdf": "https://docs.google.com/spreadsheets/export?id=x&revision=2&exportFormat=pdf",
        });
        let ods = export_link(FileKind::Spreadsheet, ExportFormat::Odf, &links).unwrap();
        assert!(ods.ends_with("exportFormat=ods"), "{ods}");
        assert!(export_link(FileKind::Spreadsheet, ExportFormat::Pdf, &links).is_some());
        assert_eq!(
            export_link(FileKind::Spreadsheet, ExportFormat::Ooxml, &links),
            None
        );
    }

    #[test]
    fn every_kind_and_format_has_an_export_type() {
        for k in KINDS {
            for f in [ExportFormat::Odf, ExportFormat::Ooxml, ExportFormat::Pdf] {
                let (mime, ext) = export_type(k.kind, f);
                assert!(!mime.is_empty() && !ext.is_empty());
            }
            assert_eq!(kind_of_mime(k.mime_type), Some(k.kind));
        }
    }
}
