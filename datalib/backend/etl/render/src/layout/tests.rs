use super::*;
use crate::blocks::markdown;
use crate::blocks::Block;
use crate::order_key::OrderKey;
use crate::section::Kept;

/// A chat message by `author` at `minute` past ten, with `facts`.
fn said(uuid: &str, author: &str, minute: u32, facts: ChatFacts) -> Section {
    let item = Item {
        author: Some(author.into()),
        author_handle: Some(format!("email:{}@enterprise.test", author.to_lowercase())),
        at: Some(format!("2364-03-01T10:{minute:02}:00+00:00")),
        ..Item::new(
            ItemForm::Chat,
            vec![Block::Plain(format!("{author} at {minute}."))],
        )
    };
    Section::item(uuid, "msg msg--chat".into(), item).in_chat(ChatFacts {
        author_named: true,
        ..facts
    })
}

fn heading() -> Heading {
    Heading {
        text: "Bridge".into(),
        document_uuid: "doc".into(),
        source_url: None,
    }
}

fn chat(sections: &[Section]) -> Vec<Node> {
    lay_out("doc", Some(&heading()), sections).unwrap()
}

/// The nodes as lines: a boxed piece as its uuid and class, any other as
/// its first line, a fold as `<class: summary>` and `</>` around its
/// pieces.
fn shape(nodes: &[Node]) -> Vec<String> {
    let mut out = Vec::new();
    for n in nodes {
        match n {
            Node::Fold {
                fold,
                summary,
                pieces,
            } => {
                out.push(format!("<{fold}: {summary}>"));
                out.extend(shape(pieces));
                out.push("</>".into());
            }
            Node::Piece {
                uuid: Some(uuid),
                class: Some(class),
                ..
            } => out.push(format!("{uuid} [{class}]")),
            Node::Piece { md, .. } => out.push(md.lines().next().unwrap_or_default().to_string()),
        }
    }
    out
}

/// What the piece of `uuid` says, wherever it is in `nodes`.
fn said_by<'a>(nodes: &'a [Node], uuid: &str) -> Option<&'a str> {
    nodes.iter().find_map(|n| match n {
        Node::Piece { uuid: u, md, .. } if u.as_deref() == Some(uuid) => Some(md.as_str()),
        Node::Piece { .. } => None,
        Node::Fold { pieces, .. } => said_by(pieces, uuid),
    })
}

/// The outline `sections` are kept as.
fn outline(chat: bool, sections: &[Section]) -> Outline {
    let keys = crate::section::order_keys("doc", sections).unwrap();
    let kept = crate::section::stored("doc", sections, &keys);
    let folds = folds_at(&crate::section::folds("doc", sections, &keys));
    let pieces: Vec<Placed> = kept
        .iter()
        .map(|row| Placed::of(row, &folds, &ReadThrough::default()))
        .collect();
    Outline::new(chat, &pieces)
}

/// The key of the piece at position `i`.
fn k(i: usize) -> String {
    OrderKey::position(i).into_string()
}

/// The position a piece kept at its position is at.
fn pos(key: &str) -> i64 {
    (u64::from_str_radix(&key[1..17], 16).unwrap() ^ (1 << 63)) as i64
}

fn at(key: Option<impl AsRef<str>>) -> Option<i64> {
    key.map(|k| pos(k.as_ref()))
}

/// A page's places, by the first and last place of each node on it.
fn spans(page: &Page) -> Vec<(i64, i64)> {
    page.nodes
        .iter()
        .map(|n| (pos(n.first().unwrap()), pos(n.last().unwrap())))
        .collect()
}

