use super::*;

/// Someone's markdown reads as its words: a link its text, a mail link
/// the address one would type, a tag its text, code as written.
#[test]
fn markdown_reads_as_its_words() {
    let w = of_markdown(
        "# Log\n\nAsk [Data](mailto:data@enterprise.starfleet) or see \
         [the log](https://x.invalid).<br>Next line\n\n\
         ```\n# a comment\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
    );
    assert_eq!(
        w.text,
        "Log\n\nAsk Data <data@enterprise.starfleet> or see the log.\nNext line\n\n\
         # a comment\n\na · b\n1 · 2"
    );
    assert_eq!(w.parts, vec![0]);
}

/// A second top heading starts a part at its own words.
#[test]
fn each_top_heading_starts_a_part() {
    let w = of_markdown("intro\n\n## One\n\ntext\n\n### Deep\n\n## Two\n");
    assert_eq!(w.text, "intro\n\nOne\n\ntext\n\nDeep\n\nTwo");
    let starts: Vec<&str> = w.parts.iter().map(|&p| &w.text[p..p + 3]).collect();
    assert_eq!(starts, ["One", "Two"]);
}

/// A run that was only a space was dropped, and the words either side of
/// it read as one.
#[test]
fn the_space_between_two_runs_is_kept() {
    assert_eq!(
        of_markdown("**Tea** *Earl Grey* `hot`").text,
        "Tea Earl Grey hot"
    );
}

/// `<unnamed>` in a panic message was dropped as a tag. Only HTML's own
/// elements are tags, and a comment over several lines says nothing.
#[test]
fn only_an_html_element_is_a_tag() {
    for (md, said) in [
        ("thread '<unnamed>' panicked", "thread '<unnamed>' panicked"),
        ("<b>bold</b> and <T>", "bold and <T>"),
        ("<containment> readings", "<containment> readings"),
        (
            "<details>\n<summary>S</summary>\n\ntext\n\n</details>",
            "S\n\ntext",
        ),
        ("<!--\ntemplate > text\n-->\n\nthe change", "the change"),
        ("<div\nclass=\"x\">a</div>", "a"),
        ("[](mailto:data@e.test)", "data@e.test"),
    ] {
        assert_eq!(of_markdown(md).text, said, "{md}");
    }
}
