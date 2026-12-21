//! Every key the search bar reads, in one table: the names it is typed by,
//! what it reads, whether its value folds case, and so what values it
//! takes. A term is parsed (`crate::query`), checked against the library
//! (`IndexRepo::read_values`) and suggested (`IndexRepo::key_values`) by
//! its row here and nothing else (docs/dev/search.md §"The keys").

use std::sync::LazyLock;

use datalib_h3::{parse, parse_box, parse_circle};
use datalib_query::table::{Case, Column, SearchKey, SearchTable};
use datalib_schema::datalib_nodes::DatalibNodeColumn;
use datalib_schema::diff_status::DiffStatus;
use datalib_schema::kinds::NodeKey;
use strum::VariantArray;

use crate::kind_columns::{self, KindColumn, KIND_COLUMNS};
use crate::query::{Field, MUTED_WORDS};
use crate::terms_keys::{self as t, Cells, TermsKey};
use crate::under_node::Under;

/// One key: `kind:`, `from:`, `channel:`.
#[derive(Debug)]
pub struct Key<C: 'static> {
    pub key: &'static str,
    /// Other spellings it reads: older keys people have typed and saved.
    pub aliases: &'static [&'static str],
    pub reads: Reads<C>,
    pub case: Case,
    /// The set its values are drawn from, where what it reads does not
    /// say so itself.
    pub closed: Option<Closed>,
}

/// What a key's values are drawn from, where that is not the library.
#[derive(Debug, Clone, Copy)]
pub enum Closed {
    /// A closed list in the code, checked as the query is parsed.
    Words(fn() -> Vec<&'static str>),
    Defined(Defined),
    /// Every id there could be ([`Values::Id`]).
    Id,
}

/// A set read when the search runs, beside the values the library holds:
/// a value in neither is refused, and one in the set that no row holds
/// finds nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Defined {
    /// The kinds `datalib_etl_render` defines, which any library can hold
    /// (`Problem`, `Source`, `Step`, `Heading`, …). No list names every
    /// kind: a source's are in its render crate, which the search does
    /// not link, and Beeper composes its own from what upstream names.
    Kinds,
    /// The config's groups (a source, a comparison, an index).
    Groups,
    /// The config's steps.
    Steps,
    /// Every problem `Reason`. A writer may name its own rule instead,
    /// so the codes are not a closed list.
    Codes,
}

/// The ids of the config's groups and steps, read from `config.toml` by
/// the caller: the index has a node for each only once a sync has run
/// since the config changed, and a source added since is one already.
#[derive(Debug, Clone, Default)]
pub struct Configured {
    pub groups: Vec<String>,
    pub steps: Vec<String>,
}

impl Defined {
    /// The set's values: the build's, or the config's.
    pub fn values(self, configured: &Configured) -> Vec<String> {
        let labels = |kinds: &[datalib_schema::kinds::Kind]| {
            kinds.iter().map(|k| k.label().to_string()).collect()
        };
        match self {
            Defined::Kinds => labels(datalib_etl_render::kinds::ALL),
            Defined::Codes => datalib_schema::problems::Reason::ALL
                .iter()
                .map(|r| r.as_str().to_string())
                .collect(),
            Defined::Groups => configured.groups.clone(),
            Defined::Steps => configured.steps.clone(),
        }
    }
}

