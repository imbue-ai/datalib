//! Writes one JSON file for `//datalib/ui:unit_test`'s
//! `hostile_text.test.ts`, which renders it through the app's own
//! markdown-it and sanitizer: the markdown every shared renderer makes
//! when each plain-text field holds a string of HTML and markdown, and
//! the escape helpers' output for a few hundred generated strings.
//! The page is the judge of whether text reads as typed, so the
//! judging happens there; this only produces the markdown.
//!
//! It reaches the renderers through their public entry points:
//! chat-common, calendar-common, contact-common, forge-render-common,
//! Slack's mrkdwn conversion, `MessageHeader` and `Title`. A provider's
//! own private text paths (Facebook posts, Claude's tool results, a
//! time-series page's facts) are not reached here and keep their own
//! tests.
//!
//! It also renders the text-edge library, `etl/text_edges/cases.toml`
//! (`edges.rs`), for `text_edges.test.ts` to judge the same way.

mod kinds;
use std::collections::{BTreeMap, HashMap};

use anyhow::{bail, Context, Result};
use datalib_contact_schema::{ContactKind, Detail, NormalizedContact};
use datalib_etl::progress::Progress;
use datalib_etl_calendar_common::{Calendar, EventDocument};
use datalib_etl_chat_common::render::ENTITY_KIND_CONVERSATION;
use datalib_etl_chat_common::types::{AuthorKind, OrphanReactions, Recipient, RecipientRole};
use datalib_etl_chat_common::{
    ItemKind, NormalizedAttachment, NormalizedChat, NormalizedChatItem, NormalizedDoc,
    NormalizedReaction, RecordStampPrecision, RenderProfile,
};
use datalib_etl_contact_common::{ContactDoc, ContactRenderProfile};
use datalib_etl_forge_render_common::{ChangeRequest, Comment, ForgeProfile, Parsed};
use datalib_etl_github_render::render::PROFILE as GITHUB;
use datalib_etl_render::blocks::{draw, typed};
use datalib_etl_render::event::{
    Attendee, Changed, Event, EventLink, EventPage, EventTime, GuestAnswers, Person, QuestionAnswer,
};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::html;
use datalib_etl_render::inputs::Inputs;
use datalib_etl_render::message::MessageHeader;
use datalib_etl_render::title::Title;
use datalib_etl_slack_render::render::mrkdwn::{self, Labels};
use datalib_id::Identity;
use datalib_schema::providers::Provider;
use serde::Serialize;

mod edges;

/// HTML and markdown in one string, tagged so each field's copy can be
/// told apart on the page: a tag, a link, an image, a table cell, a
/// code span, an entity, a blank line that would end an HTML block, and
/// a rule that would underline the line above into a heading. Two
/// characters of `tag` keep it under `Title`'s clamp.
fn hostile(tag: &str) -> String {
    format!(
        "<b>{tag}</b> [{tag}](https://e.test) ![{tag}](https://t.test/i.png) {tag}|b `{tag}` \
         &amp;{tag}\n\n<i>{tag}</i>\n---\n{tag}."
    )
}

/// What Slack sends for someone typing [`hostile`] — `&`, `<` and `>`
/// as entities — less the code span, which is Slack's own markup.
fn slack_typed(tag: &str) -> String {
    hostile(tag).replace(&format!("`{tag}` "), "")
}

