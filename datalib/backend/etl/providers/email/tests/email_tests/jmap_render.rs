//! End-to-end render test: build a tiny in-memory `ParsedEmail`
//! whose per-render-unit `BlobBundle` carries real RFC 5322 `.eml` bytes
//! for each email, render it through `render_all`, and assert the
//! page and the datalib_nodes it emits. Doesn't need a real JMAP server or
//! HTTP playback — exercises the renderer in isolation.

use datalib_etl::blob_cas::{blake3_hex, BlobBundle};
use datalib_etl::progress::Progress;
use datalib_etl::read_marks::ReadMark;
use datalib_etl_email::ingest::db::{EmailJoins, LoadedAttachment, LoadedEmail};
use datalib_etl_email_render::render::ids;
use datalib_etl_email_render::render::parse::{EmailThreadRenderUnit, Shared};
use datalib_etl_email_render::render::render::{render_all, OutlinkFormat};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::section::join;
use serde_json::json;

const EML_E1: &str = "From: Alice <a@x.test>\r\n\
                      To: Bob <b@x.test>\r\n\
                      Subject: Hello\r\n\
                      Date: Thu, 1 Jan 2026 00:00:00 +0000\r\n\
                      Content-Type: text/plain; charset=utf-8\r\n\
                      \r\n\
                      first message body\r\n";

const EML_E2: &str = "From: Bob <b@x.test>\r\n\
                      Subject: Re: Hello\r\n\
                      Date: Fri, 2 Jan 2026 00:00:00 +0000\r\n\
                      Content-Type: text/plain; charset=utf-8\r\n\
                      \r\n\
                      reply body\r\n";

/// The step whose blob store holds every `.eml` here.
const STEP: &str = "fastmail/ingest";

fn insert_eml(bundle: &mut BlobBundle, ref_id: &str, body: &[u8]) {
    bundle.add_stored_with_bytes(ref_id, STEP, body.to_vec(), Some("message/rfc822".into()));
}

/// What a render is handed: the shared rows and one page of threads.
struct ParsedEmail {
    shared: Shared,
    docs: Vec<EmailThreadRenderUnit>,
}

/// Account `A1` (thad@example.com) with one Inbox, holding one thread.
fn one_thread(
    thread_id: &str,
    emails: Vec<LoadedEmail>,
    joins: EmailJoins,
    blobs: BlobBundle,
) -> ParsedEmail {
    ParsedEmail {
        shared: Shared {
            accounts: vec![(
                "A1".into(),
                json!({"name": "thad@example.com", "isPersonal": true}),
            )],
            mailboxes: vec![json!({"id": "M-inbox", "name": "Inbox", "role": "inbox"})],
            mailbox_accounts: [("M-inbox".to_string(), "A1".to_string())].into(),
        },
        docs: vec![EmailThreadRenderUnit {
            account_id: "A1".into(),
            thread_id: thread_id.into(),
            emails,
            joins,
            blobs,
            marks: Default::default(),
            inputs: Default::default(),
        }],
    }
}

/// Every document rendering `parsed` as source `source` completes.
fn render(parsed: &ParsedEmail, source: &str, outlink: OutlinkFormat) -> Vec<RenderedDocument> {
    let mut docs = Vec::new();
    render_all(
        &parsed.shared,
        &parsed.docs,
        source,
        &format!("{source}/ingest"),
        Some(outlink),
        &Progress::noop(),
        &mut |doc| {
            docs.push(doc);
            Ok(())
        },
    )
    .expect("render_all");
    docs
}

/// The markdown of the one document in `docs`.
fn only_page(docs: &[RenderedDocument]) -> String {
    let [doc] = docs else {
        panic!("expected exactly one document, got {}", docs.len())
    };
    join(&doc.sections)
}

/// The decoded bytes of the attachment `make_loaded` lists.
const PDF: &[u8] = b"hello-pdf-12";

/// Where a page finds the part whose decoded bytes are `part`, inside the
/// `.eml` stored under `blob_id`: by the `.eml`'s key.
fn part_address(blob_id: &str, part: &[u8]) -> String {
    format!(
        "/data/{STEP}/ref/email_blobs/{blob_id}/part/{}",
        blake3_hex(part)
    )
}

