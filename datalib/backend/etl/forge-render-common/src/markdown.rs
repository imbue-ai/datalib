//! A change request's one document: its opening and description, then
//! its reviews, its general conversation and its inline threads, each
//! piece the body of one node.
//! The description and each comment are markdown their authors wrote and
//! go in as written, HTML included, each in a message wrapper and a
//! section of its own, so the page renders each alone: a tag one leaves
//! open cannot reach the next. Everything else here is plain text.

use datalib_blob_store::ref_address;
use datalib_etl::remote_media::{self, Text};
use datalib_etl_render::blocks::{self, chip, markdown, name, text, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::message::MessageHeader;
use datalib_etl_render::parts;
use datalib_etl_render::section::{msg_class, Section};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;

use std::collections::HashMap;

use datalib_schema::data_nodes::{DataNodeRow, Lineage};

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

/// The document as sections, each the body of one node: its opening
/// (the title, the state line), its description, each list's heading
/// and each inline thread's heading are nodes Datalib composes
/// ([`Parts`]), and each comment is its own. Every image a body loads is
/// named by its key in `blob_step`'s blob store, as the download listed
/// it.
pub(crate) fn render(
    profile: &ForgeProfile,
    cr: &ChangeRequest,
    comments: &[&Comment],
    blob_step: &str,
    stanza: &str,
    inside: &Lineage,
) -> (Vec<Section>, Parts) {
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
    let heading = |name: &str| Block::Heading(2, vec![text(name)]);
    let none = |of: &str| Block::Para(vec![blocks::em(format!("(no {of})"))]);
    let mut page = Page {
        profile,
        cr,
        stanza,
        sections: Vec::new(),
        parts: Parts::default(),
    };
    let body = markdown(&keyed(&cr.body));
    let mut opening = vec![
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
        heading("Description"),
    ];
    opening.extend(body.is_empty().then(|| none("description")));
    page.opening(inside, opening);
    if !body.is_empty() {
        let header = header_of(
            cr.author.as_deref(),
            cr.author_handle.as_ref(),
            cr.created_at.as_deref(),
            cr.url.as_deref(),
            &[],
        );
        let at = page.part_node(inside, &[DESCRIPTION], "Description", DESCRIPTION);
        page.parts.description = Some(at.uuid.clone());
        page.message(&at.uuid, header, body);
        page.parts.nodes.push(at);
    }

    let ordered = ordered(comments);
    let reviews = profile.reviews.then_some(&ordered.reviews);
    let lists = [
        ("Reviews", REVIEWS, "reviews", reviews),
        (
            "General discussion",
            GENERAL,
            "general comments",
            Some(&ordered.general),
        ),
    ];
    for (name, key, of, comments) in lists {
        let Some(comments) = comments else { continue };
        let mut says = vec![heading(name)];
        says.extend(comments.is_empty().then(|| none(of)));
        let list = page.part(inside, &[key], name, key, says);
        for c in comments {
            page.parts.comment_at.insert(c.uuid.clone(), list.clone());
            page.message(&c.uuid, header(c), markdown(&keyed(&c.body)));
        }
    }

    let mut says = vec![heading("Inline comments")];
    says.extend(ordered.inline.is_empty().then(|| none("inline comments")));
    let inline = page.part(inside, &[INLINE], "Inline comments", INLINE, says);
    for ((path, line), thread) in &ordered.inline {
        let at = format!("{path}:{line}");
        let says = vec![Block::Heading(3, vec![Inline::Code(at.clone())])];
        let line_key = line.to_string();
        let sort = format!("{path}\u{1f}{line:020}");
        let thread_at = page.part(&inline, &[INLINE, path, &line_key], &at, &sort, says);
        for c in thread {
            page.parts
                .comment_at
                .insert(c.uuid.clone(), thread_at.clone());
            page.message(&c.uuid, header(c), markdown(&keyed(&c.body)));
        }
    }
    (page.sections, page.parts)
}

/// What each part of a change request's document is called in its id,
/// and how it sorts among its siblings: in the order the page shows them.
/// The opening sorts by [`parts::OPENING_SORT_KEY`], first of all.
const OPENING: &str = "0 opening";
const DESCRIPTION: &str = "1 description";
const REVIEWS: &str = "2 reviews";
const GENERAL: &str = "3 general";
const INLINE: &str = "4 inline";

/// The nodes of a change request's document Datalib composes, and where
/// each comment sits among them.
#[derive(Debug, Default)]
pub(crate) struct Parts {
    pub nodes: Vec<DataNodeRow>,
    /// The description's node, where there is one.
    pub description: Option<String>,
    /// Where each comment sits: under its list, or its inline thread.
    pub comment_at: HashMap<String, Lineage>,
}

struct Page<'a> {
    profile: &'a ForgeProfile,
    cr: &'a ChangeRequest,
    stanza: &'a str,
    sections: Vec<Section>,
    parts: Parts,
}

