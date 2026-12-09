//! What a search hit shows in the grid's Contents cell: the lines of the
//! rendered markdown it landed on, under a `@@ -N,M @@` header
//! (`GridIndex::land`). This keeps the words a person would read: a line
//! loses its markup the way a row's preview does
//! (`datalib_schema::plain_text`). No stored piece holds a document's front
//! matter, so every line is the document's own. An empty answer means the
//! hit showed nothing readable, and the row keeps its own preview.

pub fn display_snippet(raw: &str) -> String {
    let kept: Vec<&str> = raw
        .lines()
        .filter(|line| !line.starts_with("@@ "))
        .map(str::trim)
        .collect();
    datalib_schema::datalib_nodes::preview(&kept.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::display_snippet;

    /// A line shaped like a YAML field is the writer's own words: a
    /// snippet used to drop it, taking it for front matter.
    #[test]
    fn a_line_shaped_like_a_field_is_kept() {
        let raw = "@@ -5,2 @@ (4 before, 19 after)\nstatus: warp core stable\nshields: up";
        assert_eq!(display_snippet(raw), "status: warp core stable shields: up");
    }

    /// A body line carrying escaped HTML loses it; `#4` in the middle of
    /// it is text, not a heading, and a `...` the writer typed stays.
    #[test]
    fn a_body_hit_loses_its_markup_and_keeps_its_words() {
        let raw = "@@ -32,4 @@ (0 before, 0 after)\n\n\
                   Your inoculation is booked for Lieutenant Worf.&lt;br&gt;&lt;br&gt;\
                   Stardate 47988.1 at 0900&lt;br&gt;Location:&lt;br&gt;Sickbay \
                   #4 - Deck 12 (USS Enterprise)&lt;br&gt;Dr. Crusher&lt;br&gt;BRING&lt;br&gt;PADD...";
        assert_eq!(
            display_snippet(raw),
            "Your inoculation is booked for Lieutenant Worf. Stardate 47988.1 at 0900 \
             Location: Sickbay #4 - Deck 12 (USS Enterprise) Dr. Crusher BRING PADD..."
        );
    }

    /// A link target and a heading mark are markup too.
    #[test]
    fn a_link_target_and_a_heading_mark_go() {
        let raw = "@@ -51,4 @@ (0 before, 0 after)\n<br>\n\
                   If you no longer wish to receive duty rosters, you can update your \
                   preferences\u{a0}here (https://roster.enterprise.test/prefs?id=1701&amp;unsubscribe=true).\n\
                   \n## Links";
        assert_eq!(
            display_snippet(raw),
            "If you no longer wish to receive duty rosters, you can update your \
             preferences here. Links"
        );
    }

    /// A contact's fields are a `<dl>`: a label and its value were one
    /// word ("NotePlays the trombone").
    #[test]
    fn a_definition_list_reads_as_separate_words() {
        let raw = "@@ -9,3 @@ (0 before, 0 after)\n<dl>\n\
                   <dt>Note</dt><dd>Plays the trombone. Owns a beard.</dd>\n</dl>\n\n";
        assert_eq!(
            display_snippet(raw),
            "Note Plays the trombone. Owns a beard."
        );
    }

    #[test]
    fn it_is_no_longer_than_a_rows_preview() {
        let raw = format!("@@ -9,4 @@ (2 before, 5 after)\n{}", "word ".repeat(200));
        assert_eq!(display_snippet(&raw).chars().count(), 241);
    }
}
