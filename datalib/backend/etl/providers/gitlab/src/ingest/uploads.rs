//! An image uploaded to a merge request's description or a note. Its
//! body names it by a path from the root, `/uploads/<secret>/<file>`,
//! which GitLab reads under the project, so it is keyed as
//! `https://gitlab.com/<project>/uploads/<secret>/<file>`. That address
//! answers only a signed-in browser, and latchkey signs only the API, so
//! it is fetched from the API's route for the same file,
//! `projects/<project>/uploads/<secret>/<file>`, as the source's own
//! account. GitLab sends every such file as `application/octet-stream`;
//! its type is read from its name, and only media is kept.

use std::sync::LazyLock;

use async_trait::async_trait;
use datalib_etl_forge_ingest_common::media::Hosts;
use datalib_etl_forge_ingest_common::{split_item_key, ForgeClient, ForgeError};
use datalib_etl_web::http::HttpError;
use datalib_etl_web::remote_media::OwnFiles;
use datalib_remote_fetch::{media_type, Fetched, Refusal, RemotePolicy};
use regex::Regex;

use super::BASE;

/// Where a project's pages are, by its full path.
const WEB: &str = "https://gitlab.com";

/// What GitLab's bodies mean by a URL: an upload is under its project's
/// `/uploads/`, and a path from the root is under the project.
pub const HOSTS: Hosts = Hosts {
    own: |url| upload(url).is_some(),
    base: |owner| split_item_key(owner, '!').map(|(project, _)| format!("{WEB}/{project}")),
};

static UPLOAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https://gitlab\.com/(.+?)/uploads/([0-9a-f]{32})/([^/?]+)$").unwrap()
});

/// The project, secret and file name of the upload `url` is; `None` for
/// anything else.
pub fn upload(url: &str) -> Option<(&str, &str, &str)> {
    let c = UPLOAD.captures(url)?;
    Some((c.get(1)?.as_str(), c.get(2)?.as_str(), c.get(3)?.as_str()))
}

/// Where the API serves the upload `url` is.
fn api_url(url: &str) -> Option<String> {
    let (project, secret, file) = upload(url)?;
    let project = urlencoding::encode(project);
    Some(format!("{BASE}/projects/{project}/uploads/{secret}/{file}"))
}

/// A merge request's uploads, fetched from the API.
pub struct Uploads<'a> {
    pub client: &'a ForgeClient,
}

#[async_trait]
impl OwnFiles for Uploads<'_> {
    async fn get(
        &self,
        _owner: &str,
        url: &str,
        _policy: &RemotePolicy,
        max_bytes: usize,
    ) -> Result<Fetched, Refusal> {
        let api = api_url(url).ok_or(Refusal::UpstreamStatus(404))?;
        let content_type = mime_guess::from_path(url)
            .first()
            .map(|m| m.essence_str().to_string())
            .unwrap_or_default();
        let content_type = media_type(&content_type)?;
        match self.client.get_file(&api, max_bytes as u64).await {
            Ok(resp) if resp.status == 200 => Ok(Fetched {
                content_type,
                body: resp.body,
            }),
            Ok(resp) => Err(Refusal::UpstreamStatus(resp.status)),
            Err(ForgeError::Transport(HttpError::TooLarge { .. })) => Err(Refusal::TooLarge),
            Err(e) => Err(Refusal::Transport(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    /// A body's `/uploads/…` path is keyed under its merge request's
    /// project, and that key is an upload the API serves; an avatar,
    /// another host and a path without a secret are not uploads.
    #[test]
    fn an_upload_is_keyed_under_its_project_and_fetched_from_the_api() {
        let base = (HOSTS.base)("starfleet/enterprise!1701").unwrap();
        let url = format!("{base}/uploads/{SECRET}/warp%20core.png");
        assert_eq!(
            url,
            format!("https://gitlab.com/starfleet/enterprise/uploads/{SECRET}/warp%20core.png")
        );
        assert!((HOSTS.own)(&url));
        assert_eq!(
            api_url(&url).unwrap(),
            format!(
                "https://gitlab.com/api/v4/projects/starfleet%2Fenterprise/uploads/{SECRET}/warp%20core.png"
            )
        );
        for other in [
            "https://gitlab.com/uploads/-/system/user/avatar/1701/avatar.png".to_string(),
            format!("https://cdn.example/starfleet/enterprise/uploads/{SECRET}/a.png"),
            "https://gitlab.com/starfleet/enterprise/uploads/abc/a.png".to_string(),
        ] {
            assert!(!(HOSTS.own)(&other), "{other}");
        }
    }
}
