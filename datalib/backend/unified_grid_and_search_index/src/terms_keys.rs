//! The search bar's keys that read the search terms rather than a
//! `datalib_nodes` column: a person in one role or in any, and a label
//! (docs/user/searching.md § "Keys"). The terms are
//! tables of the grid index, so a term on one of these keys is one more
//! clause of the grid's own query. A key that also finds what a person
//! said in the Annotations app ([`Said`]) is matched against those
//! annotations by the same rules ([`TermsValue::matches`]) when the
//! search runs. Their names are in `crate::keys`.

use datalib_handle::{home_digits, Handle};
use datalib_schema::search_terms::SearchTermKind as Kind;

/// Which kinds of term a key reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kinds {
    These(&'static [Kind]),
    /// A person in any role, an author by the name they were shown
    /// under, someone in a conversation or named in its title, or the
    /// person a contact's card is about.
    AnyPerson,
}

/// What a terms key reads; its names are in `crate::keys`.
#[derive(Debug, PartialEq, Eq)]
pub struct TermsKey {
    pub kinds: Kinds,
    /// Its values are people: a handle matches exactly and is drawn as a
    /// chip.
    pub person: bool,
    /// What a value that names an H3 cell matches, in place of a term.
    pub cells: Cells,
    /// Its values are the whole numbers from `.0` to `.1`, so a value may
    /// compare: `rating:>=3` is any of 3, 4 and 5.
    pub counts: Option<(u8, u8)>,
    /// What a person said in the Annotations app that it finds too, beside
    /// what the sources said.
    pub said: Option<Said>,
    pub handed: Handed,
}

/// When a document's term answers for the nodes in it, in a search with
/// words (`docs/dev/search.md` §"What a node is handed").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handed {
    Never,
    /// For those with no term of the key's own: a heading is by its page's
    /// author, and a comment by whoever made it.
    WhereUnsaid,
    /// For every one: who is in a chat is there for each message.
    Always,
}

/// A kind of annotation a person makes, as a key finds it: the label a
/// thing is filed under (and the labels that label is inside), its
/// stars, its thumbs up or down, a comment's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    Label,
    Rating,
    Pick,
    Comment,
}

/// Where a key's value says a node is, read from its location column
/// (`datalib_h3`) rather than its terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cells {
    /// Nothing: it reads terms.
    AsTerm,
    /// An H3 cell at any resolution: the nodes whose finest cell descends
    /// from it.
    Inside,
    /// A circle, `lat,lng,radius` or `cell,radius`: the nodes in the H3
    /// cells that cover it, so a few just outside it too.
    Circle,
    /// A box of longitude and latitude, `west,south,east,north` as
    /// GeoJSON orders it: the nodes in the H3 cells that cover it, so a
    /// few just outside it too.
    Box,
}

impl TermsKey {
    pub fn kinds(&self) -> Vec<Kind> {
        use strum::VariantArray;
        match self.kinds {
            Kinds::These(kinds) => kinds.to_vec(),
            Kinds::AnyPerson => Kind::VARIANTS
                .iter()
                .copied()
                .filter(|k| {
                    k.is_person()
                        || matches!(
                            k,
                            Kind::Author
                                | Kind::About
                                | Kind::Participant
                                | Kind::Subject
                                | Kind::Pictured
                        )
                })
                .collect(),
        }
    }
}

const fn person(kinds: Kinds) -> TermsKey {
    TermsKey {
        kinds,
        person: true,
        cells: Cells::AsTerm,
        counts: None,
        said: None,
        handed: Handed::Never,
    }
}

const fn plain(kind: &'static [Kind]) -> TermsKey {
    TermsKey {
        kinds: Kinds::These(kind),
        person: false,
        cells: Cells::AsTerm,
        counts: None,
        said: None,
        handed: Handed::Never,
    }
}

