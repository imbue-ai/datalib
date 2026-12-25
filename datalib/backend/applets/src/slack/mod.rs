//! The Slack applet: browse a mirrored workspace the way the Slack app
//! is laid out.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_sql::sql;
use serde::Serialize;

/// The component module, baked in at compile time so the binary is the
/// only artifact that has to ship.
const COMPONENT_JS: &str = include_str!("component.js");

/// Member name inside the applet's namespace — `comp.<ns>.channels`.
/// Unique only within this applet's own namespace, which is the point:
/// no other applet can collide with it.
const COMPONENT_NAME: &str = "channels";

// Write mode

/// A `<name>.json` in a namespace directory. The same document a person
/// would write by hand into `system/frontend/user/`.
#[derive(Serialize)]
struct ComponentMeta {
    title: String,
    description: String,
    component_hash: String,
    component_args: Vec<String>,
    icon: &'static str,
}

pub fn write_frontend(dir: &Path, params: &serde_json::Value) -> Result<()> {
    // The namespace is the directory's own name.
    let namespace = dir
        .file_name()
        .and_then(|s| s.to_str())
        .context("--frontend-dir needs a path whose last segment is the namespace")?
        .to_string();

    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;

    // The component's own bytes name it. Every instance computes the
    // same digest, so two namespaces holding this component resolve to
    // one `/modules/<hash>` URL and the browser evaluates it once.
    let hash = blake3_hex(COMPONENT_JS.as_bytes());
    let js = dir.join(format!("{hash}.js"));
    if !js.exists() {
        datalib_runtime::atomic::write(&js, COMPONENT_JS.as_bytes())
            .with_context(|| format!("write {}", js.display()))?;
    }

    let label = str_param(params, "workspace").unwrap_or_else(|| namespace.clone());
    let meta = ComponentMeta {
        title: format!("Slack — {label}"),
        description: format!("Browse the channels mirrored into {label}."),
        component_hash: hash,
        // The gallery builds `comp.<namespace>.channels("<namespace>")`
        // from this. The argument tells the component which backend
        // prefix to call, and it is per-instance — which is why the
        // namespace had to be discoverable at all.
        component_args: vec![namespace],
        icon: "slack",
    };
    let meta_path = dir.join(format!("{COMPONENT_NAME}.json"));
    std::fs::write(&meta_path, serde_json::to_string_pretty(&meta)?)
        .with_context(|| format!("write {}", meta_path.display()))?;
    Ok(())
}