impl Page<'_> {
    fn part_node(&self, at: &Lineage, key: &[&str], name: &str, sort: &str) -> DataNodeRow {
        let id = (self.profile.part_id)(self.stanza, self.cr.id, key);
        parts::named(id, self.stanza, at, name, sort)
    }

    /// A part whose body is `says`, as plain text in no box; where its
    /// children sit.
    fn part(
        &mut self,
        at: &Lineage,
        key: &[&str],
        name: &str,
        sort: &str,
        says: Vec<Block>,
    ) -> Lineage {
        let node = self.part_node(at, key, name, sort);
        self.body(at, node, says)
    }

    fn opening(&mut self, at: &Lineage, says: Vec<Block>) {
        let id = (self.profile.part_id)(self.stanza, self.cr.id, &[OPENING]);
        let node = parts::opening(id, self.stanza, at);
        self.body(at, node, says);
    }

    fn body(&mut self, at: &Lineage, node: DataNodeRow, says: Vec<Block>) -> Lineage {
        self.sections.push(Section::says(Some(&node.uuid), says));
        let inside = at.below(&node);
        self.parts.nodes.push(node);
        inside
    }

    /// One message in its wrapper: the header line, then the body as its
    /// author wrote it. A review with no body is a bare approval, so its
    /// header says everything.
    fn message(&mut self, uuid: &str, header: Block, body: Vec<Block>) {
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
        let md = join(&drawn(&cr, &[&comment]));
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
            part_id: test_part_id,
            render_version: 1,
        }
    }

    pub(crate) fn test_part_id(source: &str, id: i64, part: &[&str]) -> datalib_id::Identity {
        let id = id.to_string();
        let key: Vec<&str> = std::iter::once(id.as_str())
            .chain(part.iter().copied())
            .collect();
        datalib_id::Identity::mint(
            datalib_id::IdNamespace::Github,
            source,
            None,
            "part",
            datalib_id::composite_key(&key),
            None,
        )
    }

    /// The change request's sections.
    fn drawn(
        cr: &ChangeRequest,
        comments: &[&Comment],
    ) -> Vec<datalib_etl_render::section::Section> {
        render(&profile(), cr, comments, "gh/ingest", "gh", &Lineage::top()).0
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
        let md = join(&drawn(&cr, &[&comment]));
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
        let md = join(&drawn(&cr, &[&comment]));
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

    /// Every piece is the body of one node of the document, and no node
    /// has two: the opening, the description, each list and each inline
    /// thread is a part, and each comment sits under its list or thread.
    #[test]
    fn every_piece_is_one_nodes_body() {
        let (cr, comment) = sample();
        let mut review = comment.clone();
        review.uuid = "r1".into();
        review.section = Section::Review;
        let (sections, parts) = render(
            &profile(),
            &cr,
            &[&comment, &review],
            "gh/ingest",
            "gh",
            &Lineage::top(),
        );
        let mut nodes: Vec<&str> = parts.nodes.iter().map(|n| n.uuid.as_str()).collect();
        nodes.extend(["c", "r1"]);
        assert_eq!(
            datalib_etl_render::section::not_node_bodies(&cr.uuid, &sections, &nodes),
            Vec::<String>::new()
        );
        let name_of = |uuid: &str| {
            parts
                .nodes
                .iter()
                .find(|n| Some(n.uuid.as_str()) == parts.comment_at[uuid].parent_uuid.as_deref())
                .and_then(|n| n.name.clone())
        };
        assert_eq!(name_of("r1").as_deref(), Some("Reviews"));
        assert_eq!(name_of("c").as_deref(), Some("src/`a`.rs:3"));
    }

    /// The description and each comment are a section of their own, in
    /// a wrapper keyed by their node's uuid, holding what their author wrote,
    /// HTML included: the page renders each alone, so a tag one leaves
    /// open cannot reach the next. Joined, the sections are the file.
    #[test]
    fn each_message_is_a_section_of_its_own_as_written() {
        let (mut cr, mut comment) = sample();
        cr.body = "**Engage** <div style=\"display:none\">".into();
        comment.body = "<details><summary>Logs</summary>\n\nwarp 9\n\n</details>".into();
        let (sections, parts) = render(
            &profile(),
            &cr,
            &[&comment],
            "gh/ingest",
            "gh",
            &Lineage::top(),
        );
        let described = parts.description.clone().expect("a description");
        let description = &join(&sections[1..2]);
        assert!(
            description.starts_with(&format!(
                "<div id=\"m-{described}\" data-section-uuid=\"{described}\" class=\"msg msg--github\">\n"
            )),
            "{description}"
        );
        assert_eq!(sections.last().and_then(|s| s.uuid.as_deref()), Some("c"));
        assert!(description.ends_with("\n</div>\n\n"), "{description}");
        assert!(
            description.contains("\n**Engage** <div style=\"display:none\">\n"),
            "{description}"
        );
        let last = sections.last().unwrap().md();
        assert!(last.contains("<details><summary>Logs</summary>"), "{last}");
    }
}
