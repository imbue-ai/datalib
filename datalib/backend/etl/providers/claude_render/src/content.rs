//! What a message's content blocks and attachments read as: its thoughts,
//! its tool calls and their results, the pages it cites, a pasted text.

use serde_json::{Map, Value};

use datalib_etl_chat_common::normalize::{capitalize, json_pretty_sorted};
use datalib_etl_render::blocks::{self, bullets, name, para, strong, text, Block, Inline};
use datalib_etl_render::sources::Source;

/// A string field of a record, blank or not.
pub fn field<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

/// One block of a message's content.
pub fn block(raw: &Value) -> Vec<Block> {
    let field = |key: &str| field(raw, key);
    let name = field("name").unwrap_or("tool");
    let fold = |summary: String, body| vec![blocks::fold(vec![text(summary)], body)];
    match field("type").unwrap_or("") {
        "thinking" => match blocks::markdown(field("thinking").or(field("text")).unwrap_or("")) {
            thought if thought.is_empty() => thought,
            thought => fold("Thinking".to_string(), vec![Block::Quote(thought)]),
        },
        "tool_use" => {
            let summary = match field("message") {
                Some(m) => format!("Tool use: {name} — {m}"),
                None => format!("Tool use: {name}"),
            };
            let input = raw.get("input").map(|i| tool_input(name, i));
            fold(summary, input.unwrap_or_default())
        }
        "tool_result" => {
            let failed = raw.get("is_error").and_then(Value::as_bool);
            let error = if failed == Some(true) { " (error)" } else { "" };
            fold(
                format!("Tool result: {name}{error}"),
                tool_result(raw.get("content")),
            )
        }
        _ => blocks::markdown(field("text").unwrap_or("")),
    }
}

/// A tool's output is shown as it came back, in a code block, whether it
/// is one string or a list of text parts: it is the tool's, and nothing
/// in it is markup for this page.
fn tool_result(content: Option<&Value>) -> Vec<Block> {
    let items = match content {
        Some(Value::Array(items)) => items,
        Some(one) => return tool_output(one),
        None => return Vec::new(),
    };
    items
        .chunk_by(|a, b| knowledge_link(a).is_some() == knowledge_link(b).is_some())
        .flat_map(|run| {
            let links: Vec<Vec<Inline>> = run.iter().filter_map(knowledge_link).collect();
            match links.is_empty() {
                true => run.iter().flat_map(tool_output).collect(),
                false => vec![bullets(links)],
            }
        })
        .collect()
}

fn tool_output(v: &Value) -> Vec<Block> {
    let text_part = |m| (str_of(m, "type") == Some("text")).then(|| str_of(m, "text"));
    match v {
        Value::Null => Vec::new(),
        Value::String(s) => blocks::code("", s),
        v => match v.as_object().and_then(text_part).flatten() {
            Some(text) => blocks::code("", text),
            None => blocks::code("json", &json_pretty_sorted(v)),
        },
    }
}

/// A page a search or fetch tool came back with, as a link. Only a
/// `knowledge` item with a url and no `text` is one; one that carries
/// text keeps the JSON fallback, which shows it.
fn knowledge_link(item: &Value) -> Option<Vec<Inline>> {
    let item = item.as_object()?;
    if str_of(item, "type") != Some("knowledge") || str_of(item, "text").is_some() {
        return None;
    }
    let metadata = item.get("metadata").and_then(Value::as_object);
    let page = Source {
        url: str_of(item, "url")?,
        title: str_of(item, "title"),
        site: metadata.and_then(|m| str_of(m, "site_name").or_else(|| str_of(m, "site_domain"))),
    };
    Some(page.cited())
}

/// A well-known tool's input, readable; any other as JSON.
fn tool_input(name: &str, input: &Value) -> Vec<Block> {
    let readable = input.as_object().and_then(|i| match name {
        "artifacts" => artifact(i),
        "create_file" => file(i, "path", "file_text"),
        "Write" => file(i, "file_path", "content"),
        "Edit" => edit(i),
        "Read" => str_of(i, "file_path").map(|p| vec![about_file("Read", p)]),
        "bash_tool" | "Bash" => bash(i),
        _ => None,
    });
    match readable {
        Some(shown) => shown,
        None if json_is_empty(input) => Vec::new(),
        None => blocks::code("json", &json_pretty_sorted(input)),
    }
}

