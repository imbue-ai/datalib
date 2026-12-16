//! A decision a person's store keeps, and who made it: the person, or an
//! agent on their behalf, whose word waits until a person reviews it.
//! [`DecidedHow`] is the contacts app's links', the Annotations app's
//! annotations' and the problem mutes' answer to who. A store whose rows
//! an agent may propose keeps the whole [`Decision`], as the same columns
//! in the same order (`decision_columns!`), and reads whether one stands
//! with [`Decision::settled`] or, in a statement, [`settled_sql!`].

use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqliteRow;
use sqlx::Row;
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

/// Who decided, why, and whether a person has looked: the columns every
/// row an agent may propose carries. A row embeds it in its table as
/// `#[col(embed = datalib_decision::decision_columns)] decision: Decision`.
/// A person's own word is reviewed as it is made ([`Decision::manual`]),
/// which every table holds it to with a `CHECK`; only an agent's waits
/// with no `reviewed_at_utc`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub decided_how: DecidedHow,
    /// The agent that proposed it, kept when a person confirms it or says
    /// something else.
    pub agent: Option<String>,
    pub reason: Option<String>,
    /// How sure the agent was, 0 to 1.
    pub confidence: Option<f64>,
    /// Which of the agent's runs said so.
    pub run: Option<String>,
    pub decided_at_utc: String,
    pub reviewed_at_utc: Option<String>,
}

impl Decision {
    pub fn manual(now: &str) -> Self {
        Decision {
            decided_how: DecidedHow::Manual,
            agent: None,
            reason: None,
            confidence: None,
            run: None,
            decided_at_utc: now.to_string(),
            reviewed_at_utc: Some(now.to_string()),
        }
    }

    /// Whether it stands: a person has had their say, as its maker or on
    /// an agent's word. One that does not is an agent's suggestion,
    /// waiting for a person, and counts for nothing.
    pub fn settled(&self) -> bool {
        self.reviewed_at_utc.is_some()
    }

    pub fn awaiting(&self) -> bool {
        !self.settled()
    }

    /// Its seven columns of a row a statement read. A `decided_how` this
    /// build cannot name, which a newer build may have written, reads as
    /// an agent's: it waits for a person and counts for nothing.
    pub fn read(row: &SqliteRow) -> Result<Self, sqlx::Error> {
        let how: String = row.try_get("decided_how")?;
        Ok(Decision {
            decided_how: DecidedHow::parse(&how).unwrap_or(DecidedHow::Agent),
            agent: row.try_get("agent")?,
            reason: row.try_get("reason")?,
            confidence: row.try_get("confidence")?,
            run: row.try_get("run")?,
            decided_at_utc: row.try_get("decided_at_utc")?,
            reviewed_at_utc: row.try_get("reviewed_at_utc")?,
        })
    }
}

/// The columns of a [`Decision`], in the order every table stores them,
/// and the `CHECK` that a person's word is reviewed, for
/// `PortableTable`'s `#[col(embed = …)]`: `decision_columns!((cb)
/// { state })` calls `cb! { { state } { columns } { checks } }`. A field
/// of `Decision` this does not list is never stored, which the tests
/// refuse.
#[doc(hidden)]
#[macro_export]
macro_rules! decision_columns {
    (($($callback:tt)*) $state:tt) => {
        $($callback)*! {
            $state
            {
                #[col(sql = "TEXT", enum)]
                pub decided_how: $crate::DecidedHow,
                #[col(sql = "TEXT")]
                pub agent: ::core::option::Option<::std::string::String>,
                #[col(sql = "TEXT")]
                pub reason: ::core::option::Option<::std::string::String>,
                #[col(sql = "REAL")]
                pub confidence: ::core::option::Option<f64>,
                #[col(sql = "TEXT")]
                pub run: ::core::option::Option<::std::string::String>,
                #[col(sql = "TEXT")]
                pub decided_at_utc: ::std::string::String,
                #[col(sql = "TEXT")]
                pub reviewed_at_utc: ::core::option::Option<::std::string::String>,
            }
            {
                "decided_how <> 'manual' OR reviewed_at_utc IS NOT NULL",
            }
        }
    };
}

