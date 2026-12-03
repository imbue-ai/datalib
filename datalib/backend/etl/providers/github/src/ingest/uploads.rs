//! An image uploaded to a pull request's description, a comment or a
//! review. Its body names it under `github.com/user-attachments/assets/`
//! (an older one under a repository's `/assets/`, or on
//! `user-images.githubusercontent.com`), by a uuid. latchkey signs no
//! request to `github.com`, and a private repository's upload answers no
//! one but a signed-in browser, so it is fetched the way GitHub's own
//! pages fetch it: the API's HTML of the same body names each upload's
//! copy on `private-user-images.githubusercontent.com`, by the same
//! uuid, with a token in the URL good for five minutes. That copy is
//! fetched with nothing but the URL (`datalib_remote_fetch`), so the
//! source's credential goes nowhere but the API.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use datalib_etl_forge_ingest_common::media::Hosts;
use datalib_etl_forge_ingest_common::{split_item_key, ForgeClient, ForgeError, PER_PAGE};
use datalib_etl_web::remote_media::OwnFiles;
use datalib_remote_fetch::{fetch, Fetched, Refusal, RemotePolicy};
use regex::Regex;
use serde_json::Value;

use super::BASE;

/// What GitHub's bodies mean by a URL: an upload names its asset by a
/// uuid, and no path from the root loads anything.
pub const HOSTS: Hosts = Hosts {
    own: |url| asset(url).is_some(),
    base: |_| None,
};

/// The `Accept` that has GitHub answer a body as HTML as well.
pub const FULL_JSON: &str = "application/vnd.github.full+json";

/// Where GitHub keeps an upload's signed copy. An `<img>` anywhere else
/// is not one, whatever its path says.
const SIGNED_AT: &str = "https://private-user-images.githubusercontent.com/";

/// How long a signed copy's URL is used: under its five minutes.
const SIGNED_FOR: Duration = Duration::from_secs(240);

static UUID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap()
});
static IMG_SRC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<img\s[^>]*?\bsrc="([^"]+)""#).unwrap());

/// The uuid of the upload `url` is, `None` for anything else.
pub fn asset(url: &str) -> Option<&str> {
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    let path = path.split('?').next().unwrap_or("");
    let upload = match host {
        "github.com" => {
            path.starts_with("user-attachments/assets/") || path.split('/').nth(2) == Some("assets")
        }
        "user-images.githubusercontent.com" | "private-user-images.githubusercontent.com" => true,
        _ => false,
    };
    upload
        .then(|| UUID.find_iter(path).last().map(|m| m.as_str()))
        .flatten()
}

/// `uuid → signed URL` of every upload `html` shows: an image under
/// `signed_at` whose path names a uuid.
fn signed_copies(html: &str, signed_at: &str) -> HashMap<String, String> {
    IMG_SRC
        .captures_iter(html)
        .filter_map(|c| {
            let src = datalib_html_entities::decode(&c[1]).into_owned();
            let path = src.strip_prefix(signed_at)?.split('?').next()?;
            let uuid = UUID.find_iter(path).last()?.as_str().to_string();
            Some((uuid, src))
        })
        .collect()
}

/// When a pull request's bodies were read, and `uuid → signed URL` of
/// the uploads they show.
type Copies = (Instant, HashMap<String, String>);

/// A pull request's uploads, fetched through their signed copies.
pub struct Uploads<'a> {
    pub client: &'a ForgeClient,
    signed_at: String,
    /// By pull request.
    signed: Mutex<HashMap<String, Copies>>,
}

impl<'a> Uploads<'a> {
    /// `client` sends [`FULL_JSON`].
    pub fn new(client: &'a ForgeClient) -> Self {
        Self::signed_at(client, SIGNED_AT)
    }

    /// Takes a signed copy only under `signed_at`: a test's stand-in host.
    pub fn signed_at(client: &'a ForgeClient, signed_at: &str) -> Self {
        Self {
            client,
            signed_at: signed_at.to_string(),
            signed: Mutex::default(),
        }
    }

