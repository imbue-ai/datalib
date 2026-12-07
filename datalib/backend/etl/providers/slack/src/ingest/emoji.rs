//! The workspace's custom emoji: `emoji.list` names each and the image
//! Slack hosts for it, and the images are fetched into the blob CAS
//! after the walk, so a rendered message draws an emoji Slack draws as a
//! picture as that picture (INGEST.md § "Custom emoji").

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tracing::info;

use datalib_etl::download_problems::RunProblem;
use datalib_etl_web::http::{latchkey_curl, HttpError, HttpRequest, HttpService, LatchkeySettings};
use datalib_etl_web::remote_media::OwnFiles;
use datalib_remote_fetch::{media_type, target, Fetched, Refusal, RemotePolicy};
use datalib_time::IsoOffsetTimestamp;

use super::db::RawDb;
use super::shapes::M_EMOJI;
use super::{
    ask_unless_refused, call, empty_params, interrupted, listing_problem, refusal_problem, Optional,
};

const SWEEP: &str = "emoji";

const WITHOUT_EMOJI: &str = "until then the workspace's custom emoji are not listed, and a \
                             message shows one it has not listed as its `:name:`";

/// `emoji.list`, at most once per `list_every`, like the user listing:
/// the workspace adds an emoji now and then, and a message naming one
/// not listed yet shows its `:name:` until the next listing. What could
/// not be listed is a problem row, never a failed run.
pub(super) async fn list(
    db: &RawDb,
    now: &DateTime<Utc>,
    stamp: &IsoOffsetTimestamp,
    list_every: chrono::Duration,
    progress: &datalib_etl::progress::Progress,
    latchkey: &LatchkeySettings,
) -> Result<Option<RunProblem>> {
    if let Some(age) = db.manifest_sweep_age(SWEEP, now).await? {
        if age < list_every {
            info!(
                event = "slack_fetch_emoji_skipped",
                reason = "ttl",
                age_s = age.num_seconds().max(0),
                "the custom emoji listing is fresh enough; not re-listing"
            );
            return Ok(None);
        }
    }
    progress.set_message(M_EMOJI);
    let no_params = empty_params();
    let answer = ask_unless_refused(db, M_EMOJI, now, call(M_EMOJI, &no_params, latchkey)).await?;
    let resp = match answer {
        Optional::Answered(resp) => resp,
        Optional::Failed(e) if interrupted(&e) => return Ok(None),
        Optional::Failed(e) => return Ok(Some(listing_problem(M_EMOJI, &e))),
        Optional::Refused { since } => {
            return Ok(Some(refusal_problem(M_EMOJI, since, WITHOUT_EMOJI)))
        }
    };
    let listed = resp
        .get("emoji")
        .and_then(serde_json::Value::as_object)
        .with_context(|| format!("{M_EMOJI}: no `emoji` object"));
    let listed = match listed {
        Ok(listed) => listed,
        Err(e) => return Ok(Some(listing_problem(M_EMOJI, &e))),
    };
    let stored = db.store_custom_emoji(listed, stamp).await?;
    info!(
        event = "slack_fetch_emoji_done",
        emoji = stored,
        "listed the workspace's custom emoji"
    );
    db.record_manifest_sweep(SWEEP, now).await?;
    Ok(None)
}

/// Where Slack serves the workspace's emoji images. Only its own hosts
/// are asked, over https and with no credential: the address came from
/// upstream, and the image is public.
const IMAGE_HOSTS: &str = ".slack-edge.com";

/// The request for an emoji's image at `url`, through the same HTTP layer
/// as the API so a playback tree answers it; `None` for an address not
/// on Slack's image hosts.
pub fn image_request(url: &str) -> Option<HttpRequest> {
    let parsed = target(url).ok()?;
    let host = parsed.host_str()?;
    let slacks = parsed.scheme() == "https"
        && parsed.port().is_none()
        && parsed.username().is_empty()
        && host.ends_with(IMAGE_HOSTS);
    slacks.then(|| HttpRequest::get(HttpService::Slack, url).plain())
}

/// How an emoji's image is fetched: [`image_request`], and the answer
/// only when it is an image.
pub struct Images;

#[async_trait]
impl OwnFiles for Images {
    async fn get(
        &self,
        _name: &str,
        url: &str,
        _policy: &RemotePolicy,
        max_bytes: usize,
    ) -> std::result::Result<Fetched, Refusal> {
        let req = image_request(url)
            .ok_or_else(|| Refusal::Transport("not one of Slack's image hosts".into()))?
            .max_bytes(max_bytes as u64);
        let resp = match latchkey_curl(&req).await {
            Ok(resp) => resp,
            Err(HttpError::TooLarge { .. }) => return Err(Refusal::TooLarge),
            Err(e) => return Err(Refusal::Transport(e.to_string())),
        };
        if resp.status != 200 {
            return Err(Refusal::UpstreamStatus(resp.status));
        }
        let content_type = media_type(resp.header("content-type").unwrap_or_default())?;
        Ok(Fetched {
            content_type,
            body: resp.body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slacks_image_hosts_are_asked() {
        for url in [
            "https://emoji.slack-edge.com/T1/ferengi-dance/0123abcd.gif",
            "https://a.slack-edge.com/production-standard-emoji-assets/15.0/apple-large/1f44d.png",
        ] {
            assert!(image_request(url).is_some(), "{url}");
        }
        for url in [
            "http://emoji.slack-edge.com/T1/ferengi-dance/0123abcd.gif",
            "https://emoji.slack-edge.com:8443/T1/ferengi-dance/0123abcd.gif",
            "https://user@emoji.slack-edge.com/T1/x.gif",
            "https://evilslack-edge.com/x.gif",
            "https://slack-edge.com.example/x.gif",
            "https://emoji.example.com/x.gif",
            "not a url",
        ] {
            assert!(image_request(url).is_none(), "{url}");
        }
    }
}
