// What a render store keeps of a source that is a list of functions
// (`etl/organize`, whose README says how these are used): which functions
// made it, what each read, and what is still to be run. That crate alone
// writes them. A module each, since `PortableTable` names its output after
// nothing but the module it is in.

/// Each of these tables' `CREATE TABLE`, then the indexes over them.
pub fn ddl() -> impl Iterator<Item = &'static str> {
    let tables = [
        raw_cursor::DDL,
        functions::DDL,
        nodes::DDL,
        owed::DDL,
        reads::DDL,
        problems::DDL,
    ];
    let indexes = [
        nodes::INDEXES,
        owed::INDEXES,
        reads::INDEXES,
        problems::INDEXES,
    ];
    let each = tables.into_iter().chain(indexes).flatten();
    each.map(|(_, ddl)| *ddl)
}

pub mod raw_cursor {
    use datalib_etl_macros::PortableTable;

    /// The raw store this one is made from, and how far it has followed it.
    /// One row. Every raw table that `organize_functions` and
    /// `organize_reads` name is there.
    #[derive(PortableTable)]
    #[portable_table(table = "organize_raw_cursor", primary_key = "id")]
    pub struct RawCursorRow {
        /// Always 1.
        #[col(sql = "INTEGER")]
        pub id: i64,
        /// The raw store's file, from the library's folder. Made from any
        /// other, everything is made again.
        #[col(sql = "TEXT")]
        pub raw_store: String,
        /// The commit of the raw store that `organize_owed` was worked out
        /// for.
        #[col(sql = "TEXT")]
        pub raw_commit: String,
        /// A hash of all the raw store held at that commit.
        #[col(sql = "TEXT")]
        pub raw_tree: String,
        /// All else that decides what this store holds, as JSON: the version
        /// of the code, its settings, and how each raw table was declared.
        /// When it changes, everything is made again.
        #[col(sql = "TEXT")]
        pub stamp: String,
    }
}

pub mod functions {
    use datalib_etl_macros::PortableTable;

    /// The functions that turn raw rows into nodes. Each is run once for each
    /// of its units: a unit is a distinct value of the column `column_name` of the
    /// table `table_name`. So the rows a node is of are those of `table_name` whose `column_name`
    /// is the node's `organize_nodes.unit`. One row for each column a
    /// function's units come from. When they change, everything is made
    /// again.
    #[derive(PortableTable)]
    #[portable_table(
        table = "organize_functions",
        primary_key = "function, table_name, column_name"
    )]
    pub struct FunctionRow {
        /// The function's name.
        #[col(sql = "TEXT")]
        pub function: String,
        /// The table its units are named in: one of this store where the name
        /// starts with `organize_`, else one of the raw store. Empty for a
        /// function that is always run just once.
        #[col(sql = "TEXT")]
        pub table_name: String,
        /// The column of `table_name` that holds them, or an index of it whose expression
        /// gives them, which is in the `sqlite_master` of the store it is in; where `table_name` is empty, the one
        /// unit itself.
        #[col(sql = "TEXT")]
        pub column_name: String,
        /// The order they are run in, from 0.
        #[col(sql = "INTEGER")]
        pub position: i64,
        /// The table of this store it writes rows to, for the functions after
        /// it. NULL for one that makes only nodes.
        #[col(sql = "TEXT")]
        pub writes: Option<String>,
    }
}

pub mod nodes {
    use datalib_etl_macros::PortableTable;

    /// What each node was made from. To go back to its raw row, look its `function`
    /// up in `organize_functions`. What else went into it is in
    /// `organize_reads`, under the same `function` and `unit`. A node that is a
    /// problem is not here: `problem_nodes` says what it is about, and
    /// `organize_problems` which unit found it, if one did.
    #[derive(PortableTable)]
    #[portable_table(
        table = "organize_nodes",
        primary_key = "uuid",
        index = "organize_nodes_by_unit:function,unit"
    )]
    pub struct NodeRow {
        /// The node, a `datalib_nodes.uuid`.
        #[col(sql = "TEXT")]
        pub uuid: String,
        /// The function that made it.
        #[col(sql = "TEXT")]
        pub function: String,
        /// The unit it was made for.
        #[col(sql = "TEXT")]
        pub unit: String,
    }
}

pub mod owed {
    use datalib_etl_macros::PortableTable;

    /// The units still to be run. Empty when the store is up to date.
    #[derive(PortableTable)]
    #[portable_table(
        table = "organize_owed",
        primary_key = "nth",
        unique_index = "organize_owed_by_unit:function,unit",
        index = "organize_owed_in_turn:function,nth"
    )]
    pub struct OwedRow {
        /// Its place in the queue. The units a raw table names are put in it
        /// in the order that table is stored, so those run together are read
        /// and written together.
        #[col(sql = "INTEGER")]
        pub nth: i64,
        /// The function.
        #[col(sql = "TEXT")]
        pub function: String,
        /// The unit.
        #[col(sql = "TEXT")]
        pub unit: String,
    }
}

pub mod reads {
    use datalib_etl_macros::PortableTable;

    /// What each unit looked up besides the rows that name it, which
    /// `organize_functions` says how to find: the rows of `table_name` whose `column_name`
    /// is `value`, whether or not there were any. When such a row changes,
    /// the unit is run again.
    #[derive(PortableTable)]
    #[portable_table(
        table = "organize_reads",
        primary_key = "function, unit, table_name, column_name, value",
        index = "organize_reads_by_row:table_name,column_name,value"
    )]
    pub struct ReadRow {
        /// The function.
        #[col(sql = "TEXT")]
        pub function: String,
        /// The unit.
        #[col(sql = "TEXT")]
        pub unit: String,
        /// The table: one of this store where the name starts with
        /// `organize_` or is `datalib_nodes`, else one of the raw store. For
        /// `datalib_nodes` and `document_uuid`, the unit read only what the
        /// document's other nodes add up to: how many, from when to when,
        /// who, how it starts.
        #[col(sql = "TEXT")]
        pub table_name: String,
        /// The column, or the index of a raw table, or `*` where the unit read the whole table.
        #[col(sql = "TEXT")]
        pub column_name: String,
        /// The value looked for; empty where `column_name` is `*`.
        #[col(sql = "TEXT")]
        pub value: String,
    }
}

pub mod problems {
    use datalib_etl_macros::PortableTable;

    /// What each unit found wrong. Each is a node too, in `problem_nodes`.
    #[derive(PortableTable)]
    #[portable_table(
        table = "organize_problems",
        primary_key = "function, unit, problem_uuid",
        index = "organize_problems_by_scope:scope_key"
    )]
    pub struct UnitProblemRow {
        /// The function.
        #[col(sql = "TEXT")]
        pub function: String,
        /// The unit.
        #[col(sql = "TEXT")]
        pub unit: String,
        /// The problem's id.
        #[col(sql = "TEXT")]
        pub problem_uuid: String,
        /// What it was found in, as `problem_nodes.scope_key`: a node's uuid,
        /// or a raw row as `<table>:<id>`.
        #[col(sql = "TEXT")]
        pub scope_key: String,
        /// The problem, as JSON.
        #[col(sql = "TEXT")]
        pub problem: String,
    }
}

pub mod shape {
    use datalib_etl_macros::PortableTable;

    /// How the tables named `organize_…` were declared. One row.
    #[derive(PortableTable)]
    #[portable_table(table = "organize_shape", primary_key = "ddl")]
    pub struct ShapeRow {
        /// The declarations. When a version of Datalib has others, it makes
        /// the tables again.
        #[col(sql = "TEXT")]
        pub ddl: String,
    }
}