/// What a key's term compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reads<C: 'static> {
    /// A column of the table searched, declared on it.
    Column(&'static SearchKey<C>),
    /// The search terms (`crate::terms_keys`).
    Terms(&'static TermsKey),
    /// What only one kind of row has (`crate::kind_columns`).
    OfKind(&'static KindColumn),
    /// A node of the tree and every row under it (`crate::under_node`).
    Under(Under),
    /// The rows directly under a node (`crate::at_node`).
    At,
    /// The problems a person muted.
    Muted,
    Before,
    After,
    /// `is:<word>`: the column the word names is true.
    Is,
    /// How free text is searched (`crate::query::Semantic`).
    Semantic,
}

/// What values a key takes, which is what a value is checked against and
/// what the search bar suggests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Values {
    /// One of these words, checked as the query is parsed.
    Words(Vec<&'static str>),
    /// A time, a box, a node's id or a similarity, read as the query is
    /// parsed.
    Form,
    /// What the library holds: checked, and a folded key's value read as
    /// the spellings held, when the search runs; suggested from the same
    /// rows.
    Held,
    /// What the library holds and a set the build or the config defines.
    Defined(Defined),
    /// One thing's id. One the library does not hold finds nothing: the
    /// Library lists a source, and opens it by its data's id, before a
    /// sync has given the index a node for it.
    Id,
}

impl<C: Column> Key<C> {
    pub fn values(&self) -> Values {
        match self.closed {
            Some(Closed::Words(words)) => return Values::Words(words()),
            Some(Closed::Defined(set)) => return Values::Defined(set),
            Some(Closed::Id) => return Values::Id,
            None => {}
        }
        match self.reads {
            Reads::Column(k) => k.vocabulary.map_or(Values::Held, |w| Values::Words(w())),
            Reads::OfKind(k) => k.vocabulary.map_or(Values::Held, |w| Values::Words(w())),
            Reads::Terms(k) if k.cells != Cells::AsTerm => Values::Form,
            Reads::Terms(_) | Reads::Under(_) => Values::Held,
            Reads::Muted => Values::Words(MUTED_WORDS.to_vec()),
            Reads::Is => Values::Words(flags::<C>().map(|(word, _)| *word).collect()),
            Reads::At | Reads::Before | Reads::After | Reads::Semantic => Values::Form,
        }
    }

    /// The field a term on this key with `value` compares; `None` for
    /// `semantic:`, which is no filter.
    pub fn field(&self, value: &str) -> Option<Field<C>> {
        Some(match self.reads {
            Reads::Column(k) => Field::Column(k),
            Reads::Terms(k) => Field::Terms(k),
            Reads::OfKind(k) => Field::OfKind(k),
            Reads::Under(u) => Field::Under(u),
            Reads::At => Field::At,
            Reads::Muted => Field::Muted,
            Reads::Before => Field::Before,
            Reads::After => Field::After,
            Reads::Is => Field::Is(flags::<C>().find(|(word, _)| *word == value)?.1),
            Reads::Semantic => return None,
        })
    }

    /// A value matched whole against one value a row holds, so a folded
    /// one is read as the spellings held; a terms key matches in part
    /// and folds in its SQL.
    pub fn matches_whole(&self) -> bool {
        matches!(
            self.reads,
            Reads::Column(_) | Reads::OfKind(_) | Reads::Under(_)
        )
    }

    /// `value` as this key reads it, or why it is none of its values, when the query can tell without
    /// the library: a word outside a key's words, or what is not a time, a
    /// box, a node's id. A folded word is given its own spelling.
    pub fn read_value(&self, typed: &str, value: &str) -> Result<String, String> {
        let any = value == crate::db::ANY_VALUE;
        match self.values() {
            // A node is named one way however its uuid, or the link to it,
            // was written.
            Values::Id if self.reads == Reads::Under(Under::Id) => {
                Ok(datalib_uuid_text::at_end(value).unwrap_or_else(|| value.to_string()))
            }
            Values::Held | Values::Defined(_) | Values::Id => Ok(value.to_string()),
            Values::Words(words) => {
                let held = words.iter().find(|w| self.case.same(w, value));
                match held {
                    Some(word) => Ok(word.to_string()),
                    None if any && self.reads != Reads::Is => Ok(value.to_string()),
                    None => Err(format!(
                        "`{typed}:` takes one of {}, not `{value}`",
                        words.join(", ")
                    )),
                }
            }
            Values::Form => match self.reads {
                Reads::Before | Reads::After => {
                    match datalib_time::normalize_user_time_to_utc(value) {
                        Some(_) => Ok(value.to_string()),
                        None => Err(format!(
                            "`{typed}:{value}` is not a time the search can read; write a day \
                             (`2026-11-01`, `2026/11/01`, `\"April 3, 2026\"`), a month or a \
                             year (`2026-11`, `2026`), a time \
                             (`2026-11-01T09:00`), or an offset from now (`-30d`, `-12h`, `-2w`)"
                        )),
                    }
                }
                Reads::Terms(k) => {
                    let (read, form) = match k.cells {
                        Cells::Inside => (
                            parse(value).is_some(),
                            "an H3 cell at any resolution, 15 hex digits \
                             (`{typed}:8a1fb46622dffff`)",
                        ),
                        Cells::Circle => (
                            parse_circle(value).is_some(),
                            "a point and a radius as lat,lng,radius in degrees and \
                             `m` or `km` (`{typed}:51.5,-0.12,2km`), or an H3 cell and a \
                             radius (`{typed}:8a1fb46622dffff,500m`)",
                        ),
                        Cells::Box => (
                            parse_box(value).is_some(),
                            "a box as west,south,east,north in degrees \
                             (`{typed}:-122.52,37.70,-122.35,37.83`)",
                        ),
                        Cells::AsTerm => (true, ""),
                    };
                    match read {
                        true => Ok(value.to_string()),
                        false => Err(format!(
                            "`{typed}:` takes {}, not `{value}`",
                            form.replace("{typed}", typed)
                        )),
                    }
                }
                Reads::At => datalib_uuid_text::at_end(value).ok_or_else(|| {
                    format!("`at:` takes a place by its id, not `{value}`; a source is `source:`")
                }),
                Reads::Column(_)
                | Reads::OfKind(_)
                | Reads::Under(_)
                | Reads::Muted
                | Reads::Is
                | Reads::Semantic => Ok(value.to_string()),
            },
        }
    }
}

fn flags<C: Column>() -> impl Iterator<Item = &'static (&'static str, C)> {
    <C::Table as SearchTable>::FLAGS.iter()
}

/// The keys of one search.
#[derive(Debug)]
pub struct Keys<C: 'static>(Vec<Key<C>>);

impl<C: Column> Keys<C> {
    /// A table's own keys: its columns', the stamps and the flags where
    /// it has them, and how free text is searched.
    pub fn of_table() -> Self {
        let table = |reads, key, aliases| Key {
            key,
            aliases,
            reads,
            case: Case::Folded,
            closed: None,
        };
        let mut keys: Vec<Key<C>> = <C::Table as SearchTable>::KEYS
            .iter()
            .map(|k| Key {
                key: k.key,
                aliases: k.aliases,
                reads: Reads::Column(k),
                case: k.case,
                closed: None,
            })
            .collect();
        if <C::Table as SearchTable>::RANGE.is_some() {
            keys.push(table(Reads::Before, "before", &[]));
            // `since:` is `after:`, in the word a source's window uses.
            keys.push(table(Reads::After, "after", &["since"]));
        }
        if !<C::Table as SearchTable>::FLAGS.is_empty() {
            keys.push(table(Reads::Is, "is", &[]));
        }
        keys.push(table(Reads::Semantic, "semantic", &[]));
        Keys(keys)
    }

    /// [`Self::of_table`], and the grid index's: the search terms, the
    /// tree, what only one kind of row has, and what a person muted.
    fn with_the_index() -> Self {
        let mut keys = Self::of_table().0;
        let folded = |key, aliases, reads| Key {
            key,
            aliases,
            reads,
            case: Case::Folded,
            closed: None,
        };
        let terms = |key, aliases, k| folded(key, aliases, Reads::Terms(k));
        keys.extend([
            terms("from", &["author"][..], &t::FROM),
            terms("to", &[], &t::TO),
            terms("cc", &[], &t::CC),
            terms("bcc", &[], &t::BCC),
            terms("recipient", &[], &t::RECIPIENT),
            terms("mention", &[], &t::MENTION),
            terms("with", &["involves"], &t::WITH),
            // `in:` is Gmail's spelling (`in:sent`, `in:inbox`); a mailbox
            // is a label here, and so is a label a person made.
            terms("label", &["in"], &t::LABEL),
            terms("h3", &[], &t::H3),
            terms("near", &[], &t::NEAR),
            terms("bbox", &[], &t::BBOX),
            terms("keyword", &["tag"], &t::KEYWORD),
            terms("pictured", &[], &t::PICTURED),
            terms("rating", &[], &t::RATING),
            terms("pick", &[], &t::PICK),
            terms("comment", &[], &t::COMMENT),
            terms("collection", &["album"], &t::COLLECTION),
            terms("camera", &[], &t::CAMERA),
            terms("lens", &[], &t::LENS),
            terms("time_zone", &[], &t::TIME_ZONE),
        ]);
        keys.push(Key {
            key: crate::query::AT,
            aliases: &[],
            reads: Reads::At,
            case: Case::Exact,
            closed: None,
        });
        keys.extend(
            KIND_COLUMNS
                .iter()
                .map(|k| folded(k.key, &[], Reads::OfKind(k))),
        );
        keys.push(folded(crate::query::MUTED, &[], Reads::Muted));
        keys.push(Key {
            key: "under",
            aliases: &[],
            reads: Reads::Under(Under::Id),
            case: Case::Exact,
            closed: None,
        });
        keys.push(folded("subject", &[], Reads::Under(Under::Subject)));
        keys.extend(
            NodeKey::VARIANTS
                .iter()
                .map(|k| folded(k.as_str(), &[], Reads::Under(Under::Key(*k)))),
        );
        Keys(keys)
    }

    /// The key a person typed, by its name or an alias.
    pub fn find(&self, typed: &str) -> Option<&Key<C>> {
        self.0
            .iter()
            .find(|k| k.key == typed || k.aliases.contains(&typed))
    }

    pub fn iter(&self) -> impl Iterator<Item = &Key<C>> {
        self.0.iter()
    }

    /// Why `typed:` is no key here, naming the ones there are.
    pub fn unknown(&self, typed: &str) -> String {
        let known: Vec<&str> = self.0.iter().map(|k| k.key).collect();
        format!(
            "`{typed}:` is not something the search can filter on; try one of {}",
            known.join(", ")
        )
    }
}

impl Keys<DatalibNodeColumn> {
    /// [`Self::with_the_index`], each key given the set the build or the
    /// config defines for it.
    fn of_the_grid() -> Self {
        use DatalibNodeColumn as G;
        let mut keys = Self::with_the_index();
        for k in &mut keys.0 {
            k.closed = match k.reads {
                Reads::Column(c) if c.column == G::Kind => Some(Closed::Defined(Defined::Kinds)),
                Reads::Column(c) if c.column == G::SourceId => {
                    Some(Closed::Defined(Defined::Groups))
                }
                Reads::Column(c) if c.column == G::DiffStatus => Some(Closed::Words(changes)),
                Reads::Column(c) if c.column == G::UpstreamId => Some(Closed::Id),
                Reads::Under(Under::Id) => Some(Closed::Id),
                Reads::OfKind(c) if *c == kind_columns::STEP => {
                    Some(Closed::Defined(Defined::Steps))
                }
                Reads::OfKind(c) if *c == kind_columns::CODE => {
                    Some(Closed::Defined(Defined::Codes))
                }
                _ => None,
            };
        }
        keys
    }
}

fn changes() -> Vec<&'static str> {
    DiffStatus::VARIANTS.iter().map(|s| s.as_str()).collect()
}

