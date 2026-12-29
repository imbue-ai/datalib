use super::*;

fn page() -> Vec<Block> {
    vec![
        Block::Heading(1, vec![name("Bridge <crew>")]),
        Block::Para(vec![
            Inline::Strong(vec![text("Where:")]),
            text(" Ten [Forward] & *aft*"),
        ]),
        bullets(vec![vec![Inline::Chip {
            shown: Some("Data".into()),
            handle: "email:data@enterprise.starfleet".into(),
        }]]),
        Block::Table(vec![
            vec![vec![text("Who")], vec![text("Said")]],
            vec![vec![text("Worf")], vec![text("a | b")]],
        ]),
        Block::Plain("Line one\n# not a heading".into()),
        element(
            "div",
            &[("class", "who")],
            vec![line(
                "p",
                &[("class", "role")],
                vec![text("<b>"), Inline::Break, text("Captain")],
            )],
        ),
        element("audio", &[("controls", ""), ("src", "a.mp3")], Vec::new()),
    ]
}

/// Typed text is escaped when it is drawn, never by its renderer.
#[test]
fn typed_text_is_escaped_where_it_is_drawn() {
    let md = draw(&page());
    assert!(md.starts_with("# Bridge &lt;crew&gt;\n\n"), "{md}");
    assert!(
        md.contains("**Where:** Ten \\[Forward\\] &amp; \\*aft\\*\n\n"),
        "{md}"
    );
    assert!(md.contains("| Worf | a \\| b |"), "{md}");
    assert!(md.contains("Line one\n\\# not a heading"), "{md}");
    assert!(
        md.contains("<div class=\"who\">\n\n<p class=\"role\">&lt;b&gt;<br>Captain</p>\n\n</div>"),
        "HTML text is escaped as HTML: {md}"
    );
    assert!(
        md.contains("<audio controls src=\"a.mp3\"></audio>"),
        "{md}"
    );
}

/// The words are what a person reads: no escapes, no link targets, an
/// address one would type, a table row's cells apart, and a part where a
/// top heading starts.
#[test]
fn the_words_are_what_a_person_reads() {
    let w = words(&page());
    assert_eq!(
        w.text,
        "Bridge <crew>\n\nWhere: Ten [Forward] & *aft*\n\n\
         - Data <data@enterprise.starfleet>\n\n\
         Who · Said\nWorf · a | b\n\nLine one\n# not a heading\n\n<b>\nCaptain"
    );
    assert_eq!(w.parts, vec![0]);
}

/// The embedding model was given words alone, so a heading read as a line,
/// code had no language, and a nested item sat beside the one it is under.
#[test]
fn structured_words_keep_what_a_line_is() {
    let nested = Block::List {
        start: None,
        items: vec![vec![
            para("Coolant"),
            Block::List {
                start: Some(1),
                items: vec![vec![para("Vent")], vec![para("Refill")]],
            },
        ]],
    };
    let built = [
        Block::Heading(2, vec![name("Warp core"), source_link("https://e.test")]),
        Block::Para(vec![
            strong("Now"),
            text(": run "),
            Inline::Code("purge".into()),
        ]),
        nested,
        Block::Quote(vec![para("Aye."), para("Sir.")]),
        Block::Table(vec![
            vec![vec![text("Deck")], vec![text("Who")]],
            vec![vec![text("36")], vec![text("La Forge")]],
        ]),
        Block::Code {
            lang: "python".into(),
            text: "if hot:\n    vent()".into(),
        },
        Block::Plain("typed *as is*".into()),
    ];
    let fields = element(
        "dl",
        &[],
        vec![
            line("dt", &[], vec![text("Phone")]),
            line("dd", &[], vec![text("+1-555-FUTILE")]),
        ],
    );
    assert_eq!(structured_words(&[fields]).text, "Phone: +1-555-FUTILE");
    let said = "## Warp core\n\n**Now**: run `purge`\n\n\
                - Coolant\n  1. Vent\n  2. Refill\n\n\
                > Aye.\n\n> Sir.\n\n\
                | Deck | Who |\n| 36 | La Forge |\n\n\
                ```python\nif hot:\n    vent()\n```\n\n";
    let w = structured_words(&built);
    assert_eq!(w.text, format!("{said}typed *as is*"));
    assert_eq!(w.parts, vec![0]);
    // Someone else's markdown comes out the same way: no link targets, no
    // tags, no escapes.
    let theirs = "## Warp core\n\n**Now**: run `purge`\n\n- Coolant\n  1. Vent\n  2. Refill\n\n\
                  > Aye.\n>\n> Sir.\n\n| Deck | Who |\n|---|---|\n| 36 | La Forge |\n\n\
                  ```python\nif hot:\n    vent()\n```\n\n\
                  <b>typed</b> \\*as [is](https://e.test)\\*";
    assert_eq!(structured_words(&markdown(theirs)).text, w.text);
}

