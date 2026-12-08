//! Slack HTTP fixture synthesizer.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl_web::http::{HttpRequest, HttpResponse, HttpService};
use datalib_etl_web::synthesize::{json_response, write_fixture, SynthesizeReport, Synthesizer};
use serde_json::Value;

use crate::ingest::api::{build_url, served};
use crate::ingest::emoji::image_request;
use crate::ingest::shapes::M_EMOJI;

pub struct SlackSynth {
    pub api_dir: PathBuf,
}

impl SlackSynth {
    pub fn new(api_dir: impl Into<PathBuf>) -> Self {
        Self {
            api_dir: api_dir.into(),
        }
    }
}

fn req_for(method: &str, params: &BTreeMap<String, String>) -> HttpRequest {
    HttpRequest::get(HttpService::Slack, build_url(method, params))
}

fn parse_params(rec: &Value) -> BTreeMap<String, String> {
    rec.get("params")
        .and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

impl Synthesizer for SlackSynth {
    fn name(&self) -> &'static str {
        "slack"
    }

    fn synthesize(&self, out_root: &Path) -> Result<SynthesizeReport> {
        let raw_root = self.api_dir.join("raw_api");
        if !raw_root.is_dir() {
            return Ok(SynthesizeReport::default());
        }
        let mut count = 0usize;
        let mut files_served = BTreeMap::new();
        let mut method_dirs: Vec<PathBuf> = fs::read_dir(&raw_root)
            .with_context(|| format!("read {}", raw_root.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        method_dirs.sort();

        for method_dir in method_dirs {
            let method = method_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if method.is_empty() {
                continue;
            }
            let mut files: Vec<PathBuf> = fs::read_dir(&method_dir)
                .with_context(|| format!("read {}", method_dir.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("jsonl"))
                .collect();
            files.sort();
            for path in files {
                let f =
                    fs::File::open(&path).with_context(|| format!("open {}", path.display()))?;
                for (i, line) in BufReader::new(f).lines().enumerate() {
                    let line =
                        line.with_context(|| format!("read {}:{}", path.display(), i + 1))?;
                    if line.trim().is_empty() {
                        continue;
                    }
                    let rec: Value = serde_json::from_str(&line)
                        .with_context(|| format!("parse {}:{}", path.display(), i + 1))?;
                    let params = parse_params(&rec);
                    let response = rec.get("response").cloned().unwrap_or(Value::Null);
                    collect_served_files(&response, &mut files_served);
                    let req = req_for(&method, &params);
                    write_fixture(out_root, &req, &json_response(&response))?;
                    count += 1;
                }
            }
        }

        count += self.emoji_images(&raw_root, out_root)?;
        count += self.file_bytes(&files_served, out_root)?;
        Ok(SynthesizeReport {
            fixtures_written: count,
        })
    }
}

/// Every file object a recorded response holds that the download would
/// fetch, by its id: the URL it would fetch and the type it names.
fn collect_served_files(v: &Value, out: &mut BTreeMap<String, (String, String)>) {
    match v {
        Value::Object(obj) => {
            for file in obj
                .get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some((id, url)) = served(file) {
                    let mimetype = file.get("mimetype").and_then(Value::as_str).unwrap_or("");
                    out.insert(id.to_string(), (url.to_string(), mimetype.to_string()));
                }
            }
            obj.values()
                .for_each(|child| collect_served_files(child, out));
        }
        Value::Array(items) => items
            .iter()
            .for_each(|child| collect_served_files(child, out)),
        _ => {}
    }
}

impl SlackSynth {
    /// One fixture for each `media/<file id>/<name>` beside `raw_api/`,
    /// at the URL the recorded file object with that id is fetched from.
    fn file_bytes(
        &self,
        served: &BTreeMap<String, (String, String)>,
        out_root: &Path,
    ) -> Result<usize> {
        let media = self.api_dir.join("media");
        if !media.is_dir() {
            return Ok(0);
        }
        let mut count = 0;
        for entry in fs::read_dir(&media).with_context(|| format!("read {}", media.display()))? {
            let dir = entry?.path();
            let id = dir.file_name().and_then(|s| s.to_str()).unwrap_or_default();
            let (url, mimetype) = served.get(id).with_context(|| {
                format!(
                    "{}: no recorded message serves a file with this id",
                    dir.display()
                )
            })?;
            let files: Vec<PathBuf> = fs::read_dir(&dir)
                .with_context(|| format!("read {}", dir.display()))?
                .map(|e| e.map(|e| e.path()))
                .collect::<std::io::Result<_>>()?;
            let [file] = files.as_slice() else {
                anyhow::bail!("{}: holds {} files, not one", dir.display(), files.len());
            };
            let resp = HttpResponse {
                status: 200,
                headers: [("content-type".to_string(), mimetype.clone())].into(),
                body: fs::read(file).with_context(|| format!("read {}", file.display()))?,
                duration_ms: 0,
            };
            write_fixture(
                out_root,
                &HttpRequest::get(HttpService::Slack, url.as_str()),
                &resp,
            )?;
            count += 1;
        }
        Ok(count)
    }

    /// One fixture for each image a recorded `emoji.list` names that
    /// `emoji_images/<name>.<ext>` holds, beside `raw_api/`.
    fn emoji_images(&self, raw_root: &Path, out_root: &Path) -> Result<usize> {
        let images = self.api_dir.join("emoji_images");
        let listings = raw_root.join(M_EMOJI);
        if !images.is_dir() || !listings.is_dir() {
            return Ok(0);
        }
        let mut count = 0;
        for entry in
            fs::read_dir(&listings).with_context(|| format!("read {}", listings.display()))?
        {
            let path = entry?.path();
            let text =
                fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let rec: Value = serde_json::from_str(line)
                    .with_context(|| format!("parse a line of {}", path.display()))?;
                let Some(listed) = rec.pointer("/response/emoji").and_then(Value::as_object) else {
                    continue;
                };
                for (name, url) in listed {
                    let Some(url) = url.as_str().filter(|u| !u.starts_with("alias:")) else {
                        continue;
                    };
                    let ext = url.rsplit_once('.').map_or("", |(_, e)| e);
                    let file = images.join(format!("{name}.{ext}"));
                    if !file.is_file() {
                        continue;
                    }
                    let req = image_request(url)
                        .with_context(|| format!("{name}'s image is not on Slack's image hosts"))?;
                    let content_type = match ext {
                        "png" => "image/png",
                        "gif" => "image/gif",
                        "jpg" | "jpeg" => "image/jpeg",
                        other => anyhow::bail!("{name}: no image type for .{other}"),
                    };
                    let resp = HttpResponse {
                        status: 200,
                        headers: [("content-type".to_string(), content_type.to_string())].into(),
                        body: fs::read(&file)
                            .with_context(|| format!("read {}", file.display()))?,
                        duration_ms: 0,
                    };
                    write_fixture(out_root, &req, &resp)?;
                    count += 1;
                }
            }
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_web::http::{fixture_key, HttpResponse};
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn emits_one_fixture_per_recorded_call() {
        let d = tempdir().unwrap();
        let api = d.path().join("slack_api");
        let auth_dir = api.join("raw_api/auth.test");
        fs::create_dir_all(&auth_dir).unwrap();
        fs::write(
            auth_dir.join("run-1.jsonl"),
            serde_json::to_string(&json!({
                "method": "auth.test",
                "params": {},
                "response": {"ok": true, "user_id": "U1"}
            }))
            .unwrap(),
        )
        .unwrap();

        let hist_dir = api.join("raw_api/conversations.history");
        fs::create_dir_all(&hist_dir).unwrap();
        let mut hist = String::new();
        hist.push_str(&serde_json::to_string(&json!({
            "method": "conversations.history",
            "params": {"channel": "C1", "limit": "100"},
            "response": {"ok": true, "messages": [{"ts": "1.0"}], "response_metadata": {"next_cursor": "c2"}}
        })).unwrap());
        hist.push('\n');
        hist.push_str(
            &serde_json::to_string(&json!({
                "method": "conversations.history",
                "params": {"channel": "C1", "limit": "100", "cursor": "c2"},
                "response": {"ok": true, "messages": [{"ts": "2.0"}]}
            }))
            .unwrap(),
        );
        fs::write(hist_dir.join("run-1.jsonl"), hist).unwrap();

        let out = d.path().join("playback");
        let report = SlackSynth::new(&api).synthesize(&out).unwrap();
        assert_eq!(report.fixtures_written, 3);

        // Spot-check that the second history page fixture is keyed by
        // the URL including the cursor param.
        let mut params = BTreeMap::new();
        params.insert("channel".to_string(), "C1".to_string());
        params.insert("limit".to_string(), "100".to_string());
        params.insert("cursor".to_string(), "c2".to_string());
        let req = req_for("conversations.history", &params);
        let p = out.join("slack").join(fixture_key(&req));
        assert!(p.exists());
        let resp: HttpResponse = serde_json::from_slice(&fs::read(p).unwrap()).unwrap();
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["messages"][0]["ts"], "2.0");
    }

    /// A file's bytes under `media/` are served at the URL its recorded
    /// message names, so a sync with media on downloads them; bytes no
    /// recorded message serves are an error, not a tape nothing asks for.
    #[test]
    fn serves_a_files_bytes_at_the_url_its_message_names() {
        const URL: &str = "https://files.slack.com/files-pri/T1-F1/download/shield.png";
        let d = tempdir().unwrap();
        let api = d.path().join("slack_api");
        let hist_dir = api.join("raw_api/conversations.history");
        fs::create_dir_all(&hist_dir).unwrap();
        let message = json!({"ts": "1.0", "files": [
            {"id": "F1", "mimetype": "image/png", "url_private_download": URL},
            {"id": "F2", "mimetype": "application/pdf"},
        ]});
        fs::write(
            hist_dir.join("run-1.jsonl"),
            serde_json::to_string(&json!({
                "params": {"channel": "C1"},
                "response": {"ok": true, "messages": [message]}
            }))
            .unwrap(),
        )
        .unwrap();
        fs::create_dir_all(api.join("media/F1")).unwrap();
        fs::write(api.join("media/F1/shield.png"), b"png bytes").unwrap();

        let out = d.path().join("playback");
        let report = SlackSynth::new(&api).synthesize(&out).unwrap();
        assert_eq!(report.fixtures_written, 2);
        let req = HttpRequest::get(HttpService::Slack, URL);
        let resp: HttpResponse =
            serde_json::from_slice(&fs::read(out.join("slack").join(fixture_key(&req))).unwrap())
                .unwrap();
        assert_eq!(
            (resp.status, resp.body.as_slice()),
            (200, b"png bytes".as_slice())
        );

        fs::create_dir_all(api.join("media/F2")).unwrap();
        fs::write(api.join("media/F2/spec.pdf"), b"pdf").unwrap();
        let err = SlackSynth::new(&api).synthesize(&out).unwrap_err();
        assert!(
            format!("{err:#}").contains("no recorded message serves"),
            "{err:#}"
        );
    }
}