/// [`Decision::settled`] as SQL text, for `sql!` to take in its
/// `concat!`: `settled_sql!()` for a statement's one table,
/// `settled_sql!("h")` for the table aliased `h`.
#[macro_export]
macro_rules! settled_sql {
    () => {
        "(reviewed_at_utc IS NOT NULL)"
    };
    ($table:literal) => {
        ::core::concat!("(", $table, ".reviewed_at_utc IS NOT NULL)")
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_sql::{test_sql, test_sql_id, Sql};
    use sqlx::Connection;

    fn decision(how: DecidedHow, reviewed: Option<&str>) -> Decision {
        assert!(
            how == DecidedHow::Agent || reviewed.is_some(),
            "a person's word is reviewed"
        );
        Decision {
            decided_how: how,
            agent: (how == DecidedHow::Agent).then(|| "sorter".into()),
            reason: Some("same name".into()),
            confidence: Some(0.9),
            run: Some("r1".into()),
            decided_at_utc: "2364-03-01T09:00:00Z".into(),
            reviewed_at_utc: reviewed.map(str::to_string),
        }
    }

    /// strum writes the stores, serde the wire: two spellings of one value
    /// would read a stored row back as unknown.
    #[test]
    fn strum_and_serde_spell_it_the_same() {
        for &v in DecidedHow::VARIANTS {
            assert_eq!(serde_json::to_value(v).unwrap(), v.as_str());
            assert_eq!(DecidedHow::parse(v.as_str()), Some(v));
        }
    }

    macro_rules! names {
        ({} { $( #[$m:meta] pub $name:ident : $ty:ty, )* } $checks:tt) => {
            [$(stringify!($name)),*]
        };
    }

    /// A field added to `Decision` and not to `decision_columns!` would
    /// never reach a store.
    #[test]
    fn every_field_is_a_column() {
        let mut listed: Vec<&str> = decision_columns!((names) {}).to_vec();
        let value = serde_json::to_value(decision(DecidedHow::Agent, None)).unwrap();
        let mut fields: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        listed.sort();
        fields.sort();
        assert_eq!(listed, fields);
    }

    mod links {
        use super::*;
        use datalib_etl_macros::PortableTable;

        #[derive(Debug, Clone, PartialEq, PortableTable)]
        #[portable_table(table = "links", primary_key = "link_id")]
        pub struct LinkRow {
            #[col(sql = "TEXT")]
            pub link_id: String,
            #[col(embed = crate::decision_columns)]
            pub decision: Decision,
            #[col(sql = "TEXT")]
            pub tz_offset: String,
        }
    }

    /// An embedded `Decision` is its seven columns, in place, and a row
    /// writes them through the generated bind.
    #[tokio::test]
    async fn an_embedded_decision_is_its_columns() {
        use datalib_table::BulkUpsertable;
        assert_eq!(
            links::COLUMNS,
            &[(
                "links",
                &[
                    "link_id",
                    "decided_how",
                    "agent",
                    "reason",
                    "confidence",
                    "run",
                    "decided_at_utc",
                    "reviewed_at_utc",
                    "tz_offset"
                ][..]
            )]
        );
        assert!(
            links::DDL[0].1.contains(
                "decided_how TEXT NOT NULL,\n    agent TEXT,\n    reason TEXT,\n    \
                 confidence REAL,\n    run TEXT,\n    decided_at_utc TEXT NOT NULL,\n    \
                 reviewed_at_utc TEXT,\n    tz_offset TEXT NOT NULL,\n    \
                 PRIMARY KEY (link_id),\n    \
                 CHECK (decided_how <> 'manual' OR reviewed_at_utc IS NOT NULL)"
            ),
            "{}",
            links::DDL[0].1
        );
        let mut db = sqlx::SqliteConnection::connect("sqlite::memory:")
            .await
            .unwrap();
        Sql::dynamic(test_sql_id!(), links::DDL[0].1)
            .query()
            .execute(&mut db)
            .await
            .unwrap();
        let row = links::LinkRow {
            link_id: "riker".into(),
            decision: decision(DecidedHow::Agent, None),
            tz_offset: "+00:00".into(),
        };
        let columns = std::iter::once(links::LinkRow::ID_COLUMN)
            .chain(links::LinkRow::TYPED_COLUMNS.iter().copied())
            .collect::<Vec<_>>();
        let insert = format!(
            "INSERT INTO links ({}) VALUES ({})",
            columns.join(", "),
            vec!["?"; columns.len()].join(", ")
        );
        row.bind_into(Sql::dynamic(test_sql_id!(), insert).query())
            .execute(&mut db)
            .await
            .unwrap();
        let (how, agent, confidence, waiting): (String, Option<String>, Option<f64>, bool) =
            test_sql!(concat!(
                "SELECT decided_how, agent, confidence, NOT ",
                settled_sql!(),
                " FROM links"
            ))
            .query_as()
            .fetch_one(&mut db)
            .await
            .unwrap();
        assert_eq!(
            (how.as_str(), agent.as_deref(), confidence, waiting),
            ("agent", Some("sorter"), Some(0.9), true)
        );

        let unreviewed = test_sql!(
            "INSERT INTO links (link_id, decided_how, decided_at_utc, tz_offset) \
             VALUES ('troi', 'manual', '2364-03-01T09:00:00Z', '+00:00')"
        )
        .query()
        .execute(&mut db)
        .await
        .unwrap_err();
        assert!(
            unreviewed.to_string().contains("CHECK constraint failed"),
            "a person's word with no review is refused: {unreviewed}"
        );
    }

    /// The SQL text answers what [`Decision::settled`] answers for every
    /// decision a table can hold, with and without a table name.
    #[tokio::test]
    async fn settled_sql_agrees_with_settled() {
        let mut db = sqlx::SqliteConnection::connect("sqlite::memory:")
            .await
            .unwrap();
        for (how, reviewed) in [
            (DecidedHow::Manual, Some("2364-03-01T09:00:00Z")),
            (DecidedHow::Agent, None),
            (DecidedHow::Agent, Some("2364-03-02T09:00:00Z")),
        ] {
            let (bare, named, not): (bool, bool, bool) = test_sql!(concat!(
                "SELECT ",
                settled_sql!(),
                ", ",
                settled_sql!("h"),
                ", NOT ",
                settled_sql!(),
                " FROM (SELECT ? AS reviewed_at_utc) h"
            ))
            .query_as()
            .bind(reviewed)
            .fetch_one(&mut db)
            .await
            .unwrap();
            let want = decision(how, reviewed).settled();
            assert_eq!(
                (bare, named, not),
                (want, want, !want),
                "{how:?} {reviewed:?}"
            );
        }
    }
}
