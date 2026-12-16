//! A change request's one document: its title, description,
//! then its reviews, its general conversation and its inline threads.
//! The description and each comment are markdown their authors wrote and
//! go in as written, HTML included, each in a message wrapper and a
//! section of its own, so the page renders each alone: a tag one leaves
//! open cannot reach the next. Everything else here is plain text.

use datalib_blob_store::ref_address;
use datalib_etl::remote_media::{self, Text};
use datalib_etl_render::blocks::{self, chip, markdown, name, text, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::message::MessageHeader;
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
        .name("name", cr.name(profile))
        // What search indexes it under: its name with the owner, so that
        // `enterprise/warp-core#1701` is found as written too.
        .name("title", format!("{} ({})", cr.title, cr.reference(profile)))
        .text_or_null("state", cr.state.as_deref())
        .text_or_null("author", cr.author.as_deref())
        .text_or_null("created_at", cr.created_at.as_deref())
        .text_or_null("modified_at", cr.updated_at.as_deref())
        .text_or_null("merged_at", cr.merged_at.as_deref())
        .text_or_null("head_sha", cr.head_sha.as_deref())
        .text_or_null("base_sha", cr.base_sha.as_deref())
        .text_or_null(profile.from_ref_key, cr.from_ref.as_deref())
        .text_or_null(profile.to_ref_key, cr.to_ref.as_deref())
}

/// The document as sections: the frame (title, the part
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
    let which_one = format!("({})", cr.short_reference(profile));
    let title = Title {
        suffix: Some(&which_one),
        text: &cr.title,
        document_uuid: Some(&cr.uuid),
        source_url: cr.url.as_deref(),
    };
    let code = |s: Option<&str>| Inline::Code(s.unwrap_or("?").to_string());
    let part = |name: &str| Block::Heading(2, vec![text(name)]);
    let none = |of: &str| Block::Para(vec![blocks::em(format!("(no {of})"))]);
    let mut page = Page {
        profile,
        sections: Vec::new(),
        frame: vec![
            title.block(),
            Block::Para(vec![
                blocks::em(cr.state.as_deref().unwrap_or("unknown")),
                text(" — "),
                person(cr.author.as_deref(), cr.author_handle.as_ref()),
                text(" — "),
                code(cr.from_ref.as_deref()),
                text(" → "),
                code(cr.to_ref.as_deref()),
            ]),
            part("Description"),
        ],
    };
    match markdown(&keyed(&cr.body)) {
        body if body.is_empty() => page.frame.push(none("description")),
        body => {
            let header = header_of(
                cr.author.as_deref(),
                cr.author_handle.as_ref(),
                cr.created_at.as_deref(),
                cr.url.as_deref(),
                &[],
            );
            page.message(&cr.uuid, header, body);
        }
    }

    let ordered = ordered(comments);
    let reviews = profile.reviews.then_some(&ordered.reviews);
    let lists = [
        ("Reviews", "reviews", reviews),
        (
            "General discussion",
            "general comments",
            Some(&ordered.general),
        ),
    ];
    for (heading, of, comments) in lists {
        let Some(comments) = comments else { continue };
        page.frame.push(part(heading));
        page.frame.extend(comments.is_empty().then(|| none(of)));
        for c in comments {
            page.message(&c.uuid, header(c), markdown(&keyed(&c.body)));
        }
    }

    page.frame.push(part("Inline comments"));
    if ordered.inline.is_empty() {
        page.frame.push(none("inline comments"));
    }
    for ((path, line), thread) in &ordered.inline {
        let at = Inline::Code(format!("{path}:{line}"));
        page.frame.push(Block::Heading(3, vec![at]));
        for c in thread {
            page.message(&c.uuid, header(c), markdown(&keyed(&c.body)));
        }
    }
    page.end_frame();
    page.sections
}

struct Page<'a> {
    profile: &'a ForgeProfile,
    sections: Vec<Section>,
    /// What stands between the messages: the next section, until one
    /// follows it.
    frame: Vec<Block>,
}

impl Page<'_> {
    fn end_frame(&mut self) {
        if !self.frame.is_empty() {
            let frame = std::mem::take(&mut self.frame);
            self.sections.push(Section::says(None, frame));
        }
    }

    /// One message in its wrapper: the header line, then the body as its
    /// author wrote it. A review with no body is a bare approval, so its
    /// header says everything.
    fn message(&mut self, uuid: &str, header: Block, body: Vec<Block>) {
        self.end_frame();
        let mut says = vec![header];
        says.extend(body);
        let class = msg_class(self.profile.provider, &[]);
        self.sections.push(Section::in_box(uuid, class, says));
    }
}

/// Who wrote something: a chip where the forge gave an account, else
/// `@login` as text.
fn person(author: Option<&str>, handle: Option<&Handle>) -> Inline {
    let shown = author.unwrap_or("unknown");
    match handle {
        Some(h) => chip(shown, h),
        None => name(format!("@{shown}")),
    }
}

fn header(c: &Comment) -> Block {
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
) -> Block {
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
    .block()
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
            id: 1,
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
            created_at: Some("2364-04-11".into()),
            updated_at: None,
            state: Some(MARKUP.into()),
        };
        (cr, comment)
    }

    /// A heading is cut at its end, where the number is.
    #[test]
    fn a_long_title_keeps_its_number_in_the_heading() {
        let (mut cr, _) = sample();
        cr.title = "Recalibrate the deflector ".repeat(6);
        let md = join(&render(&profile(), &cr, &[], "gh/ingest"));
        assert!(md.contains("… (repo#7)</h1>"), "{md}");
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
        let body = md.as_str();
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
        let description = &join(&sections[1..2]);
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
            sections[3]
                .md()
                .contains("<details><summary>Logs</summary>"),
            "{}",
            sections[3].md()
        );
    }
}