fn make_loaded() -> ParsedEmail {
    let emails = vec![
        LoadedEmail {
            id: "E1".into(),
            account_id: "A1".into(),
            thread_id: "T1".into(),
            blob_id: "B-eml-1".into(),
            message_id: None,
            in_reply_to: None,
            references: None,
            received_at: Some("2026-01-01T00:00:00Z".into()),
            sent_at: None,
            size: Some(EML_E1.len() as i64),
            subject: Some("Hello".into()),
            from_json: Some(r#"[{"name":"Alice","email":"a@x.test"}]"#.into()),
            to_json: None,
            cc_json: None,
            has_attachment: false,
        },
        LoadedEmail {
            id: "E2".into(),
            account_id: "A1".into(),
            thread_id: "T1".into(),
            blob_id: "B-eml-2".into(),
            message_id: None,
            in_reply_to: None,
            references: None,
            received_at: Some("2026-01-02T00:00:00Z".into()),
            sent_at: None,
            size: Some(EML_E2.len() as i64),
            subject: Some("Re: Hello".into()),
            from_json: Some(r#"[{"name":"Bob","email":"b@x.test"}]"#.into()),
            to_json: None,
            cc_json: None,
            has_attachment: true,
        },
    ];

    let mut joins = EmailJoins::default();
    joins.mailboxes.insert("E1".into(), vec!["M-inbox".into()]);
    joins.mailboxes.insert("E2".into(), vec!["M-inbox".into()]);
    joins.keywords.insert("E2".into(), vec!["$flagged".into()]);
    joins.attachments.insert(
        "E2".into(),
        vec![LoadedAttachment {
            part_id: "2".into(),
            blob_id: blake3_hex(PDF),
            name: Some("doc.pdf".into()),
            content_type: Some("application/pdf".into()),
            size: Some(12),
            disposition: Some("attachment".into()),
            cid: None,
        }],
    );

    let mut bundle = BlobBundle::new();
    insert_eml(&mut bundle, "B-eml-1", EML_E1.as_bytes());
    insert_eml(&mut bundle, "B-eml-2", EML_E2.as_bytes());

    let mut parsed = one_thread("T1", emails, joins, bundle);
    for id in ["E1", "E2"] {
        parsed.docs[0].marks.insert(id.into(), ReadMark::Read(true));
    }
    parsed
}

#[test]
fn render_smoke_produces_one_page_and_its_rows() {
    let parsed = make_loaded();
    let completed = render(&parsed, "fastmail", OutlinkFormat::Fastmail);
    assert_eq!(completed.len(), 1, "one on_doc_complete call");

    let tuid = ids::thread("fastmail", "A1", "T1").uuid;
    let md = only_page(&completed);
    assert!(md.contains("name: \"Hello\""), "subject as name: {md}");
    assert!(
        md.contains("external_id: \"T1\""),
        "thread_id as external_id"
    );
    assert!(md.contains("Alice"), "sender in a message header");
    assert!(
        md.contains(&format!("[doc.pdf]({})", part_address("B-eml-2", PDF))),
        "the attachment is listed at its part's address: {md}"
    );
    assert!(
        md.contains("<span class=\"msg-labels\"><span class=\"msg-label\">Inbox</span></span>"),
        "mailbox label chip rendered: {md}"
    );
    assert!(
        md.contains(
            "<span class=\"msg-label\">Starred</span> <span class=\"msg-label\">Inbox</span>"
        ),
        "a flagged email's line leads with Starred: {md}"
    );
    // The outlink is built from mailboxes, never from a flag.
    assert!(
        md.contains("https://app.fastmail.com/mail/Inbox/T1.E2"),
        "fastmail outlink for the flagged email: {md}"
    );
    // Fastmail outlink: /mail/<mailbox>/<threadId>.<emailId>.
    assert!(
        md.contains("https://app.fastmail.com/mail/Inbox/T1.E1"),
        "fastmail outlink for root email: {md}"
    );

    // The thread (chat) row and the root email row both carry the outlink.
    // Asserted on the emitted document rather than a `*.datalib_nodes.json`
    // file: the renderer writes no such file.
    let doc = &completed[0];
    let rows = &doc.rows;
    assert_eq!(
        rows[0].source_url.as_deref(),
        Some("https://app.fastmail.com/mail/Inbox/T1.E1"),
        "thread row outlink"
    );
    assert_eq!(
        rows[1].source_url.as_deref(),
        Some("https://app.fastmail.com/mail/Inbox/T1.E1"),
        "root email row outlink"
    );

    assert_eq!(doc.document_uuid, tuid);
    assert_eq!(rows.len(), 3, "1 thread + 2 emails");
    assert_eq!(rows[0].kind, "Email Thread");
    assert_eq!(rows[1].kind, "Email");
    assert_eq!(rows[2].kind, "Email");
    assert_eq!(rows[0].provider, "email");
    assert_eq!(rows[0].source_label, "Mail");
    let thread = doc.nodes().into_iter().find(|n| n.uuid == tuid).unwrap();
    assert_eq!(
        thread.parent_uuid,
        Some(ids::account("fastmail", "A1").uuid),
        "the thread sits under its account"
    );
}

// Calendar invites: the same payload arriving twice

/// The iCalendar payload, byte-identical in both places it arrives.
const ICS: &str = "BEGIN:VCALENDAR\r\n\
                   METHOD:REQUEST\r\n\
                   BEGIN:VEVENT\r\n\
                   SUMMARY:Standup\r\n\
                   END:VEVENT\r\n\
                   END:VCALENDAR";

/// A Google-Calendar-shaped invite: `multipart/mixed` wrapping a
/// `multipart/alternative` whose third alternative is an inline
/// `text/calendar; method=REQUEST` part, plus an `invite.ics`
/// attachment part carrying the very same bytes.
fn invite_eml() -> String {
    two_copy_eml(
        "text/calendar; method=REQUEST",
        "application/ics",
        "invite.ics",
        ICS,
    )
}

fn two_copy_eml(alt_type: &str, att_type: &str, att_name: &str, payload: &str) -> String {
    format!(
        "From: Organizer <o@x.test>\r\n\
         To: Bob <b@x.test>\r\n\
         Subject: Invitation: Standup\r\n\
         Date: Sat, 3 Jan 2026 00:00:00 +0000\r\n\
         Content-Type: multipart/mixed; boundary=\"OUT\"\r\n\
         \r\n\
         --OUT\r\n\
         Content-Type: multipart/alternative; boundary=\"IN\"\r\n\
         \r\n\
         --IN\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         You have been invited to Standup.\r\n\
         --IN\r\n\
         Content-Type: {alt_type}; charset=utf-8\r\n\
         Content-Transfer-Encoding: 7bit\r\n\
         \r\n\
         {payload}\r\n\
         --IN--\r\n\
         --OUT\r\n\
         Content-Type: {att_type}; name=\"{att_name}\"\r\n\
         Content-Disposition: attachment; filename=\"{att_name}\"\r\n\
         Content-Transfer-Encoding: 7bit\r\n\
         \r\n\
         {payload}\r\n\
         --OUT--\r\n"
    )
}

fn make_invite() -> ParsedEmail {
    make_two_copy(invite_eml(), "application/ics", "invite.ics", ICS)
}

fn make_two_copy(eml: String, att_type: &str, att_name: &str, payload: &str) -> ParsedEmail {
    let emails = vec![LoadedEmail {
        id: "E9".into(),
        account_id: "A1".into(),
        thread_id: "T9".into(),
        blob_id: "B-eml-9".into(),
        message_id: None,
        in_reply_to: None,
        references: None,
        received_at: Some("2026-01-03T00:00:00Z".into()),
        sent_at: None,
        size: Some(eml.len() as i64),
        subject: Some("Invitation: Standup".into()),
        from_json: Some(r#"[{"name":"Organizer","email":"o@x.test"}]"#.into()),
        to_json: None,
        cc_json: None,
        has_attachment: true,
    }];

    let mut joins = EmailJoins::default();
    joins.mailboxes.insert("E9".into(), vec!["M-inbox".into()]);
    joins.attachments.insert(
        "E9".into(),
        vec![LoadedAttachment {
            part_id: "3".into(),
            blob_id: blake3_hex(payload.as_bytes()),
            name: Some(att_name.into()),
            content_type: Some(att_type.into()),
            size: Some(payload.len() as i64),
            disposition: Some("attachment".into()),
            cid: None,
        }],
    );

    let mut bundle = BlobBundle::new();
    insert_eml(&mut bundle, "B-eml-9", eml.as_bytes());

    one_thread("T9", emails, joins, bundle)
}

/// A calendar invite carries one iCalendar payload that arrives twice —
/// as an inline `text/calendar; method=REQUEST` MIME part (no upstream
/// filename) and as an `invite.ics` attachment part. It is linked once,
/// from the "### Attachments" list: the inline copy used to be spliced
/// into the body as well, as a broken `![](…)` image.
#[test]
fn calendar_invite_is_linked_once() {
    let parsed = make_invite();
    let md = only_page(&render(&parsed, "gmail", OutlinkFormat::Gmail));
    let address = part_address("B-eml-9", ICS.as_bytes());
    assert_eq!(
        md.matches("/part/").count(),
        1,
        "linked exactly once, from the attachment list: {md}"
    );
    assert!(
        md.contains(&format!("[invite.ics]({address})")),
        "the one link is the attachment-list entry: {md}"
    );
    assert!(
        !md.contains("![]("),
        "a calendar part is not an image: {md}"
    );
}

/// The narrow half of the same rule: an inline part that is also a
/// listed attachment is skipped only when it is *not* an image. An
/// image keeps its inline preview — seeing the picture beats a second
/// link to it — so the rule for invites must NOT skip it.
#[test]
fn inline_image_that_is_also_an_attachment_keeps_its_preview() {
    const PNG: &str = "not-really-png-but-bytes-are-bytes";
    let eml = two_copy_eml("image/png", "image/png", "shot.png", PNG);
    let parsed = make_two_copy(eml.clone(), "image/png", "shot.png", PNG);
    let md = only_page(&render(&parsed, "fastmail", OutlinkFormat::Fastmail));
    let address = part_address("B-eml-9", PNG.as_bytes());
    assert!(
        md.contains(&format!("![]({address})")),
        "inline image preview survives: {md}"
    );
    assert!(
        md.contains(&format!("[shot.png]({address})")),
        "and it is still listed as an attachment: {md}"
    );
}

/// What a document says one of its images is: its hash, the step whose
/// store keeps it, and the key of the message it is a part of.
type CarriedImage<'a> = (&'a str, &'a str, Option<(&'a str, &'a str)>);

/// An email carries each image part once, inline and attached alike,
/// as a part of its stored `.eml`, under its own row; an invite's
/// iCalendar part is no image. Guards what `embed_images` reads of mail.
#[test]
fn an_email_carries_its_image_parts() {
    const PNG: &str = "not-really-png-but-bytes-are-bytes";
    let eml = two_copy_eml("image/png", "image/png", "shot.png", PNG);
    let docs = render(
        &make_two_copy(eml, "image/png", "shot.png", PNG),
        "fastmail",
        OutlinkFormat::Fastmail,
    );
    let [doc] = &docs[..] else {
        panic!("one document")
    };
    let carried: Vec<CarriedImage> = doc
        .images
        .iter()
        .map(|i| {
            (
                i.blake3.as_str(),
                i.blob_step.as_str(),
                i.part_of
                    .as_ref()
                    .map(|p| (p.edge.as_str(), p.message.as_str())),
            )
        })
        .collect();
    let png = blake3_hex(PNG.as_bytes());
    assert_eq!(
        carried,
        [(png.as_str(), STEP, Some(("email_blobs", "B-eml-9")))]
    );
    let row = &doc.images[0].row_uuid;
    assert_ne!(row, &doc.document_uuid, "the email's row, not the thread's");
    assert!(doc.rows.iter().any(|r| &r.uuid == row));

    let invite = render(&make_invite(), "gmail", OutlinkFormat::Gmail);
    assert!(invite[0].images.is_empty());
}

/// An email marked unread renders unread and opens the "New" line; one
/// marked read does not, and neither does one with no mark at all.
#[test]
fn an_email_marked_unread_renders_unread() {
    let mut parsed = make_loaded();
    parsed.docs[0].marks.remove("E1");
    parsed.docs[0]
        .marks
        .insert("E2".into(), ReadMark::Read(false));
    let md = only_page(&render(&parsed, "fastmail", OutlinkFormat::Fastmail));
    let wrappers: Vec<&str> = md
        .lines()
        .filter(|l| l.starts_with("<div id=\"m-"))
        .collect();
    assert_eq!(wrappers.len(), 2, "{md}");
    assert!(wrappers[0].ends_with("class=\"msg msg--email\">"), "{md}");
    assert!(
        wrappers[1].ends_with("class=\"msg msg--email unread first-unread\">"),
        "{md}"
    );
}

/// One email, `eml`, alone in thread `T5` of the Inbox, listing `atts`.
fn one_email(eml: &str, subject: &str, atts: Vec<LoadedAttachment>) -> ParsedEmail {
    let emails = vec![LoadedEmail {
        id: "E5".into(),
        account_id: "A1".into(),
        thread_id: "T5".into(),
        blob_id: "B-eml-5".into(),
        message_id: None,
        in_reply_to: None,
        references: None,
        received_at: Some("2026-01-05T00:00:00Z".into()),
        sent_at: None,
        size: Some(eml.len() as i64),
        subject: Some(subject.into()),
        from_json: None,
        to_json: None,
        cc_json: None,
        has_attachment: !atts.is_empty(),
    }];
    let mut joins = EmailJoins::default();
    joins.mailboxes.insert("E5".into(), vec!["M-inbox".into()]);
    joins.attachments.insert("E5".into(), atts);
    let mut bundle = BlobBundle::new();
    insert_eml(&mut bundle, "B-eml-5", eml.as_bytes());
    one_thread("T5", emails, joins, bundle)
}

fn rendered_page(parsed: &ParsedEmail) -> (String, Vec<RenderedDocument>) {
    let docs = render(parsed, "fastmail", OutlinkFormat::Fastmail);
    (only_page(&docs), docs)
}

const PATCH_EML: &str = "From: Geordi La Forge <geordi@enterprise.example>\r\n\
To: Data <data@enterprise.example>\r\n\
Subject: [PATCH] warp: check the field before the coil\r\n\
Date: Mon, 5 Jan 2026 00:00:00 +0000\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
The coil check ran first; swap them.\r\n\
\r\n\
--- a/warp.c\r\n\
+++ b/warp.c\r\n\
@@ -1,3 +1,4 @@\r\n\
 #include <stdio.h>\r\n\
+#include <warp/field.h>\r\n\
 if (a<b && c>d)\r\n\
\r\n\
Strip any <script> tags before sending.\r\n\
-- \r\n\
Geordi La Forge\r\n\
<address>Engineering, Deck 12</address>\r\n";

/// mail-parser lists a `text/plain`-only message's one part in its HTML
/// body list too (RFC 8621), and the render sent it through the HTML
/// converter: `#include <stdio.h>` lost its header, `a<b && c>d` became
/// `a**d`, `<address>` and `<script>` vanished, and the patch ran onto
/// one line.
#[test]
fn a_plain_text_email_renders_as_typed() {
    let (md, _) = rendered_page(&one_email(
        PATCH_EML,
        "[PATCH] warp: check the field before the coil",
        Vec::new(),
    ));
    for typed in [
        "#include &lt;stdio.h&gt;",
        "#include &lt;warp/field.h&gt;",
        "if (a&lt;b &amp;&amp; c&gt;d)",
        "Strip any &lt;script&gt; tags before sending.",
        "&lt;address&gt;Engineering, Deck 12&lt;/address&gt;",
    ] {
        assert!(md.contains(typed), "{typed:?} is missing: {md}");
    }
    let line_of = |needle: &str| md.lines().position(|l| l.contains(needle));
    let lines = [
        line_of("--- a/warp.c"),
        line_of("+++ b/warp.c"),
        line_of("stdio.h"),
        line_of("warp/field.h"),
        line_of("if (a"),
    ];
    assert!(lines.iter().all(Option::is_some), "{lines:?}: {md}");
    assert!(
        lines.windows(2).all(|w| w[0] < w[1]),
        "each line of the patch keeps its own line: {lines:?}: {md}"
    );
}

/// A `multipart/mixed` message with a plain part and then an HTML part
/// has both in each of RFC 8621's body lists; each reads as its own kind.
#[test]
fn a_mixed_email_reads_each_part_as_its_own_kind() {
    let eml = "From: Data <data@enterprise.example>\r\n\
Subject: Readings\r\n\
Date: Mon, 5 Jan 2026 00:00:00 +0000\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\
\r\n\
--b\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Field strength x<y && y>z.\r\n\
--b\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p><b>Bold</b> summary</p>\r\n\
--b--\r\n";
    let (md, _) = rendered_page(&one_email(eml, "Readings", Vec::new()));
    assert!(
        md.contains("Field strength x&lt;y &amp;&amp; y&gt;z."),
        "the plain part reads as typed: {md}"
    );
    assert!(
        md.contains("**Bold** summary"),
        "the HTML part is HTML: {md}"
    );
}

/// A `multipart/alternative` email still shows its HTML alternative.
#[test]
fn an_alternative_email_shows_its_html() {
    let eml = "From: Data <data@enterprise.example>\r\n\
Subject: Readings\r\n\
Date: Mon, 5 Jan 2026 00:00:00 +0000\r\n\
Content-Type: multipart/alternative; boundary=\"b\"\r\n\
\r\n\
--b\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
plain alternative\r\n\
--b\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p><b>html alternative</b></p>\r\n\
--b--\r\n";
    let (md, _) = rendered_page(&one_email(eml, "Readings", Vec::new()));
    assert!(md.contains("**html alternative**"), "{md}");
    assert!(!md.contains("plain alternative"), "{md}");
}

/// A right-to-left override in a subject showed `evil.exe` as
/// `exe.live`. Bidi overrides, embeddings and isolates are taken out of
/// the subject, the names and an attachment's filename; the marks
/// (U+200E, U+200F, U+061C), which reorder nothing, stay.
#[test]
fn bidi_controls_are_dropped_from_subjects_names_and_filenames() {
    let eml = "From: Q \u{202E}Continuum <q@continuum.example>\r\n\
To: \u{2067}Worf\u{2069} <worf@enterprise.example>, Deanna\u{200F} <troi@enterprise.example>\r\n\
Subject: Orders \u{202E}exe.live\r\n\
Date: Mon, 5 Jan 2026 00:00:00 +0000\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
See attached.\r\n";
    let att = LoadedAttachment {
        part_id: "2".into(),
        blob_id: blake3_hex(PDF),
        name: Some("orders\u{202E}fdp.exe".into()),
        content_type: Some("application/pdf".into()),
        size: Some(PDF.len() as i64),
        disposition: Some("attachment".into()),
        cid: None,
    };
    let (md, docs) = rendered_page(&one_email(eml, "Orders \u{202E}exe.live", vec![att]));
    let rows = serde_json::to_string(&docs[0].rows).unwrap();
    for (what, text) in [("page", &md), ("rows", &rows)] {
        assert!(
            !text.contains(['\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}'])
                && !text.contains(['\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}']),
            "a bidi control is left in the {what}: {text:?}"
        );
    }
    for shown in ["Orders exe.live", "Q Continuum", "Worf", "ordersfdp.exe"] {
        assert!(md.contains(shown), "{shown:?} is missing: {md}");
    }
    assert!(md.contains("Deanna\u{200F}"), "a mark stays: {md}");
}
