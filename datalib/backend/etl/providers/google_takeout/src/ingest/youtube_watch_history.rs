//! `YouTube and YouTube Music/history/watch-history.html` walker.

use datalib_etl::run_problems::RunProblems;
use datalib_etl_files::file_changes_scan;

use anyhow::Result;
use datalib_etl::progress::Progress;
use datalib_etl_files::file_checkpoint::{self, SnapshotCounts};
use serde_json::json;

use super::db::RawDb;
use super::held;
use super::mdl_html;
use super::my_activity::{lines_and_date, text_of, BODY_CELL};
use super::per_file::Occurrences;
use super::schema_raw::{ns_id, YoutubeWatchRow};
use super::time as time_parser;
use datalib_etl::doltlite_raw::WirePayload;

pub(crate) const FILE_REL: &str = "YouTube and YouTube Music/history/watch-history.html";
const SCOPE: &str = "google_takeout/youtube_watch_history";

pub async fn ingest(
    db: &RawDb,
    scan: &file_changes_scan::Listing,
    progress: &Progress,
    found: &RunProblems,
) -> Result<SnapshotCounts> {
    let n = file_checkpoint::ingest_snapshot(
        db.pool(),
        SCOPE,
        scan,
        FILE_REL,
        found.now(),
        |bytes| parse(&String::from_utf8_lossy(bytes)),
        (held::SCOPE, |file, rows| {
            held::by_rows(FILE_REL, file, rows)
        }),
    )
    .await?;
    // Every entry is a row, so the ones an earlier build passed over are
    // no longer a problem.
    found.skipped("youtube_watch_history", []);
    progress.set_message(&format!("youtube_watch_history: {}", n.written));
    Ok(n)
}

fn parse(html: &str) -> Result<Vec<YoutubeWatchRow>> {
    let cells: Vec<&str> = mdl_html::iter_cells(html).collect();
    if cells.is_empty() {
        return Err(super::unknown_layout(FILE_REL, "holds no activity cells"));
    }
    let mut seen = Occurrences::default();
    let rows: Vec<YoutubeWatchRow> = cells
        .iter()
        .map(|cell| watch(cell).unwrap_or_else(|| other_entry(cell, &mut seen)))
        .collect();
    let videos = rows.iter().filter(|r| r.video_id.is_some()).count();
    super::require_some_read(FILE_REL, cells.len(), videos)?;
    Ok(rows)
}

/// The entry as a video watched: its first link is the video, and its
/// second the channel, where it has one.
fn watch(cell: &str) -> Option<YoutubeWatchRow> {
    let mut anchors = mdl_html::iter_anchors(cell).into_iter();
    let (video_url, video_title) = anchors.next()?;
    let video_id = video_id_from_url(&video_url)?;
    let (channel_url, channel_title) = anchors.next().unzip();
    let channel_id = channel_url
        .as_deref()
        .and_then(channel_id_from_url)
        .map(str::to_string);
    let when = mdl_html::last_timestamp_chunk(cell);
    let occurred_at = when.as_deref().and_then(time_parser::parse_mdl_grid);
    let at = time_parser::instant_key(occurred_at.as_deref(), when.as_deref().unwrap_or_default());
    let payload = json!({
        "videoUrl": video_url,
        "videoId": video_id,
        "videoTitle": video_title,
        "channelUrl": channel_url,
        "channelId": channel_id,
        "channelTitle": channel_title,
        "whenStr": when,
        "html": cell,
    });
    Some(YoutubeWatchRow {
        id_and_payload: WirePayload {
            id: ns_id(&format!("youtube:watch:{video_id}:{at}")),
            payload: payload.to_string(),
        },
        occurred_at,
        video_id: Some(video_id),
        channel_id,
    })
}

/// An entry that names no video: one since removed, a community post, an
/// ad. Kept as its lines.
fn other_entry(cell: &str, seen: &mut Occurrences) -> YoutubeWatchRow {
    let body = mdl_html::div_contents(cell, BODY_CELL).unwrap_or_default();
    let (lines, when) = lines_and_date(body);
    let occurred_at = when.as_deref().and_then(time_parser::parse_mdl_grid);
    let at = time_parser::instant_key(occurred_at.as_deref(), when.as_deref().unwrap_or_default());
    let said: Vec<String> = lines.iter().map(|line| text_of(line)).collect();
    let natural = format!("{at}\u{1f}{}", said.join("\n"));
    let n = seen.next(&natural);
    let payload = json!({ "lines": lines, "whenStr": when, "html": cell });
    YoutubeWatchRow {
        id_and_payload: WirePayload {
            id: ns_id(&format!("youtube:entry:{natural}:{n}")),
            payload: payload.to_string(),
        },
        occurred_at,
        video_id: None,
        channel_id: None,
    }
}

fn video_id_from_url(url: &str) -> Option<String> {
    let key = "watch?v=";
    let start = url.find(key)? + key.len();
    let rest = &url[start..];
    let end = rest.find(['&', '#']).unwrap_or(rest.len());
    let id = &rest[..end];
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

fn channel_id_from_url(url: &str) -> Option<&str> {
    let key = "/channel/";
    let start = url.find(key)? + key.len();
    let rest = &url[start..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let id = &rest[..end];
    if id.is_empty() {
        None
    } else {
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_id_from_watch_url() {
        assert_eq!(
            video_id_from_url("https://www.youtube.com/watch?v=abc123&t=10s"),
            Some("abc123".to_string()),
        );
    }

    #[test]
    fn channel_id_from_channel_url() {
        assert_eq!(
            channel_id_from_url("https://www.youtube.com/channel/UCabc/videos"),
            Some("UCabc"),
        );
    }
}
