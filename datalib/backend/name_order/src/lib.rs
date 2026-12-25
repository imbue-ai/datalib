//! Names in the order a person reads a list: letters alike whatever their
//! case, and a run of digits as the number it writes, so "Chapter 2" comes
//! before "Chapter 10". Two names that differ only there are then put in
//! their exact order, so the order is total and the same on every run.

use std::cmp::Ordering;

/// `a` before `b` as a person reads a list of names.
pub fn by_name(a: &str, b: &str) -> Ordering {
    folded(a, b).then_with(|| a.cmp(b))
}

/// Two paths of names from the top, each name as [`by_name`] orders it; a
/// path before the paths that go on from it.
pub fn by_path<S: AsRef<str>>(a: &[S], b: &[S]) -> Ordering {
    let each = |a: &[S], b: &[S], cmp: fn(&str, &str) -> Ordering| {
        a.iter()
            .zip(b)
            .map(|(x, y)| cmp(x.as_ref(), y.as_ref()))
            .find(|o| o.is_ne())
            .unwrap_or_else(|| a.len().cmp(&b.len()))
    };
    each(a, b, folded).then_with(|| each(a, b, str::cmp))
}

/// Case and leading zeros set aside.
fn folded(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (runs(a), runs(b));
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let o = match (number(x), number(y)) {
                    (Some(x), Some(y)) => x.len().cmp(&y.len()).then_with(|| x.cmp(y)),
                    _ => lower(x).cmp(lower(y)),
                };
                if o.is_ne() {
                    return o;
                }
            }
        }
    }
}

/// `s` cut where it turns from digits to anything else and back.
fn runs(s: &str) -> impl Iterator<Item = &str> {
    let mut rest = s;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let digits = first.is_ascii_digit();
        let end = rest
            .find(|c: char| c.is_ascii_digit() != digits)
            .unwrap_or(rest.len());
        let (run, after) = rest.split_at(end);
        rest = after;
        Some(run)
    })
}

/// A run of digits without its leading zeros, so its length orders it.
fn number(run: &str) -> Option<&str> {
    run.starts_with(|c: char| c.is_ascii_digit())
        .then(|| run.trim_start_matches('0'))
}

fn lower(run: &str) -> impl Iterator<Item = char> + '_ {
    run.chars().flat_map(char::to_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        v.sort_by(|a, b| by_name(a, b));
        v
    }

    /// A label named for its chapter, as the Pride and Prejudice library
    /// files them: by string, "Chapter 19: …" came before "Chapter 1: …",
    /// since `:` sorts after `9`.
    #[test]
    fn a_number_in_a_name_is_read_as_a_number() {
        assert_eq!(
            sorted(&[
                "Chapter 2: Mr. Bennet visits",
                "Chapter 19: The proposal",
                "Chapter 1: It is a truth",
                "Chapter 21: Wickham",
                "Chapter 10: Netherfield",
            ]),
            [
                "Chapter 1: It is a truth",
                "Chapter 2: Mr. Bennet visits",
                "Chapter 10: Netherfield",
                "Chapter 19: The proposal",
                "Chapter 21: Wickham",
            ]
        );
        assert_eq!(
            sorted(&["v1.10", "v1.9", "v1.9.1"]),
            ["v1.9", "v1.9.1", "v1.10"]
        );
        let long = "Inbox 123456789012345678901234567890";
        assert_eq!(sorted(&[long, "Inbox 99"]), ["Inbox 99", long]);
    }

    #[test]
    fn case_and_leading_zeros_only_break_ties() {
        assert_eq!(
            sorted(&["bridge", "Bridge", "apple", "Cargo"]),
            ["apple", "Bridge", "bridge", "Cargo"]
        );
        assert_eq!(
            sorted(&["Deck 1", "Deck 01", "Deck 001"]),
            ["Deck 001", "Deck 01", "Deck 1"]
        );
        assert_eq!(by_name("Ten Forward", "Ten Forward"), Ordering::Equal);
    }

    #[test]
    fn a_path_is_ordered_name_by_name_and_before_what_goes_on_from_it() {
        let mut paths = vec![
            vec!["Volume II", "Chapter 30"],
            vec!["Volume I", "Chapter 10"],
            vec!["Volume I"],
            vec!["Volume I", "Chapter 9"],
            vec!["volume i", "Chapter 9"],
        ];
        paths.sort_by(|a, b| by_path(a, b));
        assert_eq!(
            paths,
            [
                vec!["Volume I"],
                vec!["Volume I", "Chapter 9"],
                vec!["volume i", "Chapter 9"],
                vec!["Volume I", "Chapter 10"],
                vec!["Volume II", "Chapter 30"],
            ]
        );
    }
}