fn about_file(did: &str, path: &str) -> Block {
    Block::Para(vec![
        text(format!("{did} ")),
        Inline::Code(path.to_string()),
    ])
}

fn replaced(lang: &str, old: &str, new: &str) -> Vec<Block> {
    let mut out = vec![para("Replace:")];
    out.extend(blocks::code(lang, old));
    out.push(para("with:"));
    out.extend(blocks::code(lang, new));
    out
}

fn artifact(i: &Map<String, Value>) -> Option<Vec<Block>> {
    let kind = str_of(i, "type");
    let lang = str_of(i, "language")
        .or_else(|| kind.and_then(artifact_language))
        .unwrap_or("");
    let body = match (
        str_of(i, "content"),
        i.get("old_str").and_then(Value::as_str),
        i.get("new_str").and_then(Value::as_str),
    ) {
        (Some(content), _, _) => blocks::code(lang, content),
        (None, Some(old), Some(new)) => replaced(lang, old, new),
        _ => return None,
    };
    let command = capitalize(str_of(i, "command").unwrap_or("create"));
    let mut head = vec![text(format!("{command} artifact"))];
    if let Some(title) = str_of(i, "title").or_else(|| str_of(i, "id")) {
        head.extend([text(": "), strong(title)]);
    }
    if let Some(kind) = kind {
        head.extend([text(" ("), Inline::Code(kind.to_string()), text(")")]);
    }
    Some([vec![Block::Para(head)], body].concat())
}

/// The fence language for an artifact type that names no `language`.
fn artifact_language(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "text/markdown" => "markdown",
        "text/html" => "html",
        "image/svg+xml" => "svg",
        "application/vnd.ant.mermaid" => "mermaid",
        "application/vnd.ant.react" => "jsx",
        _ => return None,
    })
}

/// A file written whole: `create_file` names its fields `path` and
/// `file_text`, the sandbox's `Write` `file_path` and `content`.
fn file(i: &Map<String, Value>, path_key: &str, text_key: &str) -> Option<Vec<Block>> {
    let path = str_of(i, path_key)?;
    let content = i.get(text_key).and_then(Value::as_str)?;
    let mut out = vec![about_file("Create", path)];
    out.extend(str_of(i, "description").map(para));
    out.extend(blocks::code(language_of(path), content));
    Some(out)
}

fn edit(i: &Map<String, Value>) -> Option<Vec<Block>> {
    let path = str_of(i, "file_path")?;
    let old = i.get("old_string").and_then(Value::as_str)?;
    let new = i.get("new_string").and_then(Value::as_str)?;
    let mut out = vec![about_file("Edit", path)];
    out.extend(replaced(language_of(path), old, new));
    Some(out)
}

/// A fence language from a path's extension, the extension itself when
/// it names none of these.
fn language_of(path: &str) -> &str {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "py" => "python",
        "md" => "markdown",
        "rs" => "rust",
        "js" => "javascript",
        "ts" => "typescript",
        "sh" => "bash",
        _ => ext,
    }
}

fn bash(i: &Map<String, Value>) -> Option<Vec<Block>> {
    let command = blocks::code("bash", str_of(i, "command")?);
    let mut out: Vec<Block> = str_of(i, "description").map(para).into_iter().collect();
    out.extend(command);
    Some(out)
}

fn json_is_empty(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::String(s) => s.is_empty(),
        Value::Bool(false) | Value::Null => true,
        Value::Number(n) => n.as_f64() == Some(0.0),
        _ => false,
    }
}

