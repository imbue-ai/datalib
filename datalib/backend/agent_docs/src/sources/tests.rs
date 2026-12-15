use super::*;

#[test]
fn every_source_page_has_the_one_shape() {
    let wrong: Vec<String> = SOURCES
        .iter()
        .filter_map(|d| parse(d).err())
        .flatten()
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_pages_are_in_the_order_of_their_types() {
    let types: Vec<&str> = SOURCES.iter().map(|d| d.topic).collect();
    let mut sorted = types.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(types, sorted);
}

fn page(text: &'static str) -> &'static Doc {
    Box::leak(Box::new(Doc {
        topic: "slack",
        path: "docs/user/sources/slack.md",
        kind: Kind::Guide,
        about: "",
        text,
    }))
}

#[test]
fn a_page_in_the_shape_parses_into_its_parts() {
    let parsed = parse(page(
        "# Slack (`slack`)\n\n## Slack\n\n`type = \"slack\"`\n\n### Limitations\n\nx\n\n\
         ### Reading the copy\n\ny\n\n```md\n## not a section\n```\n\n\
         ## The raw store\n\n### Is the copy complete?\n\nz\n\n### `messages`\n",
    ))
    .unwrap();
    assert_eq!(parsed.title, "Slack");
    assert_eq!(parsed.ways_in.len(), 1);
    assert!(parsed.ways_in[0].contains("## not a section"));
    let (_, tables) = subsections(parsed.raw_store);
    let names: Vec<&str> = tables.iter().map(|t| heading(t)).collect();
    assert_eq!(names, [IS_THE_COPY_COMPLETE, "`messages`"]);
}

#[test]
fn a_page_out_of_shape_is_refused_naming_every_fault() {
    let wrong = parse(page(
        "# Slack (`email`)\n\nan intro\n\n## Zulip\n\n`type = \"email\"`\n\n\
         ## Slack\n\n`type = \"slack\"`\n\n### Limitations\n\n## Tables\n",
    ))
    .unwrap_err();
    let wrong = wrong.join("\n");
    for fault in [
        "not `# <title> (`slack`)`",
        "between its title and its first",
        "ends with `## Tables`",
        "`## Zulip` declares",
        "`## Zulip` has no one `### Limitations`",
        "has 0 `### Reading the copy`",
        "not in alphabetical order",
    ] {
        assert!(wrong.contains(fault), "{fault:?} missing from:\n{wrong}");
    }
}
