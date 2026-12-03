//! A change request's one document: front matter, title, description,
//! then its reviews, its general conversation and its inline threads.
//! The description and each comment are markdown their authors wrote and
//! go in as written, HTML included, each in a message wrapper and a
//! section of its own, so the page renders each alone: a tag one leaves
//! open cannot reach the next. Everything else here is plain text and is
//! escaped.

use datalib_blob_store::ref_address;
use datalib_etl::remote_media::{self, Text};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::html::{escape_md_inline, escape_name_inline, md_code_span};
use datalib_etl_render::message::{chip_link, MessageHeader};
use datalib_etl_render::section::{msg_class, Section};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;

use crate::{ordered, ChangeRequest, Comment, ForgeProfile};

/// The document's front matter.
pub(crate) fn front(profile: &ForgeProfile, cr: &ChangeRequest) -> Front {
    Front::new()
        .plain("provider", profile.tag)
        .text(profile.container_key, &cr.container)
        .plain(profile.number_key, cr.number)
        .name("title", &cr.title)
        .text_or_null("state", cr.state.as_deref())
        .text_or_null("author", cr.author.as_deref())
        .text_or_null("created_at", cr.created_at.as_deref())
        .text_or_null("updated_at", cr.updated_at.as_deref())
        .text_or_null("merged_at", cr.merged_at.as_deref())
        .text_or_null("head_sha", cr.head_sha.as_deref())
        .text_or_null("base_sha", cr.base_sha.as_deref())
        .text_or_null(profile.from_ref_key, cr.from_ref.as_deref())
        .text_or_null(profile.to_ref_key, cr.to_ref.as_deref())
}

/// The document as sections: the frame (front matter, title, the part
/// headings) unkeyed, and each message keyed by its uuid. Every image a
/// body loads is named by its key in `blob_step`'s blob store, as the
/// download listed it.
pub(crate) fn render(
    profile: &ForgeProfile,
    cr: &ChangeRequest,
    comments: &[&Comment],
    blob_step: &str,
) -> Vec<Section> {
    let base = (profile.hosts.base)(&cr.row_id);
    let kind = base.as_deref().map_or(Text::Markdown, Text::MarkdownUnder);
    let keyed = |body: &str| {
        remote_media::rewrite(kind, body, |url| {
            let edge = profile
                .hosts
                .edge(url, profile.attachments, profile.remote_media);
            Some(ref_address(blob_step, edge, url))
        })
    };
    let mut sections = Vec::new();
    let mut out = String::new();
    out.push_str(&front(profile, cr).draw());

    let title_text = format!("{} ({}{})", cr.title, profile.number_sigil, cr.number);
    out.push_str(
        &Title {
            suffix: None,
            text: &title_text,
            document_uuid: Some(&cr.uuid),
            source_url: cr.url.as_deref(),
        }
        .render(),
    );
    let state = escape_md_inline(cr.state.as_deref().unwrap_or("unknown"));
    let author = person(cr.author.as_deref(), cr.author_handle.as_ref());
    let from = md_code_span(cr.from_ref.as_deref().unwrap_or("?"));
    let to = md_code_span(cr.to_ref.as_deref().unwrap_or("?"));
    out.push_str(&format!("*{state}* — {author} — {from} → {to}\n\n"));

    out.push_str("## Description\n\n");
    if cr.body.trim().is_empty() {
        out.push_str("*(no description)*\n\n");
    } else {
        sections.push(Section::unkeyed(std::mem::take(&mut out)));
        let header = header_of(
            cr.author.as_deref(),
            cr.author_handle.as_ref(),
            cr.created_at.as_deref(),
            cr.url.as_deref(),
            &[],
        );
        sections.push(message(profile, &cr.uuid, Some(&header), &keyed(&cr.body)));
    }

    let ordered = ordered(comments);
    if profile.reviews {
        out.push_str("## Reviews\n\n");
        if ordered.reviews.is_empty() {
            out.push_str("*(no reviews)*\n\n");
        }
        for r in &ordered.reviews {
            push_comment(profile, &mut sections, &mut out, r, &keyed);
        }
    }

    out.push_str("## General discussion\n\n");
    if ordered.general.is_empty() {
        out.push_str("*(no general comments)*\n\n");
    }
    for c in &ordered.general {
        push_comment(profile, &mut sections, &mut out, c, &keyed);
    }

    out.push_str("## Inline comments\n\n");
    if ordered.inline.is_empty() {
        out.push_str("*(no inline comments)*\n\n");
    }
    for ((path, line), thread) in &ordered.inline {
        out.push_str(&format!(
            "### {}\n\n",
            md_code_span(&format!("{path}:{line}"))
        ));
        for c in thread {
            push_comment(profile, &mut sections, &mut out, c, &keyed);
        }
    }

    if !out.is_empty() {
        sections.push(Section::unkeyed(out));
    }
    if let Some(last) = sections.last_mut() {
        while last.md.ends_with("\n\n") {
            last.md.pop();
        }
    }
    sections
}

