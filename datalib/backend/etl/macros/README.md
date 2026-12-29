# `datalib-etl-macros` — the derive reference

Four table derives, one per table shape. Each turns a row struct into the
DDL, the column metadata and the write plumbing, so a provider's
`schema_raw.rs` is the struct and its attribute and nothing else. A fifth,
`RawStoreHandle`, is not about tables; it is at the end.

| derive | for |
|---|---|
| `WirePayloadRow` | a wire-payload entity table (id + payload + promoted columns) |
| `RawTable` | the general form: payload-shaped *and* payload-less raw tables |
| `CasEdgeRow` | a per-provider attachment / blob-link edge table |
| `PortableTable` | a flat typed table of our own, in portable SQL |

## Type mapping (`WirePayloadRow`, `RawTable`, `CasEdgeRow`)

| Rust | SQL |
|---|---|
| `String` | `TEXT NOT NULL` |
| `Option<String>` | `TEXT NULL` |
| `i64` | `INTEGER NOT NULL` |
| `Option<i64>` | `INTEGER NULL` |
| `f64` | `REAL NOT NULL` |
| `Option<f64>` | `REAL NULL` |
| `bool` | `INTEGER NOT NULL` (0 or 1) |

Any other field type is a compile error pointing at the field. Add support
here when a new shape comes up; keeping the universe narrow keeps the bind
code straightforward.

## `WirePayloadRow`

`#[wire_payload_row(table = "name")]` is required.

The struct must have **exactly one field of type `WirePayload`** —
path-tolerant, so `WirePayload`, `dr::WirePayload` and
`datalib_etl::doltlite_raw::WirePayload` all match. That field carries the
`id` and `payload` columns; every other field is a promoted column, emitted
into the `CREATE TABLE` in declaration order and bound in the same order.

```rust,ignore
#[derive(WirePayloadRow)]
#[wire_payload_row(table = "chat_items")]
pub struct ChatItemRow {
    pub id_and_payload: WirePayload,
    pub chat_id: String,
    pub author_id: String,
    pub date_sent: i64,
}
```

`ChatItemRow::ddl()` then returns the same SQL a hand-written
`wire_payload_table_ddl("chat_items", &[…])` call would have produced.

`cluster_by = "chat_id"` beside `table` keys the table
`(chat_id, id)` instead of `id`, so one chat's rows sit together in the
file, and `index_ddls()` then returns a unique index on `id`, which the
upsert's `ON CONFLICT(id)` relies on. The column must be a promoted
`String` field (`TEXT NOT NULL`); anything else is a compile error.
Without `cluster_by`, `index_ddls()` is empty.

## `RawTable`

The general form of `WirePayloadRow`: it also covers payload-less tables
(N:M join tables, cursor tables) that `WirePayloadRow` cannot express. The
mode is chosen by whether the struct has a `WirePayload` field.

- **Payload mode** — one `WirePayload` field contributing `id TEXT PRIMARY
  KEY` and the JSONB `payload`; every other field is promoted.
  `PAYLOAD_COLUMN = Some("payload")`.
- **Plain mode** — no payload column. The primary key is the single column
  named by `primary_key` (default `"id"`), which must be `String` or `i64`.
  A join table fits this mode by carrying a synthesized `id` such as
  `"{email_id}#{mailbox_id}"`, so the conflict target stays one column.

Attributes on `#[raw_table(...)]`:

- `table = "name"` — required.
- `primary_key = "col"` — plain mode only; rejected in payload mode, where
  the key is always `id`.
- `index = "name:col1,col2"` — emits `CREATE INDEX IF NOT EXISTS`.
  Repeatable.