/// One of a message's `attachments`: the text of an upload whose file
/// Claude did not keep, or, with an empty `file_name`, text pasted in.
pub fn attachment(raw: &Value) -> Vec<Block> {
    let label = file_name(raw).filter(|label| !label.is_empty());
    let label = label.unwrap_or("Pasted text");
    let mut head = vec![Inline::Strong(vec![
        text("[attachment: "),
        name(label),
        text("]"),
    ])];
    let body = blocks::typed(field(raw, "extracted_content").unwrap_or("").trim());
    if body.is_empty() {
        head.extend([text(" "), blocks::em("(no extracted content)")]);
        return vec![Block::Para(head)];
    }
    vec![Block::Para(head), Block::Quote(body)]
}

pub fn file_name(raw: &Value) -> Option<&str> {
    field(raw, "file_name").or(field(raw, "name"))
}

/// Every page a message's text cites, once each in order of first
/// citation, as a numbered list after the text. A citation names its
/// spans by character offset; splicing markers into the text there is
/// not attempted.
pub fn sources_list<'a>(text_blocks: impl Iterator<Item = &'a Value>) -> Vec<Block> {
    let citations = text_blocks
        .filter_map(|b| b.get("citations").and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_object);
    let mut cited: Vec<Source<'_>> = Vec::new();
    for c in citations {
        let site_of_citation = c
            .get("metadata")
            .and_then(|m| m.get("site_name"))
            .and_then(Value::as_str);
        let sources: Vec<&Map<String, Value>> = c
            .get("sources")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_object).collect())
            .unwrap_or_default();
        if sources.is_empty() {
            if let Some(url) = c.get("url").and_then(Value::as_str) {
                cited.push(Source {
                    url,
                    title: str_of(c, "title"),
                    site: site_of_citation,
                });
            }
            continue;
        }
        cited.extend(sources.iter().filter_map(|s| {
            let url = str_of(s, "url")?;
            let site = str_of(s, "source").or_else(|| {
                (c.get("url").and_then(Value::as_str) == Some(url))
                    .then_some(site_of_citation)
                    .flatten()
            });
            Some(Source {
                url,
                title: str_of(s, "title").or_else(|| str_of(c, "title")),
                site,
            })
        }));
    }
    datalib_etl_render::sources::sources_list(cited)
}