/// Ends the frame piece `out` holds and adds `c` as a message of its own.
fn push_comment(
    profile: &ForgeProfile,
    sections: &mut Vec<Section>,
    out: &mut String,
    c: &Comment,
    keyed: &dyn Fn(&str) -> String,
) {
    if !out.is_empty() {
        sections.push(Section::unkeyed(std::mem::take(out)));
    }
    let header = header(c);
    sections.push(message(profile, &c.uuid, Some(&header), &keyed(&c.body)));
}

/// One message in its wrapper: the header line, if any, then the body
/// as its author wrote it. A review with no body is a bare approval, so
/// its header says everything; a comment with none says it is empty.
fn message(profile: &ForgeProfile, uuid: &str, header: Option<&str>, body: &str) -> Section {
    let mut md = String::new();
    if let Some(header) = header {
        md.push_str(header);
        md.push_str("\n\n");
    }
    let body = body.trim_end();
    if !body.is_empty() {
        md.push_str(body);
        md.push_str("\n\n");
    } else if header.is_none() {
        md.push_str("*(empty)*\n\n");
    }
    Section::boxed(uuid, msg_class(profile.provider, &[]), &md)
}

/// Who wrote something: a chip where the forge gave an account, else
/// `@login` as text.
fn person(author: Option<&str>, handle: Option<&Handle>) -> String {
    let shown = author.unwrap_or("unknown");
    match handle {
        Some(h) => chip_link(shown, h),
        None => format!("@{}", escape_name_inline(shown)),
    }
}

fn header(c: &Comment) -> String {
    let state = c.state.as_deref().filter(|s| !s.is_empty());
    let reply = c.in_reply_to_id.is_some().then_some("reply");
    let tags: Vec<&str> = state.into_iter().chain(reply).collect();
    header_of(
        c.author.as_deref(),
        c.author_handle.as_ref(),
        c.created_at.as_deref(),
        c.url.as_deref(),
        &tags,
    )
}