/// A chat is drawn from its messages alone: its heading, a run of tool
/// steps folded, a message straight after its author's within five
/// minutes drawn under their header, and the first unread marked and
/// drawn with its own.
#[test]
fn a_chat_is_laid_out_from_its_messages() {
    let tool = ChatFacts {
        aside: true,
        ..ChatFacts::default()
    };
    let unread = ChatFacts {
        unread: true,
        ..ChatFacts::default()
    };
    let nodes = chat(&[
        said("a", "Riker", 0, ChatFacts::default()),
        said("b", "Riker", 1, ChatFacts::default()),
        said("t1", "Data", 2, tool.clone()),
        said("t2", "Data", 2, tool),
        said("c", "Riker", 3, ChatFacts::default()),
        said("d", "Riker", 4, unread.clone()),
        said("e", "Riker", 5, unread),
        said("f", "Riker", 20, ChatFacts::default()),
    ]);
    assert_eq!(
        shape(&nodes),
        [
            "<h1 class=\"page-title\" data-page-title-uuid=\"doc\">Bridge</h1>",
            "a [msg msg--chat]",
            "b [msg msg--chat msg--cont]",
            "<tool-group: 🛠 2 tool steps>",
            "t1 [msg msg--chat]",
            "t2 [msg msg--chat]",
            "</>",
            "c [msg msg--chat]",
            "d [msg msg--chat unread first-unread]",
            "e [msg msg--chat msg--cont unread]",
            "f [msg msg--chat]",
        ]
    );
    let b = said_by(&nodes, "b").unwrap();
    assert!(b.contains("class=\"msg-cont\""), "{b}");
    let d = said_by(&nodes, "d").unwrap();
    assert!(d.contains("## "), "{d}");
}

/// A message is unread past the mark of what it is read with, its thread or
/// the channel, and a message that names neither is not.
#[test]
fn what_comes_after_the_mark_is_unread() {
    let with = |with| ChatFacts {
        read_with: with,
        ..ChatFacts::default()
    };
    let read = ReadThrough {
        document: Some(k(2)),
        place: Some(k(0)),
    };
    let unread = |i: usize, facts: ChatFacts| {
        let key = OrderKey::position(i).text("m");
        let row = said("a", "Riker", 0, facts).stored_at("doc", key.as_str());
        Placed::of(&row, &HashMap::new(), &read).unread
    };
    let (thread, channel) = (Some(ReadWith::Document), Some(ReadWith::Place));
    assert!(!unread(2, with(thread)), "the last one read");
    assert!(unread(3, with(thread)));
    assert!(!unread(0, with(channel)));
    assert!(unread(1, with(channel)));
    assert!(!unread(9, with(None)));
}

/// A run on a version of the conversation the account left is folded,
/// nested as the versions nest, and the message after it starts a run.
#[test]
fn a_version_left_is_folded() {
    let on = |branch: &[&str]| ChatFacts {
        branch: branch.iter().map(|b| b.to_string()).collect(),
        ..ChatFacts::default()
    };
    let nodes = chat(&[
        said("a", "Riker", 0, on(&[])),
        said("b", "Riker", 1, on(&["b"])),
        said("c", "Riker", 1, on(&["b", "c"])),
        said("d", "Riker", 2, on(&["b"])),
        said("e", "Riker", 2, on(&[])),
    ]);
    assert_eq!(
        shape(&nodes)[1..],
        [
            "a [msg msg--chat]",
            "<branch: ✎ Another version · 3 messages>",
            "b [msg msg--chat]",
            "<branch: ✎ Another version · 1 message>",
            "c [msg msg--chat]",
            "</>",
            "d [msg msg--chat]",
            "</>",
            "e [msg msg--chat]",
        ]
    );
}

/// A chat with no messages is its heading and a line saying so.
#[test]
fn an_empty_chat_says_so() {
    let nodes = chat(&[]);
    let [Node::Piece { md, .. }] = &nodes[..] else {
        panic!("{nodes:?}")
    };
    assert!(md.ends_with("_(no messages)_\n"), "{md}");
}

/// With no handle, one name continues a run only where it names who
/// wrote it: two stand-ins with one name ("Unknown") may be two people.
#[test]
fn only_a_name_continues_a_run_without_a_handle() {
    let unhandled = |uuid: &str, named: bool| {
        let Section { kept, .. } = said(uuid, "Unknown", 0, ChatFacts::default());
        let Kept::Item(mut item) = kept else {
            unreachable!()
        };
        item.author_handle = None;
        Section::item(uuid, "msg msg--chat".into(), *item).in_chat(ChatFacts {
            author_named: named,
            ..ChatFacts::default()
        })
    };
    assert_eq!(
        shape(&chat(&[unhandled("a", false), unhandled("b", false)]))[1..],
        ["a [msg msg--chat]", "b [msg msg--chat]"]
    );
    assert_eq!(
        shape(&chat(&[unhandled("a", true), unhandled("b", true)]))[1..],
        ["a [msg msg--chat]", "b [msg msg--chat msg--cont]"]
    );
}

