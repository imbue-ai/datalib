//! When and where a heading of a note is about, from the lines
//! an Obsidian user writes directly under it: Dataview's inline field
//! `date:: 1811-11-26T20:00+00:00`, and Map View's inline location
//! `[Netherfield](geo:51.8199,-0.1717)`, a `geo:` URI (RFC 5870).

use std::ops::Range;

use datalib_etl_render::blocks::Inline;

/// What the lines directly under a heading say. `date` is the stamp as
/// a row stores it, or the text as written when it is no date
/// ([`stamp`]), so the row's check reports it; `date_line` is where its
/// line is in the text read. `place` is a latitude and longitude H3 can
/// place, or `Err` with the link as written.
#[derive(Debug, Default, PartialEq)]
pub struct Markers {
    pub date: Option<String>,
    pub date_line: Option<Range<usize>>,
    pub place: Option<Result<(f64, f64), String>>,
}

/// The markers at the top of `text`: the lines before its first line
/// that is neither blank nor a marker. The first of each kind counts.
pub fn read(text: &str) -> Markers {
    let mut found = Markers::default();
    let mut at = 0;
    for raw in text.split_inclusive('\n') {
        let start = at;
        at += raw.len();
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(value) = line.strip_prefix("date::") {
            if found.date.is_none() {
                found.date = Some(stamp(value.trim()));
                found.date_line = Some(start..start + raw.trim_end().len());
            }
        } else if let Some(uri) = geo_link(line) {
            found
                .place
                .get_or_insert_with(|| geo(uri).ok_or_else(|| line.to_string()));
        } else {
            break;
        }
    }
    found
}

/// `text` cut around the `date::` line [`read`] found in it: the date it
/// names, as every page writes one, and the text before and after it. All
/// of it before where there is no such line, or it names no date.
pub fn around_date<'t>(text: &'t str, found: &Markers) -> (&'t str, Option<Inline>, &'t str) {
    let cut = found.date_line.clone().and_then(|at| {
        let value = text[at.clone()].trim().strip_prefix("date::")?;
        Some((
            &text[..at.start],
            Some(shown(value.trim())?),
            &text[at.end..],
        ))
    });
    cut.unwrap_or((text, None, ""))
}

/// A `date::` value as a page shows it: a day as a day, a moment with its
/// clock. `None` for a value that is no date.
fn shown(value: &str) -> Option<Inline> {
    if datalib_time::short_day(value).is_some() {
        return Some(Inline::Time(value.to_string()));
    }
    let t = stamp(value);
    datalib_time::parse_strict(&t).ok()?;
    Some(Inline::Time(t))
}

/// A date as Dataview reads one, made RFC 3339: `1811-11-26`,
/// `1811-11-26T20:00`, `1811-11-26 20:00:00`, each with or without an
/// offset. A day alone is its first moment; with no offset the clock is
/// unknown, which a stamp says with `Z`. Anything else is returned as
/// written.
pub fn stamp(value: &str) -> String {
    let b = value.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| r.clone().all(|i| b.get(i).is_some_and(u8::is_ascii_digit));
    let is_day = b.len() >= 10
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10);
    if !is_day {
        return value.to_string();
    }
    if b.len() == 10 {
        return format!("{value}T00:00:00Z");
    }
    let has_minutes = b.len() >= 16
        && matches!(b[10], b'T' | b' ')
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16);
    if !has_minutes {
        return value.to_string();
    }
    let (day, clock) = (&value[..10], &value[11..]);
    let seconds = if b.get(16) == Some(&b':') { "" } else { ":00" };
    let zone_at = clock[5..]
        .find(['Z', 'z', '+', '-'])
        .map_or(clock.len(), |i| i + 5);
    let zone = match &clock[zone_at..] {
        "" => "Z",
        "z" => "Z",
        z => z,
    };
    format!("{day}T{}{seconds}{}{zone}", &clock[..5], &clock[5..zone_at])
}

