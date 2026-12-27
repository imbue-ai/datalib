//! An index a render reads a raw table by: on a column, or on what a row
//! says some other way, as a field of its JSON or two columns together. A
//! download declares it and a render names it, both from the one constant,
//! so that its expression is written once.

use crate::doltlite_raw::quote_ident;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawIndex {
    pub name: &'static str,
    pub table: &'static str,
    /// SQL in which a column is written `{chat_id}`, and a field of one that
    /// holds JSON `{payload->$.thread.name}`, which is null where the JSON
    /// will not parse: SQLite refuses to store a row its indexes cannot be
    /// worked out for.
    pub on: &'static str,
    unique: bool,
}

impl RawIndex {
    pub const fn new(name: &'static str, table: &'static str, on: &'static str) -> RawIndex {
        RawIndex {
            name,
            table,
            on,
            unique: false,
        }
    }

    /// For the key the source declared on a table the mirror keys on a
    /// stable column (`Z_PK` beside `ZUUID`): the mirror then refuses a
    /// row the source would, and a render joining by it finds one row.
    pub const fn unique(self) -> RawIndex {
        RawIndex {
            unique: true,
            ..self
        }
    }

    pub fn create_sql(&self) -> String {
        format!(
            "CREATE {}INDEX IF NOT EXISTS {} ON {} ({})",
            if self.unique { "UNIQUE " } else { "" },
            quote_ident(self.name),
            quote_ident(self.table),
            sql(self.on, "")
        )
    }
}

/// The SQL of a [`RawIndex::on`], over columns that are called what it says
/// behind `prefix`, as `dolt_diff_<table>` has them. An index answers only
/// for the expression it was made with.
pub fn sql(on: &'static str, prefix: &str) -> String {
    let mut out = String::new();
    for (between, inside) in pieces(on) {
        out.push_str(between);
        let Some(inside) = inside else { continue };
        let column = quote_ident(&format!("{prefix}{}", column_of(inside)));
        out.push_str(&match inside.split_once("->") {
            Some((_, path)) => {
                format!("CASE WHEN json_valid({column}, 10) THEN {column} ->> '{path}' END")
            }
            None => column,
        });
    }
    out
}

/// The columns a [`RawIndex::on`] names.
pub fn columns(on: &'static str) -> impl Iterator<Item = &'static str> {
    pieces(on).filter_map(|(_, inside)| inside.map(column_of))
}

fn column_of(inside: &'static str) -> &'static str {
    inside.split_once("->").map_or(inside, |(column, _)| column)
}

/// Each run of plain SQL and what is in the braces after it.
fn pieces(on: &'static str) -> impl Iterator<Item = (&'static str, Option<&'static str>)> {
    on.split('}').map(|part| match part.split_once('{') {
        Some((between, inside)) => (between, Some(inside)),
        None => (part, None),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expression_is_written_over_the_columns_it_names() {
        const REPLIES: &str = "CASE WHEN {kind} = 'reply' THEN {payload->$.to.id} END";
        assert_eq!(
            sql(REPLIES, "to_"),
            "CASE WHEN \"to_kind\" = 'reply' THEN \
             CASE WHEN json_valid(\"to_payload\", 10) THEN \"to_payload\" ->> '$.to.id' END END"
        );
        assert_eq!(columns(REPLIES).collect::<Vec<_>>(), ["kind", "payload"]);
    }
}