/// What structured words say without their marks is the plain words: what
/// a search quotes of the text it embedded. A cell's divider stays, as
/// plain words have one of their own.
#[test]
fn structured_words_without_their_marks_are_the_plain_words() {
    let md = "## Warp core\n\n**Now** *and* ~~then~~: run `purge`\n\n- Coolant\n  1. Vent\n  2. Refill\n\n\
              > Aye.\n>\n> Sir.\n\n| Deck | | Who |\n|---|---|---|\n| 36 | | |\n\n\
              ```python\nif hot:\n    vent()\n```\n\n**Red ** alert";
    let w = structured_words(&markdown(md));
    let mut said = String::new();
    let mut at = 0;
    for mark in &w.marks {
        said.push_str(&w.text[at..mark.at.start]);
        at = mark.at.end;
    }
    said.push_str(&w.text[at..]);
    let words = |s: &str| -> Vec<String> {
        s.split_whitespace()
            .filter(|w| !["|", "·"].contains(w))
            .map(String::from)
            .collect()
    };
    let plain = super::words(&markdown(md));
    assert_eq!(words(&said), words(&plain.text), "{:?}", w.text);
    assert!(plain.marks.is_empty());
}

/// Someone with no name in the record is drawn by their handle, named by it
/// in plain words, and marked in what search reads, which does not say it.
#[test]
fn someone_with_no_name_is_their_handle() {
    let riker = Handle::discord("1702").unwrap();
    let says = [Block::Para(vec![
        text("Hail @"),
        by_handle(&riker),
        text(", now"),
    ])];
    assert!(draw(&says).starts_with("Hail @[1702](datalib:handle/discord/1702 "));
    assert_eq!(
        super::words(&says).text,
        "Hail @<datalib:handle/discord/1702>, now"
    );
    let found_by = structured_words(&says);
    assert_eq!(found_by.text, "Hail @, now");
    assert_eq!(found_by.marks.len(), 1);
    assert_eq!(found_by.marks[0].at, 6..6);
    assert_eq!(found_by.marks[0].reads, "discord:1702");
    let (form, kept) = stored(&says);
    assert!(!kept.contains("shown"), "{kept}");
    assert_eq!(read(form.as_str(), &kept, None).unwrap(), says);
}

/// A mark goes against the words it is around, and around none is none.
#[test]
fn a_mark_around_no_words_is_not_written() {
    let runs = [
        Block::Heading(1, Vec::new()),
        Block::Para(vec![strong("Red "), em(""), text("alert")]),
    ];
    assert_eq!(structured_words(&runs).text, "**Red** alert");
}

/// What the page draws and a reader does not read as words: the ↗ beside a
/// heading, a table's empty header, and a name's bidi controls.
#[test]
fn the_words_leave_out_what_says_nothing() {
    let said = [
        Block::Heading(
            3,
            vec![
                name("Orders exe\u{202e}"),
                text(" "),
                source_link("https://e.test"),
            ],
        ),
        facts([("Where", vec![text("Risa")])]),
    ];
    assert_eq!(words(&said).text, "Orders exe\n\nWhere · Risa");
}

/// A column of numbers is set to the right, with their unit or without;
/// one with words in it, and a fact beside its name, are not.
#[test]
fn a_column_of_numbers_is_set_to_the_right() {
    let row = |cells: [&str; 3]| cells.map(|c| vec![text(c)]).to_vec();
    let table = Block::Table(vec![
        row(["Deck", "Median gap", "Who"]),
        row(["10", "5.0m", "Guinan"]),
        row(["36", "12.5 cr", "4 cadets"]),
    ]);
    let rule = |b: Block| draw(&[b]).lines().nth(1).unwrap().to_string();
    assert_eq!(rule(table), "| ---: | ---: | --- |");
    assert_eq!(rule(facts([("Decks", vec![text("42")])])), "| --- | --- |");
}

/// A value round-trips through the store: one block of typed text or of
/// someone's markdown as its text, anything else as JSON.
#[test]
fn a_value_round_trips_through_the_store() {
    for value in [
        page(),
        vec![Block::Plain("hi".into())],
        vec![Block::Markdown("**hi**".into())],
        Vec::new(),
    ] {
        let (form, text) = stored(&value);
        assert_eq!(read(form.as_str(), &text, None).unwrap(), value);
    }
    assert_eq!(
        stored(&[Block::Plain("hi".into())]),
        (TextForm::Plain, "hi".into())
    );
    assert!(read("rot13", "uv", None).is_err());
}