fn slack_encoded(typed: &str) -> String {
    typed
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[derive(Serialize)]
struct Corpus {
    documents: Vec<Document>,
    escapes: Vec<Escape>,
    edges: edges::Edges,
}

#[derive(Serialize)]
struct Document {
    name: String,
    md: String,
    /// Each field whose text must read on the page exactly as typed.
    expect: Vec<Expect>,
}

#[derive(Serialize)]
struct Expect {
    field: &'static str,
    typed: String,
}

#[derive(Serialize)]
struct Escape {
    helper: &'static str,
    input: String,
    md: String,
}

/// Field name → tag, so a failure on the page names the field.
#[derive(Default)]
struct Fields(Vec<(&'static str, String)>);

impl Fields {
    fn tag(&mut self, field: &'static str) -> String {
        let n = self.0.len();
        let tag = format!(
            "{}{}",
            char::from(b'a' + (n / 10) as u8),
            char::from(b'0' + (n % 10) as u8)
        );
        self.0.push((field, tag.clone()));
        tag
    }

    fn hostile(&mut self, field: &'static str) -> String {
        hostile(&self.tag(field))
    }

    fn expect(&self, fields: &[&'static str]) -> Vec<Expect> {
        fields
            .iter()
            .map(|f| {
                let (_, tag) = self
                    .0
                    .iter()
                    .find(|(name, _)| name == f)
                    .unwrap_or_else(|| panic!("no field {f}"));
                Expect {
                    field: f,
                    typed: hostile(tag),
                }
            })
            .collect()
    }
}

// Writing the corpus path is this tool's output; there is no log.
#[allow(clippy::disallowed_macros)]
fn main() -> Result<()> {
    let Some(out) = std::env::args().nth(1) else {
        bail!("usage: render_hostile_samples <out.json>");
    };
    let mut documents = Vec::new();
    documents.extend(header_and_title());
    documents.extend(chat_common()?);
    documents.extend(calendar()?);
    documents.extend(contacts()?);
    documents.extend(forge()?);
    documents.extend(slack());
    documents.push(slack_code());
    let corpus = Corpus {
        documents,
        escapes: escapes(),
        edges: edges::edges()?,
    };
    std::fs::write(&out, serde_json::to_string_pretty(&corpus)?)
        .with_context(|| format!("write {out}"))?;
    println!("{out}");
    Ok(())
}

fn header_and_title() -> Vec<Document> {
    let mut f = Fields::default();
    let author = f.hostile("message header author");
    let header = MessageHeader {
        author: &author,
        handle: None,
        date_ms: Some(12_602_794_200_000),
        offset_secs: None,
        source_url: None,
        ..Default::default()
    }
    .render();
    let text = f.hostile("title text");
    let suffix = f.hostile("title suffix");
    let title = Title {
        text: &text,
        suffix: Some(&suffix),
        document_uuid: Some("00000000-0000-8000-8000-000000000001"),
        source_url: None,
    }
    .render();
    vec![
        Document {
            name: "MessageHeader".into(),
            md: format!("{header}\n"),
            expect: f.expect(&["message header author"]),
        },
        Document {
            name: "Title".into(),
            md: title,
            expect: f.expect(&["title text", "title suffix"]),
        },
    ]
}

/// Each document as `(name, markdown)`, named by its family and uuid.
fn named(docs: Vec<RenderedDocument>, family: &str) -> Vec<(String, String)> {
    docs.into_iter()
        .map(|d| (format!("{family}: {}", d.document_uuid), d.markdown()))
        .collect()
}

fn chat_common() -> Result<Vec<Document>> {
    let mut f = Fields::default();
    let profile = RenderProfile {
        provider: Provider::Signal,
        source_label: "Signal".to_string(),
        chat_kind: datalib_etl_chat_common::kinds::CHAT,
        message_kind: crate::kinds::MESSAGE,
        reaction_kind: crate::kinds::REACTION,
        chat_entity_kind: ENTITY_KIND_CONVERSATION,
        stamp_precision: RecordStampPrecision::Seconds,
        render_version: 1,
        layout: datalib_etl_chat_common::Layout::Conversation,
        remote_media: None,
    };
    let item = |uuid: &str, author: String, text: Option<String>| NormalizedChatItem {
        place: None,
        reply_to: None,
        message_uuid: uuid.to_string(),
        author_handle: None,
        author_kind: AuthorKind::Named,
        author_display: author,
        date_ms: Some(12_602_794_200_000),
        date_offset_secs: None,
        text: typed(&text.unwrap_or_default()),
        kind: ItemKind::Text,
        attachments: vec![],
        reactions: vec![],
        labels: Vec::new(),
        system_note: None,
        source_url: None,
        kind_label: None,
        source_ref: None,
        is_aside: false,
        message_id_header: None,
        branch: Vec::new(),
        unread: false,
        replies: None,
        recipients: Vec::new(),
        mentions: Vec::new(),
        problems: Vec::new(),
    };
    let reaction = |uuid: &str, emoji: String, who: String| NormalizedReaction {
        count: 1,
        reaction_uuid: uuid.to_string(),
        reactor_handle: None,
        reactor_kind: AuthorKind::Named,
        reactor_display: who,
        emoji,
        image: None,
        date_ms: Some(12_602_794_200_000),
        source_ref: None,
    };
    let attachment = |rel: Option<&str>, name: String, url: Option<String>| NormalizedAttachment {
        href: rel.map(str::to_string),
        file_name: Some(name),
        mime_type: Some("application/octet-stream".into()),
        byte_len: Some(1701),
        source_url: url,
        ref_id: None,
        key: None,
    };

    let mut said = item(
        "m1",
        f.hostile("item author"),
        Some(f.hostile("item text (plain)")),
    );
    said.labels = vec![f.hostile("item label")];
    said.recipients = vec![Recipient {
        role: RecipientRole::To,
        display: f.hostile("recipient"),
        handle: None,
        drawn: true,
    }];
    said.reactions = vec![reaction(
        "r1",
        f.hostile("reaction emoji"),
        f.hostile("reactor"),
    )];
    let mut system = item("m2", String::new(), None);
    system.kind = ItemKind::System;
    system.system_note = Some(f.hostile("system note"));
    let mut files = item("m3", "Data".into(), Some(f.hostile("attachment caption")));
    files.kind = ItemKind::Attachment;
    files.attachments = vec![
        attachment(Some("blobs/a.bin"), f.hostile("attachment name"), None),
        attachment(
            None,
            f.hostile("unfetched attachment name"),
            Some(f.hostile("unfetched attachment url")),
        ),
    ];
    let chat = NormalizedChat {
        named_after: Vec::new(),
        account_handles: Vec::new(),
        inputs: Vec::new(),
        id: "hostile-chat".into(),
        containers: Vec::new(),
        filed_under: Vec::new(),
        kind: None,
        chat_uuid: "00000000-0000-8000-8000-0000000000c1".into(),
        display: f.hostile("chat display"),
        title: Some(f.hostile("chat title")),
        author: None,
        external_id: Some(f.hostile("chat external id")),
        upstream_account: None,
        source_url: None,
        render_units: vec![NormalizedDoc {
            document_uuid: "00000000-0000-8000-8000-0000000000d1".into(),
            source_ref: None,
            items: vec![said, system, files],
            orphan_reactions: vec![OrphanReactions {
                target_native_id: f.hostile("orphan target id"),
                target_uuid: "00000000-0000-8000-8000-0000000000e1".into(),
                reactions: vec![reaction(
                    "r2",
                    f.hostile("orphan reaction emoji"),
                    f.hostile("orphan reactor"),
                )],
            }],
        }],
    };
    let mut docs = Vec::new();
    datalib_etl_chat_common::render_all(
        &profile,
        &[chat],
        "hostile",
        "hostile/ingest",
        &HashMap::new(),
        &Progress::noop(),
        &mut |doc| {
            docs.push(doc);
            Ok(())
        },
    )?;
    let expect = [
        "item author",
        "item text (plain)",
        "item label",
        "recipient",
        "reaction emoji",
        "reactor",
        "system note",
        "attachment caption",
        "attachment name",
        "unfetched attachment name",
        "unfetched attachment url",
        "chat title",
        "orphan target id",
        "orphan reaction emoji",
        "orphan reactor",
    ];
    Ok(named(docs, "chat-common")
        .into_iter()
        .map(|(name, md)| Document {
            name,
            md,
            expect: f.expect(&expect),
        })
        .collect())
}

fn calendar() -> Result<Vec<Document>> {
    let mut f = Fields::default();
    let at = |v: &str| EventTime::from_ical(v, Some("America/Los_Angeles")).expect("a time");
    let person = |name: String, email: Option<&str>| Person {
        name: Some(name),
        email: email.map(str::to_string),
    };
    let changed = Changed {
        uuid: "00000000-0000-8000-8000-0000000000e2".into(),
        was: at("20260112T090000"),
        now: Some(at("20260112T110000")),
        title: Some(f.hostile("changed occurrence title")),
    };
    let id = |uuid: &str, entity_kind, natural_key: String| Identity {
        uuid: uuid.into(),
        natural_key,
        entity_kind,
        at: None,
    };
    let calendar = Calendar {
        id: id(
            "00000000-0000-8000-8000-0000000000e3",
            "calendar",
            "bridge".into(),
        ),
        name: f.hostile("calendar label"),
        time_zone: Some("America/Los_Angeles".into()),
    };
    let document = EventDocument {
        id: id(
            "00000000-0000-8000-8000-0000000000e1",
            "event",
            f.hostile("event upstream id"),
        ),
        page: EventPage {
            event: Event {
                rules: vec!["FREQ=WEEKLY;BYDAY=MO".into()],
                title: Some(f.hostile("event title")),
                start: Some(at("20260105T090000")),
                end: Some(at("20260105T100000")),
                status: Some("confirmed".into()),
                busy: Some(true),
                location: Some(f.hostile("event location")),
                description: Some(f.hostile("event description")),
                organizer: Some(person(
                    f.hostile("organizer name"),
                    Some("picard@enterprise.test"),
                )),
                attendees: vec![Attendee {
                    person: person(f.hostile("attendee name"), Some("troi@enterprise.test")),
                    response: Some("tentative".into()),
                    ..Attendee::default()
                }],
                links: vec![EventLink {
                    label: f.hostile("event link label"),
                    url: "https://x.test/join".into(),
                }],
                answers: vec![GuestAnswers {
                    person: person(f.hostile("booking guest name"), None),
                    answers: vec![QuestionAnswer {
                        question: f.hostile("booking question"),
                        answer: f.hostile("booking answer"),
                    }],
                }],
                created: Some(f.hostile("event created")),
                modified_at: Some("2026-09-02T16:00:00+00:00".into()),
                ..Event::default()
            },
            calendar: calendar.name.clone(),
            time_zone: calendar.time_zone.clone(),
            changed: vec![changed],
            ..EventPage::default()
        },
        also_on: Vec::new(),
        calendar,
    };
    let node = document.node("hostile", "Calendar")?;
    let docs = vec![RenderedDocument::of_parts(&document.id.uuid, 1, [node])?];
    let expect = [
        "changed occurrence title",
        "event title",
        "event location",
        "event description",
        "organizer name",
        "attendee name",
        "event link label",
        "booking guest name",
        "booking question",
        "booking answer",
    ];
    Ok(named(docs, "calendar-common")
        .into_iter()
        .map(|(name, md)| Document {
            name,
            md,
            expect: f.expect(&expect),
        })
        .collect())
}

fn contacts() -> Result<Vec<Document>> {
    let mut f = Fields::default();
    let mut contact =
        NormalizedContact::new("hostile", f.hostile("contact key"), ContactKind::Person);
    contact.names = vec![f.hostile("contact name")];
    contact.org = Some(f.hostile("contact org"));
    contact.title = Some(f.hostile("contact title"));
    contact.note = Some(f.hostile("contact note"));
    contact.details = vec![Detail::new(
        f.hostile("detail label"),
        f.hostile("detail value"),
    )];
    contact.members = vec![f.hostile("contact member")];
    contact.created_at = Some("2024-01-02T00:00:00+00:00".into());
    let doc = ContactDoc {
        differs_in: Vec::new(),
        contact,
        doc_uuid: "00000000-0000-8000-8000-0000000000f1".into(),
        group_label: f.hostile("contact group"),
        address_book: None,
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    };
    let profile = ContactRenderProfile {
        provider: Provider::Contacts,
        source_label: "Contacts".into(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: "contact",
        render_version: 1,
    };
    let mut docs = Vec::new();
    datalib_etl_contact_common::render_all(
        &profile,
        &[doc],
        "hostile",
        &Progress::noop(),
        &mut |doc| {
            docs.push(doc);
            Ok(())
        },
    )?;
    let expect = [
        "contact name",
        "contact org",
        "contact title",
        "contact note",
        "detail label",
        "detail value",
        "contact member",
    ];
    Ok(named(docs, "contact-common")
        .into_iter()
        .map(|(name, md)| Document {
            name,
            md,
            expect: f.expect(&expect),
        })
        .collect())
}

fn forge() -> Result<Vec<Document>> {
    let mut f = Fields::default();
    let profile = ForgeProfile {
        provider: Provider::Github,
        tag: "github",
        source_label: "GitHub",
        doc_kind: crate::kinds::GITHUB_PR,
        doc_entity_kind: "pull_request",
        user_entity_kind: "user",
        table: "pull_requests",
        container_key: "repo",
        number_key: "pr_number",
        from_ref_key: "head_ref",
        to_ref_key: "base_ref",
        number_sigil: '#',
        reviews: true,
        hosts: GITHUB.hosts,
        attachments: GITHUB.attachments,
        remote_media: GITHUB.remote_media,
        part_id: GITHUB.part_id,
        render_version: 1,
    };
    let cr = ChangeRequest {
        uuid: "00000000-0000-8000-8000-000000000101".into(),
        id: 1,
        row_id: "r".into(),
        container: "o/repo".into(),
        container_node: None,
        number: 7,
        title: f.hostile("change request title"),
        // Authored markdown, shown as markdown.
        body: "**Engage**".into(),
        state: Some(f.hostile("change request state")),
        url: None,
        head_sha: Some(f.hostile("head sha")),
        base_sha: None,
        from_ref: Some(f.hostile("from ref")),
        to_ref: Some(f.hostile("to ref")),
        author: Some(f.hostile("change request author")),
        // A chip, whose text is the name as typed.
        author_handle: datalib_handle::Handle::github("data-soong"),
        created_at: Some(f.hostile("created at")),
        updated_at: None,
        merged_at: None,
    };
    let comment = Comment {
        uuid: "00000000-0000-8000-8000-000000000102".into(),
        table: "review_comments",
        row_id: "c1".into(),
        parent_row_id: "r".into(),
        kind: crate::kinds::REVIEW_COMMENT,
        entity_kind: "review_comment",
        section: datalib_etl_forge_render_common::Section::Inline,
        external_id: 1,
        in_reply_to_id: None,
        author: Some(f.hostile("comment author")),
        author_handle: None,
        body: "*looks good*".into(),
        url: Some("https://x.test/c".into()),
        path: Some(f.hostile("comment path")),
        line: Some(3),
        created_at: Some(f.hostile("comment created at")),
        updated_at: None,
        state: Some(f.hostile("comment state")),
    };
    let parsed = Parsed {
        change_requests: vec![cr],
        comments: vec![comment],
        ..Default::default()
    };
    let mut docs = Vec::new();
    datalib_etl_forge_render_common::render_all(
        &profile,
        &parsed,
        "hostile",
        "github/ingest",
        &Progress::noop(),
        &mut |doc| {
            docs.push(doc);
            Ok(())
        },
    )?;
    let expect = [
        "change request title",
        "change request state",
        "from ref",
        "to ref",
        "change request author",
        "comment author",
        "comment path",
        "comment created at",
        "comment state",
    ];
    Ok(named(docs, "forge-render-common")
        .into_iter()
        .map(|(name, md)| Document {
            name,
            md,
            expect: f.expect(&expect),
        })
        .collect())
}

fn slack() -> Vec<Document> {
    let mut f = Fields::default();
    let body = f.tag("slack text");
    let user = f.tag("slack user name");
    let label = f.tag("slack mention label");
    let channel = f.tag("slack channel name");
    let link = f.tag("slack link label");
    let users = BTreeMap::from([("U1".to_string(), hostile(&user))]);
    let channels = BTreeMap::from([("C1".to_string(), hostile(&channel))]);
    let inputs = Inputs::default();
    // A workspace id, so each mention is a chip link: the hostile name
    // then appears in a link's text and its title too.
    let labels = Labels {
        users: inputs.lookup("users", &users),
        channels: inputs.lookup("channels", &channels),
        team_id: "T1",
        emoji: None,
    };
    let text = format!(
        "{}\nby <@U1> and <@U2|{}> in <#C1>, see <https://x.test/a|{}>",
        slack_encoded(&slack_typed(&body)),
        slack_encoded(&slack_typed(&label)),
        slack_encoded(&slack_typed(&link)),
    );
    let expect = vec![
        Expect {
            field: "slack text",
            typed: slack_typed(&body),
        },
        Expect {
            field: "slack user name",
            typed: hostile(&user),
        },
        Expect {
            field: "slack mention label",
            typed: slack_typed(&label),
        },
        Expect {
            field: "slack channel name",
            typed: hostile(&channel),
        },
        Expect {
            field: "slack link label",
            typed: slack_typed(&link),
        },
    ];
    vec![Document {
        name: "slack mrkdwn".into(),
        md: draw(&mrkdwn::read(&text, labels)),
        expect,
    }]
}

/// Backticks that markdown would not read as code: across a blank line,
/// round a line that starts a block, or one in a link's label beside
/// code. What they hold must show as typed, never as an HTML block, a
/// heading or a link.
fn slack_code() -> Document {
    let mut f = Fields::default();
    let html = f.tag("slack backticks round an HTML block");
    let heading = f.tag("slack backticks round a heading");
    let joined = f.tag("slack code over a heading line");
    let label = f.tag("slack link label beside code");
    let typed = [
        (
            "slack backticks round an HTML block",
            format!("`{html}\n\n<img src=x>\n\n`"),
            format!("`{html} <img src=x> `"),
        ),
        (
            "slack backticks round a heading",
            format!("`{heading}\n\n## [{heading}](https://e.test)\n\n`"),
            format!("`{heading} ## [{heading}](https://e.test) `"),
        ),
        (
            "slack code over a heading line",
            format!("`{joined}\n## [{joined}](https://e.test)`"),
            format!("{joined} ## [{joined}](https://e.test)"),
        ),
    ];
    let mut text: Vec<String> = typed.iter().map(|(_, t, _)| slack_encoded(t)).collect();
    text.push(format!(
        "<https://x.test/a|{label}`b> `{}`",
        slack_encoded("<img src=x>")
    ));
    let mut expect: Vec<Expect> = typed
        .into_iter()
        .map(|(field, _, shown)| Expect {
            field,
            typed: shown,
        })
        .collect();
    expect.push(Expect {
        field: "slack link label beside code",
        typed: format!("{label}`b <img src=x>"),
    });
    let inputs = Inputs::default();
    let none = BTreeMap::new();
    let labels = Labels {
        users: inputs.lookup("users", &none),
        channels: inputs.lookup("channels", &none),
        team_id: "T1",
        emoji: None,
    };
    Document {
        name: "slack code".into(),
        md: draw(&mrkdwn::read(&text.join("\n\n"), labels)),
        expect,
    }
}

/// Strings from an alphabet of every character markdown or HTML gives a
/// meaning to, each run through the helpers in the context it is meant
/// for. Deterministic, so a failure reproduces.
fn escapes() -> Vec<Escape> {
    const ANY: &[char] = &[
        'a', 'b', 'm', 'p', '1', ' ', ' ', '\t', '\n', '\r', '<', '>', '&', '"', '\'', '`', '*',
        '_', '[', ']', '(', ')', '!', '#', '-', '+', '=', '|', '\\', '~', ':', '/', '.', ';', '{',
        '}', '%', '$',
    ];
    let mut rng = XorShift(0x5eed_1701_d00d_cafe);
    let mut out = Vec::new();
    for _ in 0..300 {
        let s = rng.string(ANY, 24);
        out.push(Escape {
            helper: "escape_md_inline",
            md: format!("p: {}", html::escape_md_inline(&s)),
            input: s.clone(),
        });
        out.push(Escape {
            helper: "escape_text",
            md: format!("<div class=\"t\">{}</div>", html::escape_text(&s)),
            input: s.clone(),
        });
        out.push(Escape {
            helper: "escape_attr",
            md: format!(
                "p: <time class=\"msg-ts\" title=\"{}\">x</time>",
                html::escape_attr(&s)
            ),
            input: s.clone(),
        });
        if !s.is_empty() {
            out.push(Escape {
                helper: "md_code_span",
                md: format!("p: {}", html::md_code_span(&s)),
                input: s.clone(),
            });
        }
        // A block keeps a person's emphasis on purpose, so its strings
        // leave out the two characters that make it.
        let block: String = s.chars().filter(|c| !matches!(c, '*' | '_')).collect();
        out.push(Escape {
            helper: "escape_md_block",
            md: html::escape_md_block(&block),
            input: block,
        });
    }
    out
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn string(&mut self, alphabet: &[char], max_len: u64) -> String {
        let len = self.next() % (max_len + 1);
        (0..len)
            .map(|_| alphabet[(self.next() % alphabet.len() as u64) as usize])
            .collect()
    }
}
