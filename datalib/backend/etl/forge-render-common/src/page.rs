//! A change request's page, a node at a time: its title and state line, its
//! description, its lists and inline threads as headings, and each comment.
//! The description and each comment are markdown their authors wrote and go
//! in as written, HTML included, each in a box and a section of its own, so
//! that a tag one leaves open cannot reach the next. Everything else here
//! is plain text.

use anyhow::{Context, Result};
use datalib_blob_store::ref_address;
use datalib_etl::remote_media::{self, Text};
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{self, chip, markdown, name, text, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::message::MessageHeader;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::parts;
use datalib_etl_render::section::{msg_class, Section};
use datalib_etl_render::title::Title;
use datalib_etl_render::words::of_markdown;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::search_terms::{SearchTerm, SearchTermKind};
use datalib_time::record_stamp_ms;
use serde::{Deserialize, Serialize};

use crate::organize::Forge;
use crate::{Author, ChangeRequest, Comment, List};

/// What a change request's description is called in its id, and how it sorts
/// among the page's parts.
const DESCRIPTION: &str = "1 description";

impl List {
    /// The same, for the heading over a list.
    fn key(self) -> &'static str {
        match self {
            List::Reviews => "2 reviews",
            List::General => "3 general",
            List::Inline => "4 inline",
        }
    }

    fn name(self) -> &'static str {
        match self {
            List::Reviews => "Reviews",
            List::General => "General discussion",
            List::Inline => "Inline comments",
        }
    }
}

/// The file and line of a thread of inline comments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Anchor(String, i64);

impl Anchor {
    fn of(c: &Comment) -> Self {
        let path = c.path.clone().unwrap_or_else(|| "unknown".into());
        Anchor(path, c.line.unwrap_or(0))
    }
}

/// A part of the page with comments in it: a list, or a thread of one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Part {
    list: List,
    at: Option<Anchor>,
}

impl Part {
    /// Where `c` sits, in the thread that `first` began. A thread stays at
    /// the line it was begun at, though the diff has moved under a reply.
    pub fn of(c: &Comment, first: &Comment) -> Self {
        let at = (c.list == List::Inline).then(|| Anchor::of(first));
        Part { list: c.list, at }
    }

    /// The list it is, or is a thread of.
    pub fn list(&self) -> Self {
        Part {
            list: self.list,
            at: None,
        }
    }

    pub fn is_thread(&self) -> bool {
        self.at.is_some()
    }

    /// How the unit that makes it, on the change request `on`, is named.
    pub fn unit(&self, on: &str) -> String {
        serde_json::json!([on, self]).to_string()
    }

    pub fn of_unit(unit: &str) -> Result<(String, Self)> {
        serde_json::from_str(unit).with_context(|| format!("{unit} names no part of a page"))
    }

    /// Its heading is at 0 of this, and its comments at 1.
    fn order(&self) -> OrderKey {
        let list = OrderKey::default().text(self.list.key());
        match &self.at {
            None => list,
            Some(Anchor(path, line)) => list.text(path).number(*line),
        }
    }
}

/// The page `forge` makes of `cr`, number `number` of `container`, and
/// `comments`, none of them a reply: for a sample, which has no raw store.
pub fn whole_page(
    forge: &Forge,
    (container, number): (&str, u32),
    cr: &ChangeRequest,
    comments: &[Comment],
) -> Result<RenderedDocument> {
    let page = Page {
        forge,
        raw_id: format!("{container}{}{number}", forge.profile.number_sigil),
        uuid: cr.id.uuid.clone(),
        forge_id: cr.id.natural_key.clone(),
        container_uuid: (forge.profile.container_id)(&forge.source_id, container).uuid,
        url: cr.url.clone(),
    };
    let mut nodes = vec![page.own(cr, container, number, comments.len() as i64)?];
    nodes.extend(page.description(cr)?);
    for c in comments {
        let part = Part::of(c, c);
        nodes.push(page.part(&part)?);
        nodes.push(page.comment(c, &part)?);
    }
    RenderedDocument::of_parts(&page.uuid, nodes)
}

/// The page of one change request, which knows none of what it says.
pub(crate) struct Page<'a> {
    pub forge: &'a Forge,
    /// The raw store's id for it, `<repository>#<number>`.
    pub raw_id: String,
    pub uuid: String,
    /// The forge's own.
    pub forge_id: String,
    pub container_uuid: String,
    pub url: Option<String>,
}