/// A chat's heading goes with the page that starts it, and a fold is one
/// node.
#[test]
fn a_fold_is_one_node_and_the_heading_starts_the_chat() {
    let tool = ChatFacts {
        aside: true,
        ..ChatFacts::default()
    };
    let outline = outline(
        true,
        &[
            said("a", "Riker", 0, ChatFacts::default()),
            said("t1", "Data", 1, tool.clone()),
            said("t2", "Data", 1, tool),
            said("b", "Riker", 2, ChatFacts::default()),
        ],
    );
    let first = outline.page(&Ask::Start, 2).unwrap();
    assert_eq!(spans(&first), [(0, 0), (1, 2)]);
    assert!(first.heading);
    let rest = outline
        .page(&Ask::After(first.after.clone().unwrap()), 2)
        .unwrap();
    assert_eq!(spans(&rest), [(3, 3)]);
    assert!(!rest.heading);
    assert_eq!(rest.reads().map(|(a, b)| (pos(a), pos(b))), Some((3, 3)));
}

/// A message drawn under its author's header reads the piece before it,
/// so a page that starts with it reads one piece more.
#[test]
fn a_continued_message_reads_the_one_before() {
    let outline = outline(
        true,
        &[
            said("a", "Riker", 0, ChatFacts::default()),
            said("b", "Riker", 1, ChatFacts::default()),
        ],
    );
    assert_eq!(
        outline
            .page(&Ask::After(k(1)), 1)
            .unwrap()
            .reads()
            .map(|(a, b)| (pos(a), pos(b))),
        Some((0, 1))
    );
}

/// `sections` in a fold of `class`.
fn folded(class: &str, summary: &str, mut sections: Vec<Section>) -> Vec<Section> {
    crate::section::fold(class, summary, &mut sections);
    sections
}

/// A page's folds come back as nodes around the pieces in them, a piece as
/// what it says with the class of its box; drawn, the nodes are the
/// document as rendered, byte for byte. Two folds beside each other stay
/// two.
#[test]
fn a_pages_folds_are_nodes_around_their_pieces() {
    let boxed = |uuid: &str, md: &str| Section::in_box(uuid, "msg".into(), markdown(md));
    let sections = [
        vec![Section::says(Some("d"), markdown("# Bridge\n\n"))],
        folded(
            "comment-thread",
            "💬 2 comments",
            vec![boxed("a", "Engage.\n"), boxed("b", "Aye.\n")],
        ),
        folded("comment-thread", "💬 1 comment", vec![boxed("c", "ls\n")]),
        vec![boxed("e", "Make it so.\n")],
    ]
    .concat();
    let nodes = lay_out("doc", None, &sections).unwrap();
    let box_of = |uuid: &str, md: &str| Node::Piece {
        uuid: Some(uuid.into()),
        class: Some("msg".into()),
        md: md.into(),
    };
    let fold_of = |summary: &str, pieces: Vec<Node>| Node::Fold {
        fold: "comment-thread".into(),
        summary: summary.into(),
        pieces,
    };
    assert_eq!(
        nodes,
        vec![
            Node::Piece {
                uuid: Some("d".into()),
                class: None,
                md: "# Bridge\n\n".into(),
            },
            fold_of(
                "💬 2 comments",
                vec![box_of("a", "Engage.\n\n"), box_of("b", "Aye.\n\n")]
            ),
            fold_of("💬 1 comment", vec![box_of("c", "ls\n\n")]),
            box_of("e", "Make it so.\n\n"),
        ]
    );
    assert_eq!(joined(&nodes), crate::section::join(&sections));
}

/// A piece in the fold before it, where nothing opened one, is in none.
#[test]
fn a_page_whose_folds_first_piece_is_gone_still_reads() {
    let boxed = |uuid: &str| Section::in_box(uuid, "msg".into(), markdown("Noted.\n"));
    let sections = folded(
        "comment-thread",
        "💬 2 comments",
        vec![boxed("a"), boxed("b")],
    );
    let nodes = lay_out("doc", None, &sections[1..]).unwrap();
    assert_eq!(shape(&nodes), ["b [msg]"]);
}

