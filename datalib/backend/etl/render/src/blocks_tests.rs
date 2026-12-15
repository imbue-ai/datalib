use super::*;

fn page() -> Vec<Block> {
    vec![
        Block::Heading(1, vec![name("Bridge <crew>")]),
        Block::Para(vec![
            Inline::Strong(vec![text("Where:")]),
            text(" Ten [Forward] & *aft*"),
        ]),
        bullets(vec![vec![Inline::Chip {
            shown: "Data".into(),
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
        assert_eq!(read(form, &text).unwrap(), value);
    }
    assert_eq!(stored(&[Block::Plain("hi".into())]), ("plain", "hi".into()));
    assert!(read("rot13", "uv").is_err());
}