impl Page<'_> {
    fn under(&self, parent: &str) -> Lineage {
        Lineage {
            parent_uuid: Some(parent.to_string()),
            place_uuid: Some(self.container_uuid.clone()),
        }
    }

    /// `row` as a node of the page.
    fn node(&self, row: DatalibNodeBuilder, section: Section) -> Result<NodeParts> {
        let mut problems = Vec::new();
        let row = row
            .provider(self.forge.profile.provider)
            .source_label(self.forge.profile.source_label)
            .document_uuid(Some(self.uuid.clone()))
            .build_or_record(&self.forge.source_id, &self.uuid, &mut problems);
        let row = row.with_context(|| format!("{}: {problems:?}", self.raw_id))?;
        Ok(NodeParts {
            section: Some(section),
            problems,
            ..NodeParts::of(DatalibNode {
                source_id: Some(self.forge.source_id.clone()),
                ..row
            })
        })
    }

    /// A body as its author wrote it, each image it loads named by its key
    /// in the blob store.
    fn body(&self, body: &str) -> Vec<Block> {
        let forge = self.forge.profile;
        let base = (forge.hosts.base)(&self.raw_id);
        let kind = base.as_deref().map_or(Text::Markdown, Text::MarkdownUnder);
        markdown(&remote_media::rewrite(kind, body, |url| {
            let edge = forge.hosts.edge(url, forge.attachments, forge.remote_media);
            Some(ref_address(&self.forge.files_in, edge, url))
        }))
    }

    /// One message in its box: the header line, then its body. A review
    /// with no body is a bare approval, so its header says everything.
    fn message(&self, uuid: &str, header: Block, body: &str) -> Section {
        let mut says = vec![header];
        says.extend(self.body(body));
        let class = msg_class(self.forge.profile.provider, &[]);
        Section::in_box(uuid, class, says)
    }

    /// The change request's own node: its title and the state line. It is
    /// called by its title and then which one it is, `Title (warp#7)`.
    pub fn own(
        &self,
        cr: &ChangeRequest,
        container: &str,
        number: u32,
        comments: i64,
    ) -> Result<NodeParts> {
        let forge = self.forge.profile;
        let full = format!("{container}{}{number}", forge.number_sigil);
        let short = full.rsplit('/').next().unwrap_or(&full);
        let which_one = format!("({short})");
        let called = format!("{} {which_one}", cr.title);
        let node = DataNodeRow::new(&self.uuid, &self.forge.source_id, forge.kind)
            .named(called.clone())
            .upstream(cr.id.entity_kind, cr.id.natural_key.clone(), None)
            .under(&self.under(&self.container_uuid));
        let words = format!("{}\n\n{}", cr.title, of_markdown(&cr.body).text);
        let row = written(DatalibNode::builder().node(&node), &cr.author)
            .is_document(true)
            .item_count(Some(1 + comments))
            .created_at(cr.created_at.clone())
            .modified_at(cr.updated_at.clone())
            .words(words.trim_end().to_string())
            .source_url(cr.url.clone());

        let title = Title {
            suffix: Some(&which_one),
            text: &cr.title,
            document_uuid: Some(&self.uuid),
            source_url: cr.url.as_deref(),
        };
        let code = |s: &Option<String>| Inline::Code(s.clone().unwrap_or_else(|| "?".into()));
        let mut says = vec![
            title.block(),
            Block::Para(vec![
                blocks::em(cr.state.as_deref().unwrap_or("unknown")),
                text(" — "),
                person(&cr.author),
                text(" — "),
                code(&cr.from_ref),
                text(" → "),
                code(&cr.to_ref),
            ]),
            Block::Heading(2, vec![text("Description")]),
        ];
        if cr.body.trim().is_empty() {
            says.push(Block::Para(vec![blocks::em("(no description)")]));
        }
        let section = Section::says(Some(&self.uuid), says).at(OrderKey::default().number(0));

        let front = Front::new()
            .plain("provider", forge.provider)
            .text(forge.container_key, container)
            .plain(forge.number_key, number)
            .name("name", called)
            // What search indexes it under: its name with the owner, so that
            // `enterprise/warp-core#1701` is found as written too.
            .name("title", format!("{} ({full})", cr.title))
            .text_or_null("state", cr.state.as_deref())
            .text_or_null("author", cr.author.shown.as_deref())
            .text_or_null("created_at", cr.created_at.as_deref())
            .text_or_null("modified_at", cr.updated_at.as_deref())
            .text_or_null("merged_at", cr.merged_at.as_deref())
            .text_or_null("head_sha", cr.head_sha.as_deref())
            .text_or_null("base_sha", cr.base_sha.as_deref())
            .text_or_null(forge.from_ref_key, cr.from_ref.as_deref())
            .text_or_null(forge.to_ref_key, cr.to_ref.as_deref());

        let mut own = self.node(row, section)?;
        let mut terms = vec![
            // Its title alone, for `subject:`, which takes a whole name.
            SearchTerm::new(SearchTermKind::Title, &cr.title),
            SearchTerm::new(SearchTermKind::Reference, &full),
        ];
        if short != full {
            terms.push(SearchTerm::new(SearchTermKind::Reference, short));
        }
        own.row.set_supplied_terms(terms);
        own.document = Some(DocumentFacts {
            front,
            ..DocumentFacts::default()
        });
        Ok(own)
    }

    /// What it was opened with, where that is anything.
    pub fn description(&self, cr: &ChangeRequest) -> Result<Option<NodeParts>> {
        if cr.body.trim().is_empty() {
            return Ok(None);
        }
        let id =
            (self.forge.profile.part_id)(&self.forge.source_id, &self.forge_id, &[DESCRIPTION]);
        let at = self.under(&self.uuid);
        let node = parts::named(id, &self.forge.source_id, &at, "Description", DESCRIPTION);
        let header = header(&cr.author, cr.created_at.as_deref(), cr.url.as_deref(), &[]);
        let section = self.message(&node.uuid, header, &cr.body);
        let row = written(DatalibNode::builder().node(&node), &cr.author)
            .created_at(cr.created_at.clone())
            .modified_at(cr.updated_at.clone())
            .words(of_markdown(&cr.body).text)
            .source_url(cr.url.clone());
        let order = OrderKey::default().text(DESCRIPTION);
        self.node(row, section.at(order)).map(Some)
    }

    fn part_node(&self, part: &Part) -> DataNodeRow {
        let (forge, source_id) = (self.forge.profile, &self.forge.source_id);
        let id = |key: &[&str]| (forge.part_id)(source_id, &self.forge_id, key);
        let list = part.list.key();
        match &part.at {
            None => {
                let under = self.under(&self.uuid);
                parts::named(id(&[list]), source_id, &under, part.list.name(), list)
            }
            Some(Anchor(path, line)) => {
                let under = self.under(&id(&[list]).uuid);
                let sort = format!("{path}\u{1f}{line:020}");
                let called = format!("{path}:{line}");
                let id = id(&[list, path, &line.to_string()]);
                parts::named(id, source_id, &under, &called, &sort)
            }
        }
    }

    /// The heading over a list, or over a thread of inline comments.
    pub fn part(&self, part: &Part) -> Result<NodeParts> {
        let node = self.part_node(part);
        let called = node.name.clone().unwrap_or_default();
        let heading = match part.at {
            None => Block::Heading(2, vec![text(&called)]),
            Some(_) => Block::Heading(3, vec![Inline::Code(called.clone())]),
        };
        let section = Section::says(Some(&node.uuid), vec![heading]).at(part.order().number(0));
        self.node(DatalibNode::builder().node(&node).words(called), section)
    }

    /// `c` under `part`, among the others by when it was written.
    pub fn comment(&self, c: &Comment, part: &Part) -> Result<NodeParts> {
        let state = c.state.as_deref().filter(|s| !s.is_empty());
        let reply = c.in_reply_to.is_some().then_some("reply");
        let tags: Vec<&str> = state.into_iter().chain(reply).collect();
        let header = header(&c.author, c.created_at.as_deref(), c.url.as_deref(), &tags);
        let at_ms = c.created_at.as_deref().and_then(record_stamp_ms);
        let order = part.order().number(1).number(at_ms.unwrap_or(i64::MIN));
        let section = self.message(&c.id.uuid, header, &c.body);
        // Both forges stamp `updated_at` on every comment, equal to
        // `created_at` until it is edited; only an edit is a change.
        let edited = c
            .updated_at
            .clone()
            .filter(|u| c.created_at.as_ref() != Some(u));
        let row = DatalibNode::builder()
            .uuid(c.id.uuid.clone())
            .kind(c.kind)
            .item_count(Some(1))
            .created_at(c.created_at.clone())
            .modified_at(edited)
            .words(of_markdown(&c.body).text)
            .source_url(c.url.clone())
            .upstream_id(Some(c.id.natural_key.clone()))
            .upstream_entity_kind(Some(c.id.entity_kind.to_string()))
            .lineage(&self.under(&self.part_node(part).uuid));
        self.node(
            written(row, &c.author),
            section.at(order.text(&c.id.natural_key)),
        )
    }
}

fn written(row: DatalibNodeBuilder, by: &Author) -> DatalibNodeBuilder {
    row.author(by.shown.clone())
        .author_handle(by.handle.as_ref().map(|h| h.as_str().to_string()))
}

/// Who wrote something: a chip where the forge gave an account, else
/// `@login` as text.
fn person(by: &Author) -> Inline {
    let shown = by.shown.as_deref().unwrap_or("unknown");
    match &by.handle {
        Some(h) => chip(shown, h),
        None => name(format!("@{shown}")),
    }
}

fn header(by: &Author, stamp: Option<&str>, source_url: Option<&str>, tags: &[&str]) -> Block {
    let shown = by.shown.as_deref().unwrap_or("unknown");
    let login = format!("@{shown}");
    MessageHeader {
        author: if by.handle.is_some() { shown } else { &login },
        handle: by.handle.as_ref(),
        stamp,
        source_url,
        tags,
        ..Default::default()
    }
    .block()
}
