use super::*;

fn item(author: &str, created_at: &str, text: &str) -> Piece {
    Piece {
        uuid: Some(format!("m-{author}")),
        words: text.into(),
        author: Some(author.into()).filter(|a: &String| !a.is_empty()),
        created_at: Some(created_at.into()).filter(|t: &String| !t.is_empty()),
        ..Piece::default()
    }
}

fn addressed(people: &[(&str, &str, Option<&str>)]) -> Vec<Addressed> {
    people
        .iter()
        .map(|(role, name, handle)| Addressed {
            role: role.to_string(),
            name: name.to_string(),
            handle: handle.map(String::from),
        })
        .collect()
}

/// Every kind of piece the drawing tells apart, in made-up TNG data.
fn golden() -> Vec<Piece> {
    let mut email = item(
        "Will Riker",
        "2026-03-03T14:05:00-08:00",
        "Captain, the away team is ready.",
    );
    email.author_handle = Some("email:riker@enterprise.starfleet".into());
    email.addressed = addressed(&[
        ("cc", "Deanna Troi", None),
        (
            "to",
            "Jean-Luc Picard",
            Some("email:picard@enterprise.starfleet"),
        ),
        ("bcc", "Worf", None),
        ("to", "Data", Some("tel:+17015550101")),
        ("to", "", Some("email:laforge@enterprise.starfleet")),
    ]);
    email.labels = vec!["Away missions".into(), " ".into(), "Inbox".into()];
    let mut slack = item(
        "Data",
        "2026-03-03T22:05:00Z",
        "@Jean-Luc Picard, acknowledged.",
    );
    slack.author_handle = Some("slack:T_NCC1701D/U_DATA".into());
    vec![
        email,
        slack,
        item("", "2026-03-04T09:00:00+01:00", "Ensign Crusher joined."),
        item("", "", "A note with no author and no time."),
        Piece {
            uuid: None,
            words: "Page 2: the warp core schematic\n".into(),
            framed: true,
            ..Piece::default()
        },
        item("Geordi La Forge", "2026-03-05T08:00:00-05:00", "   "),
        item("Wesley Crusher", "stardate 47457.1", "Sir?"),
        sender_named_with_address(),
        item(
            "Worf",
            "2026-03-06T08:00:00-08:00",
            "Tool use: phaser_check\n\n<armed> | ready &amp; *able*\n\n\
             thread '<unnamed>' panicked; a Vec<String> of <T>",
        ),
    ]
}

/// An email's sender as the email render names them: as `From:` reads,
/// address and all.
fn sender_named_with_address() -> Piece {
    let mut p = item(
        "Beverly Crusher <Crusher@Enterprise.starfleet>",
        "2026-03-06T07:30:00-08:00",
        "Sickbay is ready.",
    );
    p.author_handle = Some("email:crusher@enterprise.starfleet".into());
    p
}

/// A sender whose name already carries their address was drawn with it
/// twice, `Beverly Crusher <crusher@…> <crusher@…>`, in every chunk of
/// their mail.
#[test]
fn a_name_that_carries_its_address_names_it_once() {
    let drawn = draw(&[sender_named_with_address()], &Facts::default());
    assert_eq!(
        drawn[0].lead.as_deref(),
        Some("Beverly Crusher <Crusher@Enterprise.starfleet> — Fri 6 Mar 2026 07:30")
    );
}