    /// The signed URL of `uuid` in the pull request `owner`, reading its
    /// bodies' HTML again once what was read is near its end.
    async fn signed(&self, owner: &str, uuid: &str) -> Result<Option<String>, ForgeError> {
        let fresh = |at: &Instant| at.elapsed() < SIGNED_FOR;
        if let Some((at, copies)) = self.signed.lock().unwrap().get(owner) {
            if fresh(at) {
                return Ok(copies.get(uuid).cloned());
            }
        }
        let copies = self.read(owner).await?;
        let found = copies.get(uuid).cloned();
        self.signed
            .lock()
            .unwrap()
            .insert(owner.to_string(), (Instant::now(), copies));
        Ok(found)
    }

    /// Every body of the pull request `owner` as HTML: its description,
    /// its comments, its reviews and its review comments.
    async fn read(&self, owner: &str) -> Result<HashMap<String, String>, ForgeError> {
        let (repo, num) = split_item_key(owner, '#')
            .ok_or_else(|| ForgeError::Permanent(format!("{owner} is not a pull request")))?;
        let (pr, _) = self
            .client
            .get(&format!("{BASE}/repos/{repo}/pulls/{num}"))
            .await?;
        let mut records = vec![pr];
        for path in [
            format!("issues/{num}/comments"),
            format!("pulls/{num}/reviews"),
            format!("pulls/{num}/comments"),
        ] {
            let url = format!("{BASE}/repos/{repo}/{path}?per_page={PER_PAGE}");
            records.extend(self.client.paginate(&url).await?);
        }
        Ok(records
            .iter()
            .filter_map(|r| r.get("body_html").and_then(Value::as_str))
            .flat_map(|html| signed_copies(html, &self.signed_at))
            .collect())
    }
}

#[async_trait]
impl OwnFiles for Uploads<'_> {
    async fn get(
        &self,
        owner: &str,
        url: &str,
        policy: &RemotePolicy,
        max_bytes: usize,
    ) -> Result<Fetched, Refusal> {
        let uuid = asset(url).ok_or(Refusal::UpstreamStatus(404))?;
        match self.signed(owner, uuid).await {
            Ok(Some(signed)) => fetch(&signed, policy, max_bytes).await,
            // Its bodies no longer show it: the next listing drops it.
            Ok(None) => Err(Refusal::UpstreamStatus(404)),
            Err(ForgeError::Status { status, .. }) => Err(Refusal::UpstreamStatus(status)),
            Err(e) => Err(Refusal::Transport(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID_A: &str = "0f1e2d3c-4b5a-4968-8778-695a4b3c2d1e";

    /// An upload is one of GitHub's own image addresses with a uuid in
    /// its path; an avatar, a repository file and another host are not.
    #[test]
    fn an_upload_is_named_by_its_uuid() {
        for url in [
            format!("https://github.com/user-attachments/assets/{UUID_A}"),
            format!("https://github.com/starfleet/enterprise/assets/1701/{UUID_A}"),
            format!("https://user-images.githubusercontent.com/1701/74656-{UUID_A}.png"),
            format!(
                "https://private-user-images.githubusercontent.com/1701/74656-{UUID_A}.png?jwt=x"
            ),
        ] {
            assert_eq!(asset(&url), Some(UUID_A), "{url}");
        }
        for url in [
            format!("https://avatars.githubusercontent.com/u/1701?v={UUID_A}"),
            format!("https://raw.githubusercontent.com/starfleet/enterprise/main/{UUID_A}.png"),
            format!("https://cdn.example/user-attachments/assets/{UUID_A}"),
            "https://github.com/user-attachments/assets/not-a-uuid".to_string(),
        ] {
            assert_eq!(asset(&url), None, "{url}");
        }
    }

    /// The HTML GitHub answers names each upload's signed copy, its
    /// entities decoded, by the uuid its markdown names it by. An image
    /// on another host is not a copy, though its path names the uuid.
    #[test]
    fn each_upload_is_found_in_the_html_by_its_uuid() {
        let html = format!(
            r#"<p><a href="x"><img src="https://private-user-images.githubusercontent.com/1/2-{UUID_A}.png?jwt=a.b&amp;c=d" alt="shot" style="max-width: 100%;"></a>
<img src="https://camo.githubusercontent.com/abc" data-canonical-src="https://cdn.example/x.png">
<img src="https://cdn.example/{UUID_A}.png"></p>"#
        );
        let copies = signed_copies(&html, SIGNED_AT);
        assert_eq!(
            copies,
            HashMap::from([(
                UUID_A.to_string(),
                format!("https://private-user-images.githubusercontent.com/1/2-{UUID_A}.png?jwt=a.b&c=d")
            )])
        );
    }
}