/// `from:` reads both the name an author was shown under and the handle.
pub static FROM: TermsKey = TermsKey {
    handed: Handed::WhereUnsaid,
    ..person(Kinds::These(&[Kind::From, Kind::Author]))
};
pub static TO: TermsKey = person(Kinds::These(&[Kind::To]));
pub static CC: TermsKey = person(Kinds::These(&[Kind::Cc]));
pub static BCC: TermsKey = person(Kinds::These(&[Kind::Bcc]));
pub static RECIPIENT: TermsKey = person(Kinds::These(&[Kind::To, Kind::Cc, Kind::Bcc]));
pub static MENTION: TermsKey = person(Kinds::These(&[Kind::Mention]));
pub static WITH: TermsKey = TermsKey {
    handed: Handed::Always,
    ..person(Kinds::AnyPerson)
};
pub static LABEL: TermsKey = TermsKey {
    said: Some(Said::Label),
    ..plain(&[Kind::Label])
};
// A place is never a term: these read the location column alone.
pub static H3: TermsKey = TermsKey {
    cells: Cells::Inside,
    ..plain(&[])
};
pub static NEAR: TermsKey = TermsKey {
    cells: Cells::Circle,
    ..plain(&[])
};
pub static BBOX: TermsKey = TermsKey {
    cells: Cells::Box,
    ..plain(&[])
};
pub static KEYWORD: TermsKey = plain(&[Kind::Keyword]);
pub static PICTURED: TermsKey = person(Kinds::These(&[Kind::Pictured]));
pub static RATING: TermsKey = TermsKey {
    counts: Some((1, 5)),
    said: Some(Said::Rating),
    ..plain(&[Kind::Rating])
};
/// Thumbs up or down: `pick:up`, `pick:down`, as a person gives one or a
/// Lightroom photo is picked or rejected.
pub static PICK: TermsKey = TermsKey {
    said: Some(Said::Pick),
    ..plain(&[Kind::Pick])
};
/// A person's comments: no source writes one.
pub static COMMENT: TermsKey = TermsKey {
    said: Some(Said::Comment),
    ..plain(&[])
};
pub static COLLECTION: TermsKey = plain(&[Kind::Collection]);
pub static CAMERA: TermsKey = plain(&[Kind::Camera]);
pub static LENS: TermsKey = plain(&[Kind::Lens]);
/// `time_zone:unknown`: a photo read as UTC for want of a zone.
pub static TIME_ZONE: TermsKey = plain(&[Kind::TimeZone]);

/// How a value on a terms key matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermsValue {
    /// `*`: any term of the key's kinds.
    Any,
    /// Any of `values` whole, case-blind: a handle (`datalib_handle`'s
    /// spelling, and as typed, for an author shown under an address a
    /// source had no handle for), or a quoted value with no words to match.
    Exact {
        values: Vec<String>,
        by_name: Option<String>,
    },
    /// A value holding `text`'s words in order, each whole, case-blind:
    /// a quoted value (`from:"Will Riker"` finds "Will Riker <riker@…>").
    /// On a person key, also every handle seen under exactly that name,
    /// never under a name merely holding it, which may be a bot's that
    /// writes on many people's behalf; and, for a phone number written
    /// without its country code, every value ending in its digits.
    Words {
        text: String,
        by_name: bool,
        digits: Option<String>,
    },
    /// A value holding `text`, case-blind; on a person key, also every
    /// handle seen under a name holding it, and every value ending in
    /// `digits`, as for [`TermsValue::Words`].
    Partial {
        text: String,
        by_name: bool,
        digits: Option<String>,
    },
    /// A contact in the contacts store, by id: the handles it reaches,
    /// read when the search runs ([`FilterTerm::handles`]).
    ///
    /// [`FilterTerm::handles`]: crate::query::FilterTerm::handles
    Contact(String),
    /// The person whose library this is: `me:self`, and every handle a
    /// source says is its account's own, read when the search runs
    /// ([`FilterTerm::handles`]).
    ///
    /// [`FilterTerm::handles`]: crate::query::FilterTerm::handles
    Me,
}

