//! Who decided something a person's store keeps: the person, or an agent
//! on their behalf, whose word waits for the person where the store says
//! so. The contacts app's links, the Annotations app's annotations and
//! the problem mutes all store it, spelled the same. Where a store also
//! keeps when a person reviewed the row, [`settled`] and [`settled_sql!`]
//! say whether it stands.

use serde::{Deserialize, Serialize};
use strum::{EnumString, IntoStaticStr, VariantArray};

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum DecidedHow {
    Manual,
    Agent,
}

impl DecidedHow {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

/// Whether a stored decision stands: a person's word, or an agent's a
/// person has had their say on. One that does not is an agent's
/// suggestion, waiting for a person, and counts for nothing.
pub fn settled(how: DecidedHow, reviewed: bool) -> bool {
    how == DecidedHow::Manual || reviewed
}

/// [`settled`] as SQL text over a row's `decided_how` and
/// `reviewed_at_utc`, for `sql!` to take in its `concat!`:
/// `settled_sql!()` for a statement's one table, `settled_sql!("h")` for
/// the table aliased `h`. A literal rather than a bound value, so a
/// statement takes it without a bind in the right place; the tests hold
/// it to [`settled`].
#[macro_export]
macro_rules! settled_sql {
    () => {
        "(decided_how = 'manual' OR reviewed_at_utc IS NOT NULL)"
    };
    ($table:literal) => {
        ::core::concat!(
            "(",
            $table,
            ".decided_how = 'manual' OR ",
            $table,
            ".reviewed_at_utc IS NOT NULL)"
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_sql::test_sql;

    /// strum writes the stores, serde the wire: two spellings of one value
    /// would read a stored row back as unknown.
    #[test]
    fn strum_and_serde_spell_it_the_same() {
        for &v in DecidedHow::VARIANTS {
            assert_eq!(serde_json::to_value(v).unwrap(), v.as_str());
            assert_eq!(DecidedHow::parse(v.as_str()), Some(v));
        }
    }

    /// The SQL text answers what [`settled`] answers, for every value, with
    /// and without a table name.
    #[tokio::test]
    async fn settled_sql_agrees_with_settled() {
        use sqlx::Connection;
        let mut db = sqlx::SqliteConnection::connect("sqlite::memory:")
            .await
            .unwrap();
        for &how in DecidedHow::VARIANTS {
            for reviewed in [None, Some("2364-03-01T09:00:00Z")] {
                let (bare, named, not): (bool, bool, bool) = test_sql!(concat!(
                    "SELECT ",
                    settled_sql!(),
                    ", ",
                    settled_sql!("h"),
                    ", NOT ",
                    settled_sql!(),
                    " FROM (SELECT ? AS decided_how, ? AS reviewed_at_utc) h"
                ))
                .query_as()
                .bind(how.as_str())
                .bind(reviewed)
                .fetch_one(&mut db)
                .await
                .unwrap();
                let want = settled(how, reviewed.is_some());
                assert_eq!(
                    (bare, named, not),
                    (want, want, !want),
                    "{how:?} {reviewed:?}"
                );
            }
        }
    }
}