static GRID: LazyLock<Keys<DatalibNodeColumn>> = LazyLock::new(Keys::of_the_grid);

/// The grid's keys: `datalib_nodes`' own, and the grid index's.
pub fn grid() -> &'static Keys<DatalibNodeColumn> {
    &GRID
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(typed: &str) -> &'static str {
        grid().find(typed).map_or("", |k| k.key)
    }

    #[test]
    fn every_name_and_alias_is_one_key() {
        let mut seen: Vec<&str> = Vec::new();
        for k in grid().iter() {
            for name in std::iter::once(&k.key).chain(k.aliases) {
                assert!(!seen.contains(name), "{name} is two keys");
                seen.push(name);
            }
        }
    }

    #[test]
    fn the_old_spellings_are_their_keys_now() {
        for (typed, now) in [
            ("author", "from"),
            ("involves", "with"),
            ("in", "label"),
            ("tag", "keyword"),
            ("album", "collection"),
            ("since", "after"),
        ] {
            assert_eq!(key(typed), now, "{typed}");
        }
        assert_eq!(key("author_handle"), "");
        assert_eq!(key("channel"), "channel");
    }

    /// `kind:`, `source:` and a node's name fold; an id never does.
    #[test]
    fn each_key_says_whether_it_folds() {
        let case = |typed: &str| grid().find(typed).unwrap().case;
        for folded in [
            "kind", "source", "change", "from", "channel", "subject", "code",
        ] {
            assert_eq!(case(folded), Case::Folded, "{folded}");
        }
        for exact in ["id", "under", "at"] {
            assert_eq!(case(exact), Case::Exact, "{exact}");
        }
    }

    #[test]
    fn a_folded_word_is_read_as_its_own_spelling() {
        let read = |typed: &str, value: &str| grid().find(typed).unwrap().read_value(typed, value);
        assert_eq!(read("severity", "Error"), Ok("error".to_string()));
        assert_eq!(read("muted", "YES"), Ok("yes".to_string()));
        assert_eq!(read("is", "Document"), Ok("document".to_string()));
        assert!(read("severity", "eror").is_err());
        assert!(read("is", "*").is_err());
        assert_eq!(read("severity", "*"), Ok("*".to_string()));
    }
}