impl TermsValue {
    /// Whether `value` is one this matches, by the rules its search over
    /// the index's terms keeps: anything for `*`; a whole value ignoring
    /// case; the words of a quoted value, each whole and in order; or the
    /// typed text anywhere in it, ignoring case. What a person said is
    /// matched this way. Never true for a contact or `me`, which are
    /// people, and no annotation's value.
    pub fn matches(&self, value: &str) -> bool {
        match self {
            TermsValue::Any => true,
            TermsValue::Exact { values, .. } => {
                values.iter().any(|v| v.eq_ignore_ascii_case(value))
            }
            TermsValue::Words { text, .. } => {
                let words = |s: &str| -> Vec<String> {
                    s.split(|c: char| !c.is_alphanumeric())
                        .filter(|w| !w.is_empty())
                        .map(str::to_lowercase)
                        .collect()
                };
                let (want, held) = (words(text), words(value));
                !want.is_empty() && held.windows(want.len()).any(|w| w == want.as_slice())
            }
            TermsValue::Partial { text, .. } => value.to_lowercase().contains(&text.to_lowercase()),
            TermsValue::Contact(_) | TermsValue::Me => false,
        }
    }
}

/// The prefix of a value naming a contact: `from:contact:<id>`.
pub const CONTACT: &str = "contact:";

/// The value naming the library's owner: `from:me`.
pub const ME: &str = "me";

/// How a term's value matches: `*` anything; `me` the owner;
/// `contact:<id>` that contact; a handle whole; a quoted value by its
/// words (`from:"Data"` finds "Lt. Cmdr. Data" but not "Database");
/// anything else in part (`from:Data` finds both). A name on a person key
/// also finds the handles that went by it.
pub fn value_of(key: &TermsKey, value: &str, quoted: bool, any: &str) -> TermsValue {
    if value == any && !quoted {
        return TermsValue::Any;
    }
    if key.person && !quoted && value.eq_ignore_ascii_case(ME) {
        return TermsValue::Me;
    }
    if let Some(wanted) = key.counts.and_then(|range| counts(value, range)) {
        return TermsValue::Exact {
            values: wanted.iter().map(u8::to_string).collect(),
            by_name: None,
        };
    }
    if let Some(id) = value.strip_prefix(CONTACT).filter(|_| key.person) {
        return TermsValue::Contact(id.to_string());
    }
    let exact =
        |values: Vec<String>, by_name: Option<String>| TermsValue::Exact { values, by_name };
    let digits = || home_digits(value).filter(|_| key.person);
    match handle_of(value).filter(|_| key.person) {
        Some(handle) => {
            let typed = (handle != value).then(|| value.to_string());
            let at_home = spelled_at_home(&handle);
            exact(
                [handle].into_iter().chain(typed).chain(at_home).collect(),
                None,
            )
        }
        None if quoted && value.chars().any(char::is_alphanumeric) => TermsValue::Words {
            text: value.to_string(),
            by_name: key.person,
            digits: digits(),
        },
        None if quoted => exact(
            vec![value.to_string()],
            key.person.then(|| value.to_string()),
        ),
        None => TermsValue::Partial {
            text: value.to_string(),
            by_name: key.person,
            digits: digits(),
        },
    }
}

/// How a phone number is filed where a source wrote it without its country
/// code: by its digits for a card, by their handle for whoever wrote or
/// was called.
pub fn spelled_at_home(handle: &str) -> Vec<String> {
    let digits = Handle::parse(handle).map_or_else(Vec::new, |h| h.dialled_at_home());
    let handles: Vec<String> = digits
        .iter()
        .filter_map(|d| Handle::tel_local(d))
        .map(|h| h.as_str().to_string())
        .filter(|h| h != handle)
        .collect();
    digits.into_iter().chain(handles).collect()
}