/// A page as its reader hands it over: each piece whole, and the facts
/// its front matter holds.
fn golden_page() -> (Vec<Piece>, Facts) {
    let text = "Senior staff\n\n\
                When | Tue Mar 3rd, 2026 at 09:00\n\
                Organizer | Will Riker <riker@enterprise.test>\n\n\
                Room: Observation\u{a0}lounge\n";
    let page = vec![
        Piece {
            uuid: None,
            words: text.into(),
            framed: true,
            ..Piece::default()
        },
        Piece {
            uuid: Some("m-2".into()),
            words: "---\nnot: front matter\n---\nPage 2 <draft>\n".into(),
            framed: true,
            ..Piece::default()
        },
    ];
    let facts = Facts {
        source_name: "Calendar".into(),
        front: [
            ("document_uuid", "00000000-0000-8000-8000-000000000001"),
            ("provider", "calendar"),
            ("kind", "Recurring Event"),
            ("calendar", "Bridge"),
            ("title", "Senior staff"),
            ("external_id", "c_1701@group.calendar.test#a1"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect(),
        places: vec![Place {
            path: vec!["Bridge".into()],
            kind: "Calendar".into(),
        }],
    };
    (page, facts)
}

fn drawn_golden() -> String {
    let (page, facts) = golden_page();
    draw(&golden(), &Facts::default())
        .iter()
        .chain(draw(&page, &facts).iter())
        .map(|s| format!("[{:?} lead={:?}]\n{}", s.uuid, s.lead, s.text))
        .collect()
}

/// A chunk cut from inside a message reads back from a whole word, with the
/// marks in it left out and nothing of the envelope, whose bytes its own
/// are counted after.
#[test]
fn a_passage_is_its_chunks_words_alone() {
    let mut said = item("Worf", "", "Set **phasers** to naïve stun");
    said.marks = [4..6, 13..15]
        .map(|at| Mark {
            at,
            reads: String::new(),
        })
        .into();
    let pieces = [said, item("Data", "", "Aye.")];
    let drawn = draw(&pieces, &Facts::default());
    let node = format!("{}{}", drawn[0].text, drawn[1].text);
    let of = |from: &str, to: &str| {
        let chunk = Chunk {
            start: node.find(from).unwrap(),
            end: node.find(to).unwrap() + to.len(),
            first_section: 0,
            last_section: 1,
        };
        passage(&pieces, &drawn, &chunk)
    };
    assert_eq!(of("Worf", "Aye."), "Set phasers to naïve stun\n\nAye.");
    assert_eq!(of("asers", "stun"), " to naïve stun");
    assert_eq!(of("naïve", "naïve"), "naïve");
    assert_eq!(of("Worf", "Worf"), "", "the envelope alone");
}

/// Someone the source names by handle alone is no word in the index, and
/// their name where the passage is read.
#[test]
fn a_passage_names_who_the_index_does_not() {
    let mut said = item("", "", "Hail @ and @ now");
    said.marks = [(6, "Worf"), (12, "Data")]
        .map(|(at, who)| Mark {
            at: at..at,
            reads: who.into(),
        })
        .into();
    let drawn = draw(std::slice::from_ref(&said), &Facts::default());
    let at = drawn[0].text.find("Hail").unwrap();
    let of = |from: usize, to: usize| {
        let chunk = Chunk {
            start: at + from,
            end: at + to,
            first_section: 0,
            last_section: 0,
        };
        passage(std::slice::from_ref(&said), &drawn, &chunk)
    };
    assert_eq!(of(0, 16), "Hail @Worf and @Data now");
    assert_eq!(
        of(7, 16),
        "and @Data now",
        "one before the passage is not in it"
    );
}

/// A page is drawn after a line of the facts worth searching for, each
/// piece whole, its words as they come: `<draft>` is text.
#[test]
fn a_page_opens_with_its_facts_and_reads_as_its_words() {
    let (page, facts) = golden_page();
    let drawn = draw(&page, &facts);
    assert_eq!(
        drawn[0].text,
        "Source: Calendar\nIn: Bridge (Calendar)\nKind: Recurring Event\n\n\
         Senior staff\n\n\
         When | Tue Mar 3rd, 2026 at 09:00\n\
         Organizer | Will Riker <riker@enterprise.test>\n\n\
         Room: Observation\u{a0}lounge\n"
    );
    assert_eq!(drawn[0].lead, None);
    assert_eq!(
        drawn[1].text, "---\nnot: front matter\n---\nPage 2 <draft>\n",
        "a piece is drawn whole: nothing in its text is front matter"
    );
}

/// A page whose first piece has no words: the facts line stood as a chunk
/// of its own, apart from every word it describes.
#[test]
fn the_facts_open_the_first_piece_with_words() {
    let (_, facts) = golden_page();
    let page = [
        Piece {
            words: String::new(),
            framed: true,
            ..Piece::default()
        },
        Piece {
            words: "# Senior staff\n".into(),
            framed: true,
            ..Piece::default()
        },
    ];
    let drawn = draw(&page, &facts);
    assert_eq!(drawn[0].text, "");
    assert!(
        drawn[1].text.starts_with("Source: Calendar\n"),
        "{}",
        drawn[1].text
    );
}

/// A page's head is its facts line, which every chunk repeats; a
/// conversation has none, since its chunks repeat their item's envelope.
#[test]
fn a_page_has_a_head_and_a_conversation_does_not() {
    let (page, facts) = golden_page();
    let drawn = head(&page, &facts).unwrap();
    assert_eq!(
        drawn.line,
        "Source: Calendar\nIn: Bridge (Calendar)\nKind: Recurring Event"
    );
    assert!(draw(&page, &facts)[0].text.starts_with(&drawn.line));
    assert_eq!(head(&golden(), &facts), None);
}

/// The source is named as its renderer labels it, else by the product's
/// name; a fact with no value, and one not worth reading, says nothing.
/// Names were spelled two ways (`Notion`, `github`).
#[test]
fn the_facts_line_names_the_source_and_the_facts_worth_reading() {
    let facts = |name: &str, front: &[(&str, &str)]| Facts {
        source_name: name.into(),
        front: front
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        places: Vec::new(),
    };
    assert_eq!(
        facts_line(&facts(
            "GitHub",
            &[
                ("head_sha", "68ed9dc7"),
                ("repo", "ncc-1701/engineering"),
                ("pr_number", "1701"),
                ("state", "merged"),
                ("author", "laforge"),
                ("head_ref", "warp-core"),
                ("base_ref", "main"),
            ]
        )),
        "Source: GitHub\nRepository: ncc-1701/engineering\nPull request: 1701\n\
         State: merged\nAuthor: laforge\nBranch: warp-core\nInto: main"
    );
    assert_eq!(
        facts_line(&facts(
            "Google Drive",
            &[("source_label", "Google Drive"), ("kind", " ")]
        )),
        "Source: Google Drive"
    );
    assert_eq!(
        facts_line(&facts(
            "PDF",
            &[("source_path", "logs/2369/warp_core.pdf"), ("blake3", "ab")]
        )),
        "Source: PDF\nPath: logs/2369/warp_core.pdf",
        "a file's path names the folders it sits in"
    );
    assert_eq!(facts_line(&facts("", &[])), "");
}

/// Where a page sits is one line a place, spelled one way for every
/// source: where it is, then each place it is filed under; a place with
/// no name draws nothing.
#[test]
fn the_facts_line_says_where_the_page_sits() {
    let place = |path: &[&str], kind: &str| Place {
        path: path.iter().map(|n| n.to_string()).collect(),
        kind: kind.into(),
    };
    let facts = Facts {
        source_name: "Google Drive".into(),
        front: vec![("kind".into(), "Google Doc".into())],
        places: vec![
            place(
                &["Enterprise-D Engineering", "Engineering", "Warp core"],
                "Folder",
            ),
            place(&["Ready room"], "Folder"),
            place(&[" ", ""], "Folder"),
            place(&["Bridge"], ""),
            place(&["USS Enterprise", "People"], "People"),
        ],
    };
    assert_eq!(
        facts_line(&facts),
        "Source: Google Drive\n\
         In: Enterprise-D Engineering › Engineering › Warp core (Folder)\n\
         In: Ready room (Folder)\n\
         In: Bridge\n\
         In: USS Enterprise › People\n\
         Kind: Google Doc"
    );
}

/// Each version and the blake3 of what it draws for [`golden`], oldest
/// first. A change to the drawing appends a line and raises
/// [`INDEX_TEXT_VERSION`]; it never edits a line already here.
const DRAWN: &[(u32, &str)] = &[
    (
        1,
        "2665328eae4a1fe16371f2e1480dfe4dd4463943a6e6a85952ae5c87660bef11",
    ),
    (
        2,
        "7c415e9eda1ec5a5ff596af6f57a312172c6d5fd5b3c2f6c780ac885d9faeb3c",
    ),
    // The same text, chunked at each item.
    (
        3,
        "7c415e9eda1ec5a5ff596af6f57a312172c6d5fd5b3c2f6c780ac885d9faeb3c",
    ),
    // A name that already carries its address is not given it twice.
    (
        4,
        "4f89acbbbfb514fefb9b523fbe5eb6e55db339e747b6560d6ee0151aa62f1d31",
    ),
    // A page opens with its facts; a page and a message are drawn as their
    // words.
    (
        5,
        "71ddcdd5d3bfc7fc0315a4aec050de3f61f9975240c2d18b20b808c64402e804",
    ),
    // Only HTML's own elements are tags; any other `<word>` is text.
    (
        6,
        "18d549e12746d78b7d2d99071a7de0b3416475eb593930abe37e5fbf66fc4537",
    ),
    // The same text, chunked by the model's tokens.
    (
        7,
        "18d549e12746d78b7d2d99071a7de0b3416475eb593930abe37e5fbf66fc4537",
    ),
    // A page names its source by the product (`GitHub`), a file by its
    // path; a link's text may
    // span lines.
    (
        8,
        "9b930274f1097c64ce76c998d4199271038d8fef32fbdfb9d8267a86faa5b7fa",
    ),
    // A page's facts name where it sits, read off the tree, and no
    // longer its calendar or its contact group as two renderers wrote them.
    (
        9,
        "c6c9bd402a6def5d58042d6d879f42b6231ec2c0b768cb30ecef8c6fd198495c",
    ),
    // A piece comes as plain words, so the golden's are words too.
    (
        10,
        "24cac9bbd66ea2018cdbbeaf63f10344faf751a1cfbddcb83beff0f8f9c45593",
    ),
    // The same drawing, of a piece that comes with its structure marked.
    (
        11,
        "24cac9bbd66ea2018cdbbeaf63f10344faf751a1cfbddcb83beff0f8f9c45593",
    ),
    // The same drawing, filed under a key that moves with the front
    // matter: what was filed before may hold facts that have since changed.
    (
        12,
        "24cac9bbd66ea2018cdbbeaf63f10344faf751a1cfbddcb83beff0f8f9c45593",
    ),
    // The same drawing, each section indexed with its context beside it.
    (
        13,
        "24cac9bbd66ea2018cdbbeaf63f10344faf751a1cfbddcb83beff0f8f9c45593",
    ),
    // The same drawing, its symbols left out of the keyword index.
    (
        14,
        "24cac9bbd66ea2018cdbbeaf63f10344faf751a1cfbddcb83beff0f8f9c45593",
    ),
];

/// The guard on [`INDEX_TEXT_VERSION`]: a drawing that changes while the
/// version stays would leave every document drawn the old way, and its
/// chunks embedded from text the index no longer draws.
#[test]
fn the_golden_draw_is_this_versions() {
    let out = drawn_golden();
    let hash = blake3::hash(out.as_bytes()).to_hex().to_string();
    let (last, pinned) = DRAWN.last().expect("a version");
    assert!(
        DRAWN.windows(2).all(|w| w[0].0 < w[1].0),
        "versions only go up"
    );
    assert_eq!(
        *last, INDEX_TEXT_VERSION,
        "the newest line is this version's"
    );
    assert_eq!(
        hash,
        *pinned,
        "the index text changed. Raise INDEX_TEXT_VERSION and add a line \
         ({}, \"{hash}\") to DRAWN; do not edit the old one. It now draws:\n{out}",
        INDEX_TEXT_VERSION + 1
    );
}

/// An item is its envelope, its labels, then its body. A person is named
/// with the address one would type for them, an email or a phone number,
/// so a pasted address finds the item by its words; a handle nobody types
/// (a Slack id) is left out.
#[test]
fn an_item_is_its_envelope_its_labels_then_its_body() {
    let drawn = draw(&golden(), &Facts::default());
    let lead = "Will Riker <riker@enterprise.starfleet> to Jean-Luc Picard \
                <picard@enterprise.starfleet>, Data <+17015550101>, \
                laforge@enterprise.starfleet; cc Deanna Troi; bcc Worf — Tue 3 Mar 2026 14:05";
    assert_eq!(drawn[0].lead.as_deref(), Some(lead));
    assert_eq!(
        drawn[0].text,
        format!("{lead}\n\nLabels: Away missions, Inbox\n\nCaptain, the away team is ready.\n\n")
    );
    assert_eq!(
        drawn[1].lead.as_deref(),
        Some("Data — Tue 3 Mar 2026 22:05")
    );
    assert_eq!(
        drawn[1].text,
        "Data — Tue 3 Mar 2026 22:05\n\n@Jean-Luc Picard, acknowledged.\n\n"
    );
}

/// A date is drawn on the clock its source wrote, never the machine's:
/// one instant written at two offsets draws two times, and nothing here
/// reads a clock or a zone.
#[test]
fn a_date_keeps_the_offset_it_was_written_in() {
    assert_eq!(when("2026-03-03T14:05:00-08:00"), "Tue 3 Mar 2026 14:05");
    assert_eq!(when("2026-03-03T23:05:00+01:00"), "Tue 3 Mar 2026 23:05");
    assert_eq!(when("2026-03-03T22:05:00Z"), "Tue 3 Mar 2026 22:05");
    assert_eq!(when("stardate 47457.1"), "stardate 47457.1");
}

#[test]
fn a_framed_piece_is_drawn_whole_and_an_empty_item_as_its_envelope() {
    let drawn = draw(&golden(), &Facts::default());
    assert_eq!(drawn[4].text, "Page 2: the warp core schematic\n");
    assert_eq!(drawn[4].lead, None);
    assert_eq!(drawn[5].text, "Geordi La Forge — Thu 5 Mar 2026 08:00\n\n");
    assert_eq!(drawn[3].lead, None);
    assert_eq!(drawn[3].text, "A note with no author and no time.\n\n");
    assert_eq!(draw(&[item("", "", "")], &Facts::default())[0].text, "");
}

/// The golden pieces as the index takes them: one conversation and one
/// page, each with its title, head and sections as `index_docs` draws them.
fn golden_docs() -> Vec<crate::IndexDoc> {
    let (page, facts) = golden_page();
    let conversation_facts = Facts {
        source_name: "Slack".into(),
        places: vec![Place {
            path: vec!["Enterprise-D".into(), "Away missions".into()],
            kind: "Channel".into(),
        }],
        ..Facts::default()
    };
    [
        (
            "d-away",
            Some("Away team".to_string()),
            golden(),
            conversation_facts,
        ),
        ("d-staff", None, page, facts),
    ]
    .into_iter()
    .map(|(uuid, name, pieces, facts)| {
        let title = title(name, &facts);
        crate::IndexDoc {
            source_id: "tng".into(),
            document_uuid: uuid.into(),
            key: crate::IndexKey::drawn_now("h"),
            context: context(&title, &facts),
            title,
            head: head(&pieces, &facts),
            sections: draw(&pieces, &facts),
        }
    })
    .collect()
}

/// What feeds the embeddings: each drawn section, and each chunk's hash,
/// which the inference cache files a vector under.
fn embedded(docs: &[crate::IndexDoc]) -> (String, String) {
    let mut sections = blake3::Hasher::new();
    let mut chunks = blake3::Hasher::new();
    for doc in docs {
        for s in &doc.sections {
            sections.update(
                format!(
                    "{:?}\x1e{:?}\x1e{:?}\x1e{}\x1f",
                    s.uuid, s.lead, s.parts, s.text
                )
                .as_bytes(),
            );
        }
        for p in doc.prompted(&crate::chunk::four_bytes_a_token).unwrap() {
            chunks.update(p.hash.as_bytes());
            chunks.update(b"\x1f");
        }
    }
    (
        sections.finalize().to_hex().to_string(),
        chunks.finalize().to_hex().to_string(),
    )
}

/// Indexing a section's context beside it moved no drawn section and no
/// chunk's hash, so no vector was made again: these are the hashes the
/// golden documents had before the context was indexed.
#[test]
fn the_context_moves_no_chunk() {
    let docs = golden_docs();
    assert!(docs.iter().all(|d| !d.context.is_empty()));
    let (sections, chunks) = embedded(&docs);
    assert_eq!(
        sections,
        "ec3604d5cb888b1ee552361e44c77075bf566096403b919920105eb57a9f6238"
    );
    assert_eq!(
        chunks,
        "2c3939bbef2fa99f977b5bb7db78c5f0f54cc637cd446acf0bbb49f8bc2e6c7e"
    );
}

/// A document's context is its title, then the names above it, top down:
/// where it sits, then each place it is filed under. No kind and no `In:`.
#[test]
fn a_documents_context_is_its_title_and_the_names_above_it() {
    let facts = Facts {
        places: vec![
            Place {
                path: vec!["Enterprise-D".into(), " ".into(), "Engineering".into()],
                kind: "Folder".into(),
            },
            Place {
                path: vec!["Away missions".into()],
                kind: "Label".into(),
            },
        ],
        ..Facts::default()
    };
    assert_eq!(
        context("Warp core tuning", &facts),
        "Warp core tuning\nEnterprise-D\nEngineering\nAway missions"
    );
    assert_eq!(context("", &Facts::default()), "");
    let [away, staff] = golden_docs().try_into().unwrap();
    assert_eq!(away.context, "Away team\nEnterprise-D\nAway missions");
    assert_eq!(staff.context, "Senior staff\nBridge");
}