/// A string field, `None` when absent or empty.
fn str_of<'a>(o: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    o.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MARKUP: &str = "<script>x</script> & co";

    /// A tool's name, its output and an upload's text came from the tool
    /// or the file, not from the page: none of it may open a tag.
    #[test]
    fn tool_traffic_in_markup_renders_escaped() {
        let used = json!({"type": "tool_use", "name": MARKUP, "message": MARKUP, "input": {}});
        let md = blocks::draw(&block(&used));
        assert!(
            md.starts_with(
                "<details>\n\n<summary>Tool use: &lt;script&gt;x&lt;/script&gt; &amp; co — \
                 &lt;script&gt;x&lt;/script&gt; &amp; co</summary>"
            ),
            "{md}"
        );

        let result = json!({
            "type": "tool_result",
            "name": MARKUP,
            "content": [{"type": "text", "text": "```\n</details>\n```"}],
        });
        let md = blocks::draw(&block(&result));
        assert!(md.contains("Tool result: &lt;script&gt;"), "{md}");
        assert!(
            md.contains("````\n```\n</details>\n```\n````"),
            "the output stays inside its own fence: {md}"
        );

        let md = blocks::draw(&attachment(
            &json!({"file_name": MARKUP, "extracted_content": MARKUP}),
        ));
        assert_eq!(
            md,
            "**\\[attachment: &lt;script&gt;x&lt;/script&gt; &amp; co\\]**\n\n\
             > &lt;script&gt;x&lt;/script&gt; &amp; co\n\n"
        );
    }

    fn drawn(said: Vec<Block>) -> String {
        blocks::draw(&said).trim_end().to_string()
    }

    /// Every source is listed once, by url, in order of first citation, its
    /// title escaped as link text.
    #[test]
    fn cited_sources_are_listed_once_each() {
        let one = json!({"type": "text", "citations": [
            {"url": "https://ma.test/a", "title": "A", "metadata": {"site_name": "MA"},
             "sources": [{"url": "https://ma.test/a", "title": "Shields [ref]", "source": "Memory Alpha"}]},
            {"url": "https://ma.test/b", "title": "B", "metadata": {"site_name": "MB"},
             "sources": [
                {"url": "https://ma.test/b", "title": "B page"},
                {"url": "https://ma.test/a", "title": "again"}]},
            {"url": "https://ma.test/c (x)", "title": "C"},
            null,
        ]});
        let md = drawn(sources_list([&one].into_iter()));
        assert_eq!(
            md,
            "**Sources**\n\n\
             1. [Shields \\[ref\\]](https://ma.test/a) — Memory Alpha\n\
             2. [B page](https://ma.test/b) — MB\n\
             3. [C](<https://ma.test/c (x)>)"
        );
        assert!(sources_list([&json!({"citations": []})].into_iter()).is_empty());
    }

    /// A file the tool wrote may hold backticks of its own; the fence has
    /// to outlast them.
    #[test]
    fn an_artifact_renders_as_its_code_in_a_fence_it_cannot_close() {
        let input = json!({
            "command": "create", "title": "Warp <calc>", "type": "application/vnd.ant.code",
            "language": "python", "content": "doc = '''\n```\n'''",
        });
        let md = drawn(tool_input("artifacts", &input));
        assert_eq!(
            md,
            "Create artifact: **Warp &lt;calc&gt;** (`application/vnd.ant.code`)\n\n\
             ````python\ndoc = '''\n```\n'''\n````"
        );
        let update = json!({"command": "update", "id": "warp", "old_str": "9.2", "new_str": "9.6",
                            "type": "text/markdown"});
        assert_eq!(
            drawn(tool_input("artifacts", &update)),
            "Update artifact: **warp** (`text/markdown`)\n\n\
             Replace:\n\n```markdown\n9.2\n```\n\nwith:\n\n```markdown\n9.6\n```"
        );
    }

    /// The sandbox's file tools name their fields differently from the
    /// older `create_file` and `bash_tool`, and were left as JSON.
    #[test]
    fn the_sandbox_file_tools_read_as_code() {
        let write = json!({"file_path": "warp.py", "content": "print(9.6)\n"});
        assert_eq!(
            drawn(tool_input("Write", &write)),
            "Create `warp.py`\n\n```python\nprint(9.6)\n```"
        );
        let edit = json!({"file_path": "/home/claude/coil.svg", "old_string": "red",
                          "new_string": "blue", "replace_all": false});
        assert_eq!(
            drawn(tool_input("Edit", &edit)),
            "Edit `/home/claude/coil.svg`\n\nReplace:\n\n```svg\nred\n```\n\nwith:\n\n```svg\nblue\n```"
        );
        assert_eq!(
            drawn(tool_input(
                "Read",
                &json!({"file_path": "/home/claude/log.txt"})
            )),
            "Read `/home/claude/log.txt`"
        );
        assert_eq!(
            drawn(tool_input("Bash", &json!({"command": "ls"}))),
            "```bash\nls\n```"
        );
    }

    /// A tool this render does not know, or a known one missing what it
    /// needs, keeps its JSON.
    #[test]
    fn anything_else_keeps_its_json() {
        let md = drawn(tool_input(
            "bash_tool",
            &json!({"description": "no command"}),
        ));
        assert!(md.starts_with("```json\n"), "{md}");
        let md = drawn(tool_input("replicator", &json!({"order": "tea"})));
        assert!(md.starts_with("```json\n"), "{md}");
        assert!(tool_input("replicator", &json!({})).is_empty());
    }

    #[test]
    fn search_results_render_as_links() {
        let out = drawn(tool_result(Some(&json!([
            {"type": "knowledge", "title": "Warp <core>", "url": "https://ma.test/warp",
             "metadata": {"site_name": "Memory Alpha"}},
            {"type": "knowledge", "title": "Dilithium", "url": "https://ma.test/d"},
            {"type": "text", "text": "done"},
        ]))));
        assert_eq!(
            out,
            "- [Warp &lt;core&gt;](https://ma.test/warp) — Memory Alpha\n\
             - [Dilithium](https://ma.test/d)\n\n```\ndone\n```"
        );
    }
}