/// The whole numbers in `lo..=hi` that `value` names: `3`, `=3`, `>=3`,
/// `>3`, `<=3` or `<3`. `None` when it is none of those.
fn counts(value: &str, (lo, hi): (u8, u8)) -> Option<Vec<u8>> {
    let (op, number) = [">=", "<=", ">", "<", "="]
        .into_iter()
        .find_map(|op| value.strip_prefix(op).map(|rest| (op, rest)))
        .unwrap_or(("=", value));
    let v: u8 = number.trim().parse().ok()?;
    let keep = |n: &u8| match op {
        ">=" => *n >= v,
        "<=" => *n <= v,
        ">" => *n > v,
        "<" => *n < v,
        _ => *n == v,
    };
    Some((lo..=hi).filter(keep).collect())
}

/// `word` as a handle, when it is one: spelled as one (`email:…`,
/// `slack:T/U`), an email address, or a number with its country code.
pub fn handle_of(word: &str) -> Option<String> {
    let handle = if word.contains(':') {
        Handle::rebuild(word)
    } else if word.contains('@') {
        Handle::email(word)
    } else if word.starts_with('+') {
        Handle::tel(word)
    } else {
        None
    };
    handle.map(|h| h.as_str().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a person said is matched by the rules the index's terms are:
    /// `label:"Away"` finds "Away team" and not "Faraway", `label:away`
    /// finds both, `rating:>=4` finds 4 and 5, a quoted punctuation-only
    /// value only itself.
    #[test]
    fn a_said_value_matches_as_a_term_does() {
        let label = &LABEL;
        let words = value_of(label, "Away", true, "*");
        assert!(words.matches("Away team"));
        assert!(!words.matches("Faraway"));
        let part = value_of(label, "away", false, "*");
        assert!(part.matches("Away team") && part.matches("Faraway"));
        let rating = value_of(&RATING, ">=4", false, "*");
        assert!(rating.matches("4") && rating.matches("5") && !rating.matches("3"));
        assert!(value_of(label, "*", false, "*").matches("anything"));
        assert_eq!(PICK.said, Some(Said::Pick));
        assert!(COMMENT.kinds().is_empty());
    }

    /// `with:` is every person kind, an author by name, and who a
    /// contact's card is about; `from:` is not the card.
    #[test]
    fn with_reads_every_person_kind() {
        let kinds = WITH.kinds();
        assert!(kinds.contains(&Kind::From) && kinds.contains(&Kind::Cc));
        assert!(kinds.contains(&Kind::Author) && kinds.contains(&Kind::About));
        assert!(!FROM.kinds().contains(&Kind::About));
        assert!(!kinds.contains(&Kind::Label) && !kinds.contains(&Kind::Title));
        assert!(kinds.contains(&Kind::Bcc) && kinds.contains(&Kind::Mention));
        assert!(kinds.contains(&Kind::Pictured), "someone in a photo");
        assert!(!kinds.contains(&Kind::Keyword) && !kinds.contains(&Kind::Collection));
        assert_eq!(RECIPIENT.kinds(), [Kind::To, Kind::Cc, Kind::Bcc]);
    }

    #[test]
    fn a_handle_matches_exactly_a_quoted_value_by_its_words_and_anything_else_in_part() {
        let from = &FROM;
        let exact = |v: &[&str], by_name: Option<&str>| TermsValue::Exact {
            values: v.iter().map(|s| s.to_string()).collect(),
            by_name: by_name.map(String::from),
        };
        assert_eq!(
            value_of(from, "Ann@Example.com", false, "*"),
            exact(&["email:ann@example.com", "Ann@Example.com"], None)
        );
        assert_eq!(
            value_of(from, "+1 (202) 555-0101", true, "*"),
            exact(
                &[
                    "tel:+12025550101",
                    "+1 (202) 555-0101",
                    "2025550101",
                    "tel_local:2025550101"
                ],
                None
            )
        );
        assert_eq!(
            value_of(from, "(202) 555-0101", true, "*"),
            TermsValue::Words {
                text: "(202) 555-0101".into(),
                by_name: true,
                digits: Some("2025550101".into()),
            }
        );
        assert_eq!(
            value_of(from, "email:ann@example.com", false, "*"),
            exact(&["email:ann@example.com"], None)
        );
        assert_eq!(
            value_of(from, "Riker", false, "*"),
            TermsValue::Partial {
                text: "Riker".into(),
                by_name: true,
                digits: None,
            }
        );
        assert_eq!(
            value_of(from, "Riker", true, "*"),
            TermsValue::Words {
                text: "Riker".into(),
                by_name: true,
                digits: None,
            }
        );
        assert_eq!(value_of(from, "*", false, "*"), TermsValue::Any);
        assert_eq!(value_of(from, "*", true, "*"), exact(&["*"], Some("*")));
        assert_eq!(
            value_of(from, "contact:c-1", false, "*"),
            TermsValue::Contact("c-1".into())
        );
        assert_eq!(value_of(from, "me", false, "*"), TermsValue::Me);
        assert_eq!(value_of(from, "Me", false, "*"), TermsValue::Me);
        assert_eq!(
            value_of(from, "me", true, "*"),
            TermsValue::Words {
                text: "me".into(),
                by_name: true,
                digits: None,
            },
            "a quoted `me` is the text"
        );
        let label = &LABEL;
        assert_eq!(
            value_of(label, "a@b.c", false, "*"),
            TermsValue::Partial {
                text: "a@b.c".into(),
                by_name: false,
                digits: None,
            },
            "a label is never a person"
        );
        assert_eq!(
            value_of(label, "Work", true, "*"),
            TermsValue::Words {
                text: "Work".into(),
                by_name: false,
                digits: None,
            }
        );
        assert_eq!(
            value_of(label, "me", false, "*"),
            TermsValue::Partial {
                text: "me".into(),
                by_name: false,
                digits: None,
            }
        );
        assert_eq!(
            value_of(label, "contact:c-1", false, "*"),
            TermsValue::Partial {
                text: "contact:c-1".into(),
                by_name: false,
                digits: None,
            }
        );
    }

    /// `rating:>=3` compares, within the one to five stars a rating can
    /// be; a value that is not a comparison is matched as text.
    #[test]
    fn a_rating_compares() {
        let rating = &RATING;
        let exact = |v: &[&str]| TermsValue::Exact {
            values: v.iter().map(|s| s.to_string()).collect(),
            by_name: None,
        };
        for (typed, want) in [
            ("4", exact(&["4"])),
            ("=4", exact(&["4"])),
            (">=3", exact(&["3", "4", "5"])),
            (">3", exact(&["4", "5"])),
            ("<=2", exact(&["1", "2"])),
            ("<2", exact(&["1"])),
            (">5", exact(&[])),
        ] {
            assert_eq!(value_of(rating, typed, false, "*"), want, "{typed}");
        }
        assert_eq!(value_of(rating, "4", true, "*"), exact(&["4"]), "quoted");
        assert_eq!(value_of(rating, "*", false, "*"), TermsValue::Any);
        assert_eq!(
            value_of(rating, "high", false, "*"),
            TermsValue::Partial {
                text: "high".into(),
                by_name: false,
                digits: None,
            }
        );
        assert_eq!(
            value_of(&LABEL, ">=3", false, "*"),
            TermsValue::Partial {
                text: ">=3".into(),
                by_name: false,
                digits: None,
            },
            "only a key of counts compares"
        );
    }

    #[test]
    fn the_photo_keys_read_their_own_kinds() {
        assert_eq!(KEYWORD.kinds(), [Kind::Keyword]);
        assert_eq!(PICTURED.kinds(), [Kind::Pictured]);
        assert_eq!(COLLECTION.kinds(), [Kind::Collection]);
        assert_eq!(TIME_ZONE.kinds(), [Kind::TimeZone]);
    }
}