/// The one message header, naming who wrote it as a chip where the forge
/// gave an account, else as `@login`.
fn header_of(
    author: Option<&str>,
    handle: Option<&Handle>,
    stamp: Option<&str>,
    source_url: Option<&str>,
    tags: &[&str],
) -> String {
    let login = format!("@{}", author.unwrap_or("unknown"));
    MessageHeader {
        author: match handle {
            Some(_) => author.unwrap_or("unknown"),
            None => &login,
        },
        handle,
        stamp,
        source_url,
        tags,
        ..Default::default()
    }
    .render()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Section;
    use datalib_etl_forge_ingest_common::media::Hosts;
    use datalib_etl_render::section::join;
    use datalib_schema::providers::Provider;

    const MARKUP: &str = "<script>x</script> & co";

    /// A forge whose uploads are on `forge.example`, where a path from the
    /// root is under the change request's own address.
    pub(crate) const HOSTS: Hosts = Hosts {
        own: |url| url.starts_with("https://forge.example/"),
        base: |owner| Some(format!("https://forge.example/{owner}")),
    };

    /// A body's image is named by its key: an upload on the uploads edge,
    /// a path from the root under the change request, one on another host
    /// on remote media; a link and code are left as written.
    #[test]
    fn a_body_names_each_image_by_its_key() {
        let (mut cr, mut comment) = sample();
        cr.body = "![a](/uploads/1/a.png) [l](https://cdn.example/l.png) \
                   `![c](https://cdn.example/c.png)`"
            .into();
        comment.body = r#"<img src="https://cdn.example/b.png">"#.into();
        let md = join(&render(&profile(), &cr, &[&comment], "gh/ingest"));
        let upload = ref_address(
            "gh/ingest",
            "test_attachments",
            "https://forge.example/r/uploads/1/a.png",
        );
        let remote = ref_address(
            "gh/ingest",
            "test_remote_media",
            "https://cdn.example/b.png",
        );
        for written in [
            format!("![a]({upload})"),
            format!(r#"<img src="{remote}">"#),
            "[l](https://cdn.example/l.png)".to_string(),
            "`![c](https://cdn.example/c.png)`".to_string(),
        ] {
            assert!(md.contains(&written), "{written} in {md}");
        }
    }

    fn profile() -> ForgeProfile {
        ForgeProfile {
            provider: Provider::Github,
            tag: "github",
            source_label: "GitHub",
            doc_kind: datalib_schema::kinds::Kind::new("GitHub PR"),
            doc_entity_kind: "pull_request",
            user_entity_kind: "user",
            table: "pull_requests",
            container_key: "repo",
            number_key: "pr_number",
            from_ref_key: "head_ref",
            to_ref_key: "base_ref",
            number_sigil: '#',
            reviews: true,
            hosts: &HOSTS,
            attachments: "test_attachments",
            remote_media: "test_remote_media",
            render_version: 1,
        }
    }

    /// A login, a state, a branch and a file path are names, not markup;
    /// the description and the comments are markdown their authors wrote
    /// and stay so.
    /// A change request and one comment on it, every text field markup.
    fn sample() -> (ChangeRequest, Comment) {
        let cr = ChangeRequest {
            uuid: "u".into(),
            row_id: "r".into(),
            container: "o/repo".into(),
            container_node: None,
            number: 7,
            title: MARKUP.into(),
            body: "**Engage**".into(),
            state: Some(MARKUP.into()),
            url: None,
            head_sha: None,
            base_sha: None,
            from_ref: Some("feat/`x`".into()),
            to_ref: Some("main".into()),
            author: Some(MARKUP.into()),
            author_handle: None,
            created_at: None,
            updated_at: None,
            merged_at: None,
        };
        let comment = Comment {
            uuid: "c".into(),
            table: "t",
            row_id: "c1".into(),
            parent_row_id: "r".into(),
            kind: datalib_schema::kinds::Kind::new("k"),
            entity_kind: "e",
            section: Section::Inline,
            external_id: 1,
            in_reply_to_id: None,
            author: Some(MARKUP.into()),
            author_handle: None,
            body: "*looks good*".into(),
            url: Some("https://e.invalid/c (1)".into()),
            path: Some("src/`a`.rs".into()),
            line: Some(3),
            commit_sha: None,
            created_at: Some("2364-04-11".into()),
            updated_at: None,
            state: Some(MARKUP.into()),
        };
        (cr, comment)
    }

    /// An author the forge gave an account for is a chip, in the change
    /// request's line and in a comment's header; the row carries it.
    #[test]
    fn an_author_with_an_account_is_a_chip() {
        let (mut cr, mut comment) = sample();
        cr.author = Some("Data".into());
        cr.author_handle = Handle::github("data-soong");
        comment.author = Some("Data".into());
        comment.author_handle = Handle::github("data-soong");
        let md = join(&render(&profile(), &cr, &[&comment], "gh/ingest"));
        let chip = "[Data](datalib:handle/github/data-soong \"Data (github:data-soong)\")";
        assert!(md.contains(&format!(" — {chip} — ")), "{md}");
        assert!(
            md.contains(&format!("\n## {chip} <span class=\"msg-tag\">")),
            "the one message header: {md}"
        );
    }

    #[test]
    fn a_change_request_in_markup_renders_escaped() {
        let (cr, comment) = sample();
        let md = join(&render(&profile(), &cr, &[&comment], "gh/ingest"));
        let (_, body) = md
            .split_once("---\n\n")
            .expect("front matter, then the body");
        let escaped = "&lt;script&gt;x&lt;/script&gt; &amp; co";
        assert!(!body.contains("<script>"), "{body}");
        assert!(
            body.contains(&format!(
                "*{escaped}* — @{escaped} — `` feat/`x` `` → `main`"
            )),
            "{body}"
        );
        assert!(body.contains("\n**Engage**\n"), "the description: {body}");
        assert!(body.contains("### `` src/`a`.rs:3 ``"), "{body}");
        assert!(
            body.contains(&format!(
                "## <span class=\"msg-author\">@{escaped}</span> \
                 <span class=\"msg-tag\">{escaped}</span> \
                 <time class=\"msg-ts\" datetime=\"2364-04-11\">Sat Apr 11th, 2364</time> \
                 <a class=\"source-link\" href=\"https://e.invalid/c (1)\" target=\"_blank\" \
                 rel=\"noopener noreferrer\">↗</a>"
            )),
            "{body}"
        );
        assert!(body.contains("\n*looks good*\n"), "a comment: {body}");
    }

    /// The description and each comment are a section of their own, in
    /// a wrapper keyed by their uuid, holding what their author wrote,
    /// HTML included: the page renders each alone, so a tag one leaves
    /// open cannot reach the next. Joined, the sections are the file.
    #[test]
    fn each_message_is_a_section_of_its_own_as_written() {
        let (mut cr, mut comment) = sample();
        cr.body = "**Engage** <div style=\"display:none\">".into();
        comment.body = "<details><summary>Logs</summary>\n\nwarp 9\n\n</details>".into();
        let sections = render(&profile(), &cr, &[&comment], "gh/ingest");
        let keys: Vec<Option<&str>> = sections.iter().map(|s| s.uuid.as_deref()).collect();
        assert_eq!(keys, [None, Some("u"), None, Some("c")], "{sections:#?}");
        let description = &sections[1].md;
        assert!(
            description.starts_with(
                "<div id=\"m-u\" data-section-uuid=\"u\" class=\"msg msg--github\">\n"
            ),
            "{description}"
        );
        assert!(description.ends_with("\n</div>\n\n"), "{description}");
        assert!(
            description.contains("\n**Engage** <div style=\"display:none\">\n"),
            "{description}"
        );
        assert!(
            sections[3].md.contains("<details><summary>Logs</summary>"),
            "{}",
            sections[3].md
        );
    }
}