/// The `geo:` URI of a line that is one markdown link to one and nothing
/// else: `[Netherfield](geo:51.8199,-0.1717)`.
fn geo_link(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('[')?;
    let (_, target) = rest.split_once("](")?;
    let uri = target.strip_suffix(')')?;
    uri.strip_prefix("geo:")
}

/// The latitude and longitude of a `geo:` URI's path: `lat,lon`, an
/// altitude after them and `;` parameters ignored. `None` for one off the
/// globe.
fn geo(path: &str) -> Option<(f64, f64)> {
    let coords = path.split(';').next()?;
    let mut parts = coords.split(',').map(str::trim);
    let lat: f64 = parts.next()?.parse().ok()?;
    let lon: f64 = parts.next()?.parse().ok()?;
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_is_made_rfc_3339_and_a_missing_offset_is_an_unknown_clock() {
        for (written, stored) in [
            ("1811-11-26", "1811-11-26T00:00:00Z"),
            ("1811-11-26T20:00", "1811-11-26T20:00:00Z"),
            ("1811-11-26 20:00", "1811-11-26T20:00:00Z"),
            ("1811-11-26T20:00:30", "1811-11-26T20:00:30Z"),
            ("1811-11-26T20:00:30.250", "1811-11-26T20:00:30.250Z"),
            ("1811-11-26T20:00+00:00", "1811-11-26T20:00:00+00:00"),
            ("1811-11-26T20:00:05-05:00", "1811-11-26T20:00:05-05:00"),
            ("1811-11-26T20:00z", "1811-11-26T20:00:00Z"),
            ("the 26th", "the 26th"),
            ("1811-11-26T8pm", "1811-11-26T8pm"),
        ] {
            assert_eq!(stamp(written), stored, "{written}");
        }
    }

    #[test]
    fn the_markers_are_the_lines_under_the_heading_before_any_other() {
        let m = read(
            "\ndate:: 1811-11-26T20:00+00:00\n[Netherfield](geo:51.8199,-0.1717;u=50)\n\
             date:: 1900-01-01\n\nThe ball.\n[Elsewhere](geo:0,0)\n",
        );
        assert_eq!(
            m,
            Markers {
                date: Some("1811-11-26T20:00:00+00:00".into()),
                date_line: Some(1..30),
                place: Some(Ok((51.8199, -0.1717))),
            }
        );
        assert_eq!(read("The ball.\ndate:: 1811-11-26\n"), Markers::default());
    }

    /// The `date::` line is drawn as the page's date chip, a day as a day;
    /// one that names no date stays as written.
    #[test]
    fn the_date_line_is_drawn_as_a_date_chip() {
        let drawn = |text: &str| with_date_chip(text, &read(text));
        assert_eq!(
            drawn("\n  date:: 1811-11-26\n[Netherfield](geo:51.8,-0.1)\n\nThe ball.\n"),
            format!(
                "\n{}\n[Netherfield](geo:51.8,-0.1)\n\nThe ball.\n",
                stamp_text_html("1811-11-26")
            )
        );
        assert!(stamp_text_html("1811-11-26").starts_with("<time datetime=\"1811-11-26\""));
        let moment = drawn("date:: 1811-11-26T20:00+00:00\nThe ball.");
        assert!(
            moment.starts_with("<time datetime=\"1811-11-26T20:00:00+00:00\""),
            "{moment}"
        );
        assert!(moment.ends_with("</time>\nThe ball."), "{moment}");
        for as_written in [
            "date:: the next day\nThe ball.",
            "The ball.\ndate:: 1811-11-26\n",
        ] {
            assert_eq!(drawn(as_written), as_written);
        }
    }

    #[test]
    fn a_place_off_the_globe_or_not_numbers_is_kept_as_written() {
        let bad = "[Nowhere](geo:91,0)";
        assert_eq!(read(bad).place, Some(Err(bad.to_string())));
        let bad = "[Nowhere](geo:north,west)";
        assert_eq!(read(bad).place, Some(Err(bad.to_string())));
        assert_eq!(
            read("[Up high](geo:51.5,-0.12,300)").place,
            Some(Ok((51.5, -0.12)))
        );
        assert_eq!(read("[A link](https://example.com)").place, None);
    }
}
