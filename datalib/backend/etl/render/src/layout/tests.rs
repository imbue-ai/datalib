use super::*;
use crate::section::Kept;

/// A chat message by `author` at `minute` past ten, with `facts`.
fn said(uuid: &str, author: &str, minute: u32, facts: ChatFacts) -> Section {
    let item = Item {
        author: Some(author.into()),
        author_handle: Some(format!("email:{}@enterprise.test", author.to_lowercase())),
        at: Some(format!("2364-03-01T10:{minute:02}:00+00:00")),
        ..Item::new(ItemForm::Chat, format!("{author} at {minute}.\n"))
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

fn chat(sections: &[Section]) -> Vec<SpelledSection> {
    lay_out("doc", Some(&heading()), sections)
}

fn shape(spelled: &[SpelledSection]) -> Vec<String> {
    spelled
        .iter()
        .map(|s| match (&s.uuid, &s.class, &s.fold) {
            (Some(uuid), Some(class), _) => format!("{uuid} [{class}]"),
            (_, _, Some(Fold::Open { class, summary })) => format!("<{class}: {summary}>"),
            (_, _, Some(Fold::Close)) => "</>".into(),
            _ => s.md.lines().next().unwrap_or_default().to_string(),
        })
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
    let spelled = chat(&[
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
        shape(&spelled),
        [
            "<h1 class=\"page-title\" data-page-title-uuid=\"doc\">Bridge</h1>",
            "a [msg msg--chat]",
            "b [msg msg--chat msg--cont]",
            "<tool-group: 🛠 2 tool steps>",
            "t1 [msg msg--chat]",
            "t2 [msg msg--chat]",
            "</>",
            "c [msg msg--chat]",
            "d [msg msg--chat first-unread]",
            "e [msg msg--chat msg--cont]",
            "f [msg msg--chat]",
        ]
    );
    assert!(
        spelled[2].md.contains("class=\"msg-cont\""),
        "{}",
        spelled[2].md
    );
    assert!(spelled[7].md.contains("## "), "{}", spelled[7].md);
}

/// A run on a version of the conversation the account left is folded,
/// nested as the versions nest, and the message after it starts a run.
#[test]
fn a_version_left_is_folded() {
    let on = |branch: &[&str]| ChatFacts {
        branch: branch.iter().map(|b| b.to_string()).collect(),
        ..ChatFacts::default()
    };
    let spelled = chat(&[
        said("a", "Riker", 0, on(&[])),
        said("b", "Riker", 1, on(&["b"])),
        said("c", "Riker", 1, on(&["b", "c"])),
        said("d", "Riker", 2, on(&["b"])),
        said("e", "Riker", 2, on(&[])),
    ]);
    assert_eq!(
        shape(&spelled)[1..],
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
    let spelled = chat(&[]);
    assert_eq!(spelled.len(), 1);
    assert!(
        spelled[0].md.ends_with("_(no messages)_\n"),
        "{}",
        spelled[0].md
    );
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

/// A chat's heading goes with its first node, a fold is one node, and a
/// node's entries are what a page between its pieces draws.
#[test]
fn a_fold_is_one_node_and_the_heading_goes_with_the_first() {
    let tool = ChatFacts {
        aside: true,
        ..ChatFacts::default()
    };
    let sections = [
        said("a", "Riker", 0, ChatFacts::default()),
        said("t1", "Data", 1, tool.clone()),
        said("t2", "Data", 1, tool),
        said("b", "Riker", 2, ChatFacts::default()),
    ];
    let pieces: Vec<Placed> = crate::section::stored("doc", &sections)
        .iter()
        .map(|row| Placed::of(row, &HashMap::new()))
        .collect();
    let outline = Outline::new(true, &pieces);
    let spans: Vec<(i64, i64)> = outline.spans().iter().map(|s| (s.first, s.last)).collect();
    assert_eq!(spans, [(0, 0), (1, 2), (3, 3)]);
    assert!(matches!(outline.between(0, 0)[0], Entry::Heading { .. }));
    assert_eq!(outline.between(1, 2).len(), 4, "open, two pieces, close");
    assert_eq!(reads(outline.between(3, 3)), Some((3, 3)));
}

/// A message drawn under its author's header reads the piece before it,
/// so a page that starts with it reads one piece more.
#[test]
fn a_continued_message_reads_the_one_before() {
    let sections = [
        said("a", "Riker", 0, ChatFacts::default()),
        said("b", "Riker", 1, ChatFacts::default()),
    ];
    let pieces: Vec<Placed> = crate::section::stored("doc", &sections)
        .iter()
        .map(|row| Placed::of(row, &HashMap::new()))
        .collect();
    let outline = Outline::new(true, &pieces);
    assert_eq!(reads(outline.between(1, 1)), Some((0, 1)));
}

/// A page is drawn as it was kept: a close with no fold open is a node of
/// its own, and a fold the page drew is one node.
#[test]
fn a_page_is_drawn_as_kept() {
    let sections = [
        Section::fold_close(),
        Section::unkeyed("# Log\n\n".into()),
        Section::fold_open("comment-thread", "💬 1 comment"),
        Section::boxed("a", "msg".into(), "Noted.\n"),
        Section::fold_close(),
    ];
    let spelled = lay_out("doc", None, &sections);
    assert_eq!(
        spelled.iter().map(|s| s.md.as_str()).collect::<String>(),
        crate::section::join(&sections)
    );
    let kept = crate::section::stored("doc", &sections);
    let folds = folds_at(&crate::section::folds("doc", &sections));
    let pieces: Vec<Placed> = kept.iter().map(|row| Placed::of(row, &folds)).collect();
    let spans: Vec<(i64, i64)> = Outline::new(false, &pieces)
        .spans()
        .iter()
        .map(|s| (s.first, s.last))
        .collect();
    assert_eq!(spans, [(0, 0), (1, 1), (2, 4)]);
}