/// A piece that opens with a dash rule is what it says: nothing is cut
/// from a document's first piece (#992 cut too much when something was).
#[test]
fn a_dash_rule_opening_the_document_is_kept() {
    let rule = "---\nnot: front\n---\nbody\n";
    let nodes = lay_out("doc", None, &[Section::says(None, markdown(rule))]).unwrap();
    assert_eq!(
        nodes,
        [Node::Piece {
            uuid: None,
            class: None,
            md: format!("{rule}\n")
        }]
    );
}

/// A page of ten pieces, one node each.
fn ten() -> Outline {
    let pieces: Vec<Placed> = (0..10)
        .map(|i| Placed {
            order_key: k(i),
            chat: ChatFacts::default(),
            fold: None,
            unread: false,
        })
        .collect();
    Outline::new(false, &pieces)
}

/// Paging from the start, then on and back by the cursors each page
/// gives, visits every node once, and a document no longer than a page
/// comes whole, with no cursor either side.
#[test]
fn pages_walk_the_document_both_ways() {
    let ten = ten();
    let first = ten.page(&Ask::Start, 4).unwrap();
    assert_eq!(
        (
            spans(&first),
            at(first.before.as_ref()),
            at(first.after.as_ref())
        ),
        (vec![(0, 0), (1, 1), (2, 2), (3, 3)], None, Some(4))
    );
    let second = ten.page(&Ask::After(first.after.unwrap()), 4).unwrap();
    assert_eq!(spans(&second)[0], (4, 4));
    let third = ten
        .page(&Ask::After(second.after.clone().unwrap()), 4)
        .unwrap();
    assert_eq!(
        (spans(&third), at(third.after.as_ref())),
        (vec![(8, 8), (9, 9)], None)
    );
    let back = ten
        .page(&Ask::Before(third.nodes[0].first().unwrap().to_string()), 4)
        .unwrap();
    assert_eq!(
        (spans(&back)[0], at(back.before.as_ref())),
        ((4, 4), Some(4))
    );
    let whole = ten.page(&Ask::Start, 10).unwrap();
    assert_eq!((whole.before, whole.after), (None, None));
}

/// A page around a piece holds it near its middle, and slides inward at
/// either end rather than coming up short.
#[test]
fn a_page_around_a_piece_holds_it() {
    let ten = ten();
    let first_last = |p: &Page| (at(p.nodes[0].first()), at(p.nodes.last().unwrap().last()));
    assert_eq!(
        first_last(&ten.page(&Ask::Around(k(5)), 4).unwrap()),
        (Some(3), Some(6))
    );
    let end = ten.page(&Ask::Around(k(9)), 4).unwrap();
    assert_eq!((first_last(&end), end.after), ((Some(6), Some(9)), None));
    let start = ten.page(&Ask::Around(k(0)), 4).unwrap();
    assert_eq!(
        (first_last(&start), start.before),
        ((Some(0), Some(3)), None)
    );
}

/// A piece inside a fold is found in the fold's node, and a page never
/// ends inside one.
#[test]
fn a_page_never_ends_inside_a_fold() {
    let said = |uuid: &str| Section::says(Some(uuid), markdown("Noted.\n"));
    let thread = folded(
        "comment-thread",
        "💬 2 comments",
        vec![said("b"), said("c")],
    );
    let sections = [vec![said("a")], thread, vec![said("d")]].concat();
    let outline = outline(false, &sections);
    assert_eq!(
        spans(&outline.page(&Ask::Around(k(2)), 1).unwrap()),
        [(1, 2)]
    );
    let start = outline.page(&Ask::Start, 2).unwrap();
    assert_eq!(
        (spans(&start), at(start.after.as_ref())),
        (vec![(0, 0), (1, 2)], Some(3))
    );
}

/// A cursor past an end names no page; a document with none is one empty
/// page from the start.
#[test]
fn nothing_past_the_ends() {
    let ten = ten();
    assert_eq!(ten.page(&Ask::After(k(10)), 4), None);
    assert_eq!(ten.page(&Ask::Before(k(0)), 4), None);
    assert_eq!(ten.page(&Ask::Around(k(99)), 4), None);
    assert!(Outline::new(false, &[])
        .page(&Ask::Start, 4)
        .unwrap()
        .nodes
        .is_empty());
}