fn str_param(params: &serde_json::Value, key: &str) -> Option<String> {
    params.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

// The data

#[derive(Serialize, Default)]
struct ChannelsResponse {
    workspace: String,
    channels: Vec<Channel>,
    /// Paths that could not be read. Non-empty means the listing is
    /// partial, which the card says out loud rather than presenting a
    /// truncated list as complete.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct Channel {
    name: String,
    /// Rendered documents in this channel. Slack renders one document
    /// per thread, so this is the thread count.
    threads: usize,
    messages: usize,
}

#[derive(Serialize, Default)]
struct ChannelResponse {
    channel: String,
    threads: Vec<Thread>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

/// One thread as the channel view shows it: its opening message, and
/// how many replies are hiding behind it.
#[derive(Serialize)]
struct Thread {
    /// The document holding the whole conversation —
    /// `documentView("<document_uuid>")`.
    document_uuid: String,
    /// Who wrote the opening message, when, and what it said.
    author: String,
    created_at: String,
    text: String,
    /// Messages after the opening one. Zero means there is nothing more
    /// to open, which is what the card keys the "N replies" link on.
    replies: usize,
}

#[derive(Default)]
struct ThreadData {
    /// The `(sort_key, uuid)` of the first message seen in that order,
    /// and that message's fields.
    opening: Option<(String, String)>,
    author: String,
    text: String,
    when_raw: String,
    when: Option<jiff::Timestamp>,
    messages: usize,
}

fn when_key(created_at: &str) -> Option<jiff::Timestamp> {
    datalib_time::parse_strict(created_at)
        .ok()
        .map(|t| t.timestamp())
}

type Channels = BTreeMap<String, BTreeMap<String, ThreadData>>;

fn scan(tree: &Path) -> (Channels, Vec<String>) {
    let mut by_channel: Channels = BTreeMap::new();
    let mut warnings: Vec<String> = Vec::new();

    // One query: the renderer writes its rows and its nodes into the
    // source's `indexed_markdown.doltlite_db`, so each row's thread and
    // the channel above the thread are a `SELECT`. A message's `preview`
    // is already one line and capped, which is what a thread's label
    // wants.
    let store_path = datalib_etl_render::indexed_markdown::path_for(tree);
    if !store_path.is_file() {
        // No store: either nothing has rendered yet (the card shows its
        // first-run message) or the tree is elsewhere. Both are an empty
        // listing, not a failure.
        return (by_channel, warnings);
    }
    let rows = match read_rows(&store_path) {
        Ok(rows) => rows,
        Err(e) => {
            // The listing below would be empty, and an empty listing
            // reads as authoritative — say so instead.
            warnings.push(format!("{}: {e:#}", store_path.display()));
            return (by_channel, warnings);
        }
    };

    for (channel, md, message, when_raw, author, text) in rows {
        let thread = by_channel
            .entry(channel)
            .or_default()
            .entry(md)
            .or_default();

        // A message sits directly under its thread; the thread's own row
        // and a reaction, under its message, do not.
        if let Some(at) = message {
            thread.messages += 1;
            if thread.opening.as_ref().is_none_or(|prev| at < *prev) {
                thread.opening = Some(at);
                thread.author = author;
                thread.text = text;
                thread.when = when_key(&when_raw);
                thread.when_raw = when_raw;
            }
        } else if thread.when.is_none() {
            // The document row, when no message has landed yet.
            thread.when = when_key(&when_raw);
            thread.when_raw = when_raw;
        }
    }
    (by_channel, warnings)
}

/// A row of a thread: its channel, its thread, its `(sort_key, uuid)` where
/// it is a message, when, who and what.
type ThreadRow = (
    String,
    String,
    Option<(String, String)>,
    String,
    String,
    String,
);

fn read_rows(store: &Path) -> anyhow::Result<Vec<ThreadRow>> {
    use sqlx::Row as _;
    // `blocking` copes with both situations this applet is in: no
    // ambient runtime when serving (a plain blocking TCP accept loop),
    // and an ambient one under test.
    datalib_etl_render::indexed_markdown::blocking(async {
        // The render step owns this store; a reader that opened it
        // writably would discard its in-flight rows and fail its
        // commits (datalib/backend/etl/README.md, "Connection pools").
        // And it reads at HEAD, not the working set, so a render pass in
        // flight is not half-served.
        let Some(reader) = datalib_etl::doltlite_raw::open_reader(store, None).await? else {
            return Ok(Vec::new());
        };
        let pool = reader.pool();
        let rows = sql!(
            "applets.slack.list_message_rows",
            "SELECT c.name, g.document_uuid, g.parent_uuid = g.document_uuid, g.sort_key, \
                        g.uuid, IFNULL(g.created_at, ''), IFNULL(g.author, ''), g.preview \
                 FROM datalib_nodes g \
                 JOIN datalib_nodes d ON d.uuid = g.document_uuid \
                 JOIN datalib_nodes c ON c.uuid = d.parent_uuid \
                 WHERE c.search_key = 'channel' AND c.name IS NOT NULL"
        )
        .query()
        .fetch_all(pool)
        .await?;
        let out = rows
            .into_iter()
            .map(|r| {
                Ok((
                    r.try_get::<String, _>(0)?,
                    r.try_get::<String, _>(1)?,
                    r.try_get::<bool, _>(2)?
                        .then(|| Ok::<_, sqlx::Error>((r.try_get(3)?, r.try_get(4)?)))
                        .transpose()?,
                    r.try_get::<String, _>(5)?,
                    r.try_get::<String, _>(6)?,
                    r.try_get::<String, _>(7)?,
                ))
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        reader.close().await;
        Ok(out)
    })
}

fn channels_response(tree: &Path, workspace: &str) -> ChannelsResponse {
    let (by_channel, warnings) = scan(tree);
    let channels = by_channel
        .into_iter()
        .map(|(name, threads)| Channel {
            name,
            threads: threads.len(),
            messages: threads.values().map(|t| t.messages).sum(),
        })
        .collect();
    ChannelsResponse {
        workspace: workspace.to_string(),
        channels,
        warnings,
    }
}

fn channel_response(tree: &Path, channel: &str) -> ChannelResponse {
    let (by_channel, warnings) = scan(tree);
    let mut threads: Vec<Thread> = by_channel
        .get(channel)
        .map(|m| {
            m.iter()
                .map(|(md, t)| Thread {
                    document_uuid: md.clone(),
                    author: t.author.clone(),
                    created_at: t.when_raw.clone(),
                    text: t.text.clone(),
                    // Everything after the opening message.
                    replies: t.messages.saturating_sub(1),
                })
                .collect()
        })
        .unwrap_or_default();
    // Oldest first, the way a channel reads. Ties break on the uuid so
    // the order is identical on every request over unchanged data (the
    // query that reads the rows has no `ORDER BY`).
    threads.sort_by(|a, b| {
        when_key(&a.created_at)
            .cmp(&when_key(&b.created_at))
            .then_with(|| a.document_uuid.cmp(&b.document_uuid))
    });
    ChannelResponse {
        channel: channel.to_string(),
        threads,
        warnings,
    }
}

// Serve mode

pub fn serve(
    socket: std::path::PathBuf,
    params: &serde_json::Value,
    read_only: bool,
) -> Result<()> {
    let tree = str_param(params, "tree")
        .context("params.tree is required: which render_markdown tree this instance reads")?;
    let workspace = str_param(params, "workspace")
        // The applet id is what the gateway calls this instance, so it
        // is the right fallback label.
        .or_else(|| std::env::var(datalib_env::DATALIB_APPLET_ID).ok())
        .unwrap_or_else(|| "slack".to_string());
    let tree_path = std::path::PathBuf::from(&tree);

    let listener = std::os::unix::net::UnixListener::bind(&socket)
        .with_context(|| format!("listen on {}", socket.display()))?;
    let gate = crate::gate::Gate::from_env(read_only, {
        use crate::route_list::Verb::Get;
        vec![(Get, "/channels"), (Get, "/channel"), (Get, "/health")]
    })?;
    tracing::info!(socket = %socket.display(), tree = %tree, "listening");
    // Written and listening, in that order — now the gateway may look.
    crate::print_ready(&gate);

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if let Err(e) = handle(stream, &tree_path, &workspace, &gate) {
            tracing::error!(error = %format!("{e:#}"), "a request failed");
        }
    }
    Ok(())
}

fn handle(
    mut stream: std::os::unix::net::UnixStream,
    tree: &Path,
    workspace: &str,
    gate: &crate::gate::Gate,
) -> Result<()> {
    let mut buf = [0u8; 8192];
    let n = stream.read(&mut buf)?;
    let head = String::from_utf8_lossy(&buf[..n]);
    let mut request_line = head.lines().next().unwrap_or("").split_whitespace();
    let method = axum::http::Method::from_bytes(request_line.next().unwrap_or("").as_bytes())
        .unwrap_or_default();
    let target = request_line.next().unwrap_or("/");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    let header = |name: &str| header_value(&head, name);

    let (status, body, rows_read) = if !gate.admits(header(crate::gate::SECRET_HEADER)) {
        (401, crate::gate::REFUSAL.to_string(), None)
    } else if !gate.allows(&method, path) {
        (403, crate::gate::Gate::refusal(&method, path), None)
    } else {
        let (answer, rows_read) =
            datalib_sql_work::counted_blocking(|| answer(tree, workspace, path, query));
        let (status, body) = answer?;
        (status, body, rows_read)
    };

    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        _ => "Not Found",
    };
    let rows_read = rows_read
        .map(|c| {
            format!(
                "{}: {}\r\n{}: {}\r\n",
                datalib_sql_work::ROWS_READ_HEADER,
                c.rows,
                datalib_sql_work::SQL_WORK_HEADER,
                datalib_sql_work::header_value(&c.statements)
            )
        })
        .unwrap_or_default();
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{rows_read}Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()?;
    Ok(())
}

fn answer(tree: &Path, workspace: &str, path: &str, query: &str) -> Result<(u16, String)> {
    Ok(match path {
        // Level 1.
        "/channels" => {
            let resp = channels_response(tree, workspace);
            warn(&resp.warnings);
            (200, serde_json::to_string(&resp)?)
        }
        // Level 2: one channel's threads, each with its opening
        // message. Level 3 is the rendered document itself, which the
        // card opens through `documentView` — no endpoint needed.
        "/channel" => match query_param(query, "name") {
            Some(channel) => {
                let resp = channel_response(tree, &channel);
                warn(&resp.warnings);
                (200, serde_json::to_string(&resp)?)
            }
            None => (
                400,
                serde_json::json!({ "error": "/channel needs ?name=<channel>" }).to_string(),
            ),
        },
        // A readiness probe the gateway may use once it wants something
        // stronger than "the port accepts".
        "/health" => (200, r#"{"ok":true}"#.to_string()),
        _ => (
            404,
            serde_json::json!({ "error": format!("no route {path}") }).to_string(),
        ),
    })
}

/// One header's value out of a raw request head, by case-insensitive
/// name. Only the first request line and its headers are read: the body,
/// if any, follows the blank line.
fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .skip(1)
        .take_while(|l| !l.is_empty())
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
}

fn warn(warnings: &[String]) {
    for w in warnings {
        tracing::warn!(detail = %w, "part of the Slack tree is unreadable");
    }
}

/// Percent-decode a query value. Channel names begin with `#`, which a
/// URL would otherwise read as a fragment delimiter, so the caller
/// encodes and this undoes it.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                Ok(v) => {
                    out.push(v);
                    i += 3;
                }
                Err(_) => {
                    out.push(b[i]);
                    i += 1;
                }
            },
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| percent_decode(v))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::providers::Provider;

    /// `rows` as the thread `md`, under the channel `channel` names.
    fn put_thread(
        dir: &Path,
        md: &str,
        channel: &str,
        mut rows: Vec<datalib_schema::datalib_nodes::DatalibNode>,
    ) {
        use datalib_etl_render::grid_index::{RenderedDocument, RenderedNode};
        use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
        use datalib_schema::data_nodes::DataNodeRow;
        use datalib_schema::kinds::{Kind, NodeKey};

        let channel_uuid = format!("channel-{channel}");
        let channel_node = DataNodeRow::new(
            channel_uuid.as_str(),
            "slack",
            Kind::new("Slack Channel").found_by(NodeKey::Channel),
        )
        .named(Some(channel.to_string()));
        let mut thread = DataNodeRow::new(md, "slack", Kind::new("Slack Thread"));
        thread.parent_uuid = Some(channel_uuid);
        for row in rows.iter_mut() {
            if row.uuid == md {
                row.set_node(&thread);
            } else {
                row.parent_uuid = Some(md.to_string());
            }
        }
        let store =
            IndexedMarkdownStore::open(dir, datalib_schema::providers::Provider::Test).unwrap();
        store
            .put_nodes(vec![RenderedNode::new(
                channel_node,
                Provider::Slack,
                "Slack",
                "channels",
                1,
            )
            .into()])
            .unwrap();
        store
            .put_document(&RenderedDocument {
                heading: None,
                document_uuid: md.to_string(),
                source_id: "slack".into(),
                render_unit_key: None,
                render_version: 1,
                rows,
                sections: Vec::new(),
                front: Default::default(),
                edges: Vec::new(),
                contact: None,
                filings: Vec::new(),
                photos: Vec::new(),
                images: Vec::new(),
                problems: Vec::new(),
            })
            .unwrap();
        // The applet reads at HEAD, as the render step leaves it.
        store.commit("test").unwrap();
        store.close();
    }

    fn write_thread(dir: &Path, md: &str, channel: &str, when: &str, msgs: &[(&str, &str)]) {
        use datalib_schema::datalib_nodes::DatalibNode;

        let row = |uuid: &str, index: Option<i64>, author: &str, text: &str| {
            DatalibNode::builder()
                .uuid(uuid)
                .provider(Provider::Slack)
                .kind(if index.is_some() {
                    datalib_schema::kinds::Kind::new("Slack Message")
                } else {
                    datalib_schema::kinds::Kind::new("Slack Thread")
                })
                .source_label("Slack")
                .is_document(index.is_none())
                .item_count(Some(1))
                .created_at(Some(when.to_string()))
                .author((!author.is_empty()).then(|| author.to_string()))
                .words(text)
                .document_uuid(Some(md.to_string()))
                .build()
                .unwrap()
        };

        let mut rows = vec![row(md, None, "", msgs.first().map(|m| m.1).unwrap_or(""))];
        for (i, (author, text)) in msgs.iter().enumerate() {
            rows.push(row(&format!("{md}-m{i}"), Some(i as i64), author, text));
        }

        put_thread(dir, md, channel, rows);
    }

    /// Like [`write_thread`], but the caller supplies each message's
    /// number and time explicitly — so a test can insert them out of order. The
    /// thread row the store requires is written first, stamped with the
    /// first message's time.
    fn write_thread_rows(dir: &Path, md: &str, channel: &str, msgs: &[(i64, &str, &str, &str)]) {
        use datalib_schema::datalib_nodes::DatalibNode;

        let thread = DatalibNode::builder()
            .uuid(md)
            .provider(Provider::Slack)
            .kind(datalib_schema::kinds::Kind::new("Slack Thread"))
            .source_label("Slack")
            .is_document(true)
            .item_count(Some(msgs.len() as i64))
            .created_at(msgs.first().map(|m| m.3.to_string()))
            .words("")
            .document_uuid(Some(md.to_string()))
            .build()
            .unwrap();
        let rows: Vec<DatalibNode> = std::iter::once(thread)
            .chain(msgs.iter().map(|(index, author, text, when)| {
                DatalibNode::builder()
                    .uuid(format!("{md}-m{index}"))
                    .provider(Provider::Slack)
                    .kind(datalib_schema::kinds::Kind::new("Slack Message"))
                    .source_label("Slack")
                    .created_at(Some((*when).to_string()))
                    .author(Some((*author).to_string()))
                    .words(*text)
                    .document_uuid(Some(md.to_string()))
                    .build()
                    .unwrap()
            }))
            .collect();

        put_thread(dir, md, channel, rows);
    }

    /// The namespace is read off the directory, and it lands in
    /// `component_args` — which is how the gallery's constructed call
    /// tells the component which backend prefix to use.
    #[test]
    fn the_written_metadata_names_its_own_namespace() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("slack_work");
        write_frontend(&dir, &serde_json::Value::Null).unwrap();

        let meta: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("channels.json")).unwrap())
                .unwrap();
        assert_eq!(meta["component_args"], serde_json::json!(["slack_work"]));
        assert_eq!(meta["icon"], "slack");
        let hash = meta["component_hash"].as_str().unwrap();
        let body = std::fs::read(dir.join(format!("{hash}.js"))).unwrap();
        assert_eq!(blake3_hex(&body), hash);
    }

    /// Two instances write byte-identical component code — that is what
    /// makes the browser evaluate it once — and differ only in the
    /// argument baked into their metadata.
    #[test]
    fn two_namespaces_share_the_component_and_differ_in_args() {
        let tmp = tempfile::tempdir().unwrap();
        let mut hashes = std::collections::HashSet::new();
        for ns in ["slack_work", "slack_personal"] {
            let dir = tmp.path().join(ns);
            write_frontend(&dir, &serde_json::Value::Null).unwrap();
            let meta: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(dir.join("channels.json")).unwrap())
                    .unwrap();
            assert_eq!(meta["component_args"], serde_json::json!([ns]));
            hashes.insert(meta["component_hash"].as_str().unwrap().to_string());
        }
        assert_eq!(hashes.len(), 1, "component code must be identical");
    }

    /// Re-running over an existing directory must be a no-op, since a
    /// refresh does exactly that.
    #[test]
    fn writing_twice_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("ns");
        write_frontend(&dir, &serde_json::Value::Null).unwrap();
        let before = std::fs::read_dir(&dir).unwrap().flatten().count();
        write_frontend(&dir, &serde_json::Value::Null).unwrap();
        let after = std::fs::read_dir(&dir).unwrap().flatten().count();
        assert_eq!(before, 2);
        assert_eq!(before, after);
    }

    #[test]
    fn scanning_a_missing_tree_is_empty_and_silent() {
        let (channels, warnings) = scan(Path::new("/definitely/not/here"));
        assert!(channels.is_empty());
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// Level 1 counts threads and messages; the regression guard is
    /// that a channel with several threads reports all of them rather
    /// than collapsing to one document.
    #[tokio::test(flavor = "multi_thread")]
    async fn channels_count_every_thread_and_message() {
        let tmp = tempfile::tempdir().unwrap();
        write_thread(
            tmp.path(),
            "t1",
            "#ten-forward",
            "2026-07-01T00:00:00Z",
            &[("ann", "hello"), ("bob", "hi back")],
        );
        write_thread(
            tmp.path(),
            "t2",
            "#ten-forward",
            "2026-07-02T00:00:00Z",
            &[("cid", "joined")],
        );
        write_thread(
            tmp.path(),
            "t3",
            "#chat-qi",
            "2026-07-03T00:00:00Z",
            &[("dee", "elsewhere")],
        );

        let resp = channels_response(tmp.path(), "ws");
        assert_eq!(resp.channels.len(), 2);
        let cat = resp
            .channels
            .iter()
            .find(|c| c.name == "#ten-forward")
            .unwrap();
        assert_eq!(cat.threads, 2);
        assert_eq!(cat.messages, 3);
    }

    /// Level 2 is the one that mimics Slack: each thread shows its
    /// *opening message*, with the rest counted as replies.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_channel_shows_each_threads_opening_message() {
        let tmp = tempfile::tempdir().unwrap();
        write_thread(
            tmp.path(),
            "t1",
            "#c",
            "2026-07-01T00:00:00Z",
            &[
                ("ann", "the opening line"),
                ("bob", "a reply"),
                ("cid", "another"),
            ],
        );
        write_thread(
            tmp.path(),
            "t2",
            "#c",
            "2026-07-02T00:00:00Z",
            &[("dee", "solo")],
        );

        let resp = channel_response(tmp.path(), "#c");
        assert_eq!(resp.threads.len(), 2);
        // Oldest first, the way a channel reads.
        let first = &resp.threads[0];
        assert_eq!(first.document_uuid, "t1");
        assert_eq!(first.author, "ann");
        assert_eq!(first.text, "the opening line");
        assert_eq!(first.replies, 2, "everything after the opening message");
        // A one-message thread has nothing to open.
        assert_eq!(resp.threads[1].replies, 0);
    }

    /// Row order out of the store is not guaranteed to be message
    /// order, so "opening message" has to mean the earliest rather than
    /// the first row seen.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_opening_message_is_the_earliest_not_the_first_row() {
        let tmp = tempfile::tempdir().unwrap();
        // Deliberately inserted out of order: the query has no ORDER BY.
        write_thread_rows(
            tmp.path(),
            "t",
            "#c",
            &[
                (2, "c", "third", "2026-07-01T00:00:02Z"),
                (0, "a", "first", "2026-07-01T00:00:00Z"),
                (1, "b", "second", "2026-07-01T00:00:01Z"),
            ],
        );
        let resp = channel_response(tmp.path(), "#c");
        assert_eq!(resp.threads[0].author, "a");
        assert_eq!(resp.threads[0].text, "first");
        assert_eq!(resp.threads[0].replies, 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unknown_channel_is_empty_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        write_thread(tmp.path(), "t", "#a", "2026-07-01T00:00:00Z", &[("x", "y")]);
        assert!(channel_response(tmp.path(), "#nope").threads.is_empty());
    }

    /// Thread order must not depend on the order the store returns rows
    /// in: the query that reads them has no `ORDER BY`.
    #[tokio::test(flavor = "multi_thread")]
    async fn thread_order_is_stable_across_runs() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..5 {
            let tmp = tempfile::tempdir().unwrap();
            for md in ["a", "b", "c"] {
                write_thread(tmp.path(), md, "#c", "2026-07-01T00:00:00Z", &[("x", "y")]);
            }
            let order: Vec<String> = channel_response(tmp.path(), "#c")
                .threads
                .into_iter()
                .map(|t| t.document_uuid)
                .collect();
            seen.insert(order);
        }
        assert_eq!(seen.len(), 1, "order varied across runs: {seen:?}");
    }

    /// A channel name starts with `#`, which a URL reads as a fragment
    /// delimiter, so the round trip has to survive encoding.
    #[test]
    fn channel_names_survive_the_query_string() {
        assert_eq!(
            query_param("name=%23ten-forward", "name").unwrap(),
            "#ten-forward"
        );
        assert_eq!(query_param("x=1&name=%23a%20b", "name").unwrap(), "#a b");
        assert!(query_param("nope=1", "name").is_none());
    }

    /// An unreadable file makes the listing partial, and the caller is
    /// told so rather than handed a short list that looks whole.
    #[tokio::test(flavor = "multi_thread")]
    async fn unreadable_input_is_reported_not_swallowed() {
        // The store is one file, so "unreadable input" is a store
        // that will not open rather than one bad document among many.
        // The card must say the listing is empty *because something
        // broke* — an empty listing with no warning reads as
        // authoritative, which is the worse failure.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            datalib_etl_render::indexed_markdown::path_for(tmp.path()),
            "not a doltlite database",
        )
        .unwrap();

        let resp = channels_response(tmp.path(), "ws");
        assert!(resp.channels.is_empty());
        assert_eq!(resp.warnings.len(), 1, "{:?}", resp.warnings);
    }
}