Emits `ddl()`, `index_ddls()` and `all_ddl()` (table plus indexes, ready to
splice into a provider's `full_ddl()`), plus the `BulkUpsertable` impl.

```rust,ignore
#[derive(RawTable)]
#[raw_table(table = "email_mailboxes",
            index = "email_mailboxes_by_mailbox:mailbox_id")]
pub struct EmailMailboxRow {
    pub id: String,          // synthesized "{email_id}#{mailbox_id}"
    pub email_id: String,
    pub mailbox_id: String,
}
```

## `CasEdgeRow`

`#[cas_edge_row(table = "name")]` is required. The struct must have
**exactly these four fields, in this order**, the same in every edge
table:

1. `id: String` — synthesized PK, `"{owner_id}#{name}"`
2. `owner_id: String` — the row or folder that owns the file
3. `name: String` — the owner's name for the file, which is its key in
   the blob store's `refs`
4. `blake3: Option<String>` — the CAS hash, NULL until the bytes are stored

```rust,ignore
#[derive(CasEdgeRow)]
#[cas_edge_row(table = "slack_attachments")]
pub struct SlackAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}
```

emits the `BulkUpsertable` impl and the `blob_cas::CasEdgeRow` impl with
the names of the two indexes, `slack_attachments_by_owner_id` and
`slack_attachments_by_name`. The trait supplies the rest from those: the
table DDL, the indexes and the synth-PK recipe. A table nothing looks
up by owner leaves the owner's index out with
`#[cas_edge_row(table = "…", owner_index = false)]`; naming its
`OWNED_BY` then fails to build.

## `PortableTable`

For tables that are not a service's records. Where the three above derive the raw-store wire
shape, this covers flat typed tables whose columns use portable SQL
types (`VARCHAR(n)`, `TEXT`, `INT`, `BIGINT`), with the struct
as the single source of truth the same way `schema_raw.rs` is.

- `#[portable_table(table = "datalib_nodes", primary_key = "uuid")]` — both keys
  required; `primary_key` accepts a comma-separated list for composite keys.
- `index = "name:col1,col2"` inside it — repeatable; emitted as `INDEXES`,
  separate from `DDL`, so each store decides whether to create them. A
  column the table does not have is a compile error.
- `filled_index = "name:col1,col2"` — the same, covering only the rows
  whose first column is not NULL (`WHERE col1 IS NOT NULL`). For a column
  most rows leave empty: the index then costs nothing for those rows, and
  the planner still reads it for a statement that compares the column
  with `=`, `IN` or a range.
- `unique_index = "name:col1,col2"` — the same, refusing two rows that hold
  the same.
- `#[col(sql = "VARCHAR(96)")]` — required on every field. Nullability is
  inferred from the Rust type: `Option<T>` is nullable, anything else gets
  `NOT NULL`.
- A field binds as `String`, `i64`, `f64`, `bool`, an `Option` of the
  first three, or `Vec<u8>` (bytes, for a `BLOB` column).
- `#[col(sql = "VARCHAR(16)", enum)]` — the field is a `Copy` enum (or
  `Option` of one) with `as_str(self) -> &'static str`, the strum shape
  AGENTS.md prescribes for a closed set of strings. It is bound as that
  text; a reader parses it back with the enum's `parse` and never
  compares the column to a literal.
- `#[col(embed = some_crate::its_columns)]` — the field is a struct whose
  columns another crate declares, such as a row's
  `datalib_decision::Decision`. Its columns go in this table where the
  field is, as if written out, and bind as `self.<field>.<column>`. A
  derive sees only its own struct, so it calls `its_columns!`, which that
  crate exports, and that macro calls the derive's second half back with
  the column list, and any `CHECK`s over those columns, which go after
  the primary key. One such field per struct, and not the primary key.
- `#[derived(name = "created_at_utc", sql = "VARCHAR(40)")]` — repeatable, on
  the column it follows. Declares a column that lives in the DB but is
  computed at load time and so is absent from the struct.

The first paragraph of the struct's doc comment, and of each field's, is
emitted as `SAYS`: what the table and the column hold.
[`render_store_tables.md`](../../../../docs/dev/render_store_tables.md) is
generated from those, so write that paragraph for someone who has the store
and not the code, and put what is about the code after it.

Emits module-level `TABLES`, `DDL`, `COLUMNS`, `SAYS` and `INDEXES`, and an enum
naming every column, the derived ones included: `DatalibNode` gets
`DatalibNodeColumn`, with `as_str`, `parse` and `ALL`. Code that picks a
column names it by that enum rather than by a string.

### Searched tables

`search(...)` inside `#[portable_table(...)]` says the search bar reads
the table, and the derive then writes a `datalib_query::table::SearchTable`
for it: the keys and the default order, from the table's own columns. Every column named must exist, or it is a
compile error.

- `search(order = "touched_at_utc desc, uuid desc", ...)` — required: the
  rows' order when nobody asks for one. Its first column is also a
  group's newest row.
- `range = "created_at_utc"` — the stamp `before:` and `after:` compare.

On a `#[col(...)]` or a `#[derived(...)]`:

- `search` (the key is the column's name) or `search = "source"`; with
  `alias = "old_name"` (repeatable) for a spelling people already type,
  and `uuid` when a value may come as `slug-uuid`; and `fold` when a
  value matches whatever its case (`kind:photo` is `kind:Photo`).
  On an `enum` column the key takes only the enum's words
  (`severity:eror` is refused with the list), read off its
  `strum::VariantArray`.
- `sort_by = "created_at_utc"` — sorts and groups by this twin instead.
- `is = "document"` — `is:document` keeps the rows where it is true.
- `read = "CASE WHEN …"` — what the column says of a row, where a row may
  leave it to another table: an expression a grid shows, sorts and groups
  by instead (`Column::value_sql`).

The `BulkUpsertable` impl is **skipped for a composite primary key, and
for an integer one**: `BulkUpsertable` keys on one column by contract
(`ID_COLUMN` is the `ON CONFLICT` target and `id()` returns one `&str`).
`disk_usage` is legitimately keyed on `(path, measured_at_utc)`, and the run
store's `log` on `seq`, an `INTEGER` the store assigns as the rowid.
Such a table still gets its DDL and column metadata; its owner writes
its rows with statements of its own.

## `RawStoreHandle`

Not a table derive. On a struct that holds a store's handles it
implements `datalib_etl::store_handle::RawStoreHandle` by listing every
`SqlitePool` and `BlobCas` field (an `Option` of either included, and a
nested `EntityStore` / `CasEntityStore` contributing its own), in
declaration order, so `close_all` closes every one of them. So a handle that grows a second
pool closes it without anyone editing a list.
