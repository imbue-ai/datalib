//! Proc-macros for the datalib ETL crates.
//!
//! Four table derives, one per table shape, so a provider's
//! `schema_raw.rs` is its row structs and nothing else — plus
//! `RawStoreHandle`, which reads a store handle's fields so that closing
//! every pool it opened is not something anyone has to remember. Required
//! struct shapes, attributes and the Rust→SQL type mapping are in this
//! crate's README.

mod portable_search;

use portable_search::{ColSearch, TableSearch};
use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{
    parse_macro_input, Attribute, Data, DataStruct, DeriveInput, Field, Fields, GenericArgument,
    Ident, LitStr, PathArguments, Type, TypePath,
};

#[proc_macro_derive(WirePayloadRow, attributes(wire_payload_row))]
pub fn derive_wire_payload_row(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand(input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn expand(input: DeriveInput) -> syn::Result<TokenStream2> {
    let struct_name = input.ident.clone();
    let (table, cluster_by) = parse_table_attr(&input.attrs, &struct_name)?;
    let fields = collect_named_fields(&input)?;
    let (id_and_payload_ident, promoted) = split_id_and_payload(&fields, &struct_name)?;

    // DDL: build the promoted-columns slice the existing
    // `wire_payload_table_ddl` helper expects. Column names are aligned
    // to a uniform width, the style of a hand-written DDL. Shared with
    // `RawTable` payload mode.
    let ddl_literals = promoted_decl_literals(&promoted);
    let table_lit = LitStr::new(&table, proc_macro2::Span::call_site());
    let ddl_and_indexes = match &cluster_by {
        None => quote! {
            fn ddl() -> ::std::string::String {
                ::datalib_etl::doltlite_raw::wire_payload_table_ddl(
                    #table_lit,
                    &[#(#ddl_literals),*],
                )
            }
        },
        Some(column) => {
            let leads = promoted
                .iter()
                .find(|p| *p.name == column.value())
                .ok_or_else(|| {
                    syn::Error::new_spanned(column, "`cluster_by` must name a promoted column")
                })?;
            if !matches!(leads.kind, PromotedKind::TextNotNull) {
                return Err(syn::Error::new_spanned(
                    column,
                    "`cluster_by` must name a `String` column: it leads the primary key",
                ));
            }
            quote! {
                fn ddl() -> ::std::string::String {
                    ::datalib_etl::doltlite_raw::wire_payload_clustered_table_ddl(
                        #table_lit,
                        &[#(#ddl_literals),*],
                        #column,
                    )
                }

                fn index_ddls() -> ::std::vec::Vec<::std::string::String> {
                    ::std::vec![::datalib_etl::doltlite_raw::wire_payload_id_index_ddl(#table_lit)]
                }
            }
        }
    };

    // BulkUpsertable typed columns: promoted columns only.
    // (`payload` goes in PAYLOAD_COLUMN; `id` is the PK and bound
    // separately.)
    let typed_col_names: Vec<LitStr> = promoted
        .iter()
        .map(|p| LitStr::new(&p.name.to_string(), proc_macro2::Span::call_site()))
        .collect();

    // bind_into binds in INSERT column order: id_and_payload.id, then
    // each promoted column, then id_and_payload.payload.
    let promoted_binds: Vec<TokenStream2> = promoted.iter().map(|p| p.bind_expr()).collect();

    Ok(quote! {
        impl ::datalib_etl::doltlite_raw::WirePayloadRow for #struct_name {
            #ddl_and_indexes
        }

        impl ::datalib_etl::bulk::BulkUpsertable for #struct_name {
            const TABLE: &'static str = #table_lit;
            const TYPED_COLUMNS: &'static [&'static str] = &[#(#typed_col_names),*];

            fn id(&self) -> &str {
                &self.#id_and_payload_ident.id
            }

            fn bind_into<'q>(
                &'q self,
                q: ::sqlx::query::Query<
                    'q,
                    ::sqlx::Sqlite,
                    ::sqlx::sqlite::SqliteArguments,
                >,
            ) -> ::sqlx::query::Query<
                'q,
                ::sqlx::Sqlite,
                ::sqlx::sqlite::SqliteArguments,
            > {
                q.bind(&self.#id_and_payload_ident.id)
                    #(.bind(#promoted_binds))*
                    .bind(&self.#id_and_payload_ident.payload)
            }
        }
    })
}

// Attribute parsing

fn parse_table_attr(
    attrs: &[Attribute],
    struct_name: &Ident,
) -> syn::Result<(String, Option<LitStr>)> {
    for attr in attrs {
        if !attr.path().is_ident("wire_payload_row") {
            continue;
        }
        let mut table: Option<String> = None;
        let mut cluster_by: Option<LitStr> = None;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("table") {
                let lit: LitStr = meta.value()?.parse()?;
                table = Some(lit.value());
                Ok(())
            } else if meta.path.is_ident("cluster_by") {
                cluster_by = Some(meta.value()?.parse()?);
                Ok(())
            } else {
                Err(meta.error(
                    "unknown #[wire_payload_row(...)] key; supported keys: `table`, `cluster_by`",
                ))
            }
        })?;
        let table = table.ok_or_else(|| {
            syn::Error::new_spanned(attr, "#[wire_payload_row(table = \"...\")] is required")
        })?;
        return Ok((table, cluster_by));
    }
    Err(syn::Error::new_spanned(
        struct_name,
        "#[derive(WirePayloadRow)] requires #[wire_payload_row(table = \"…\")]",
    ))
}

/// Implement `datalib_etl::store_handle::RawStoreHandle` by reading the
/// struct's fields: every `SqlitePool` and every `BlobCas`, in declaration
/// order, and nothing else; a `BlobCas` is closed but never committed. A
/// field that is itself a handle (`EntityStore`, `CasEntityStore`)
/// contributes every pool it reports.
///
/// The point is exhaustiveness. A handle that grows a second store is the
/// shape that has already gone wrong here — `RawStoreSession::finish`
/// named its entity pool directly and left the blob CAS open — and a
/// hand-written list is exactly where that recurs. Matching is on the
/// trailing path segment, as `WirePayloadRow` does, so `SqlitePool`,
/// `sqlx::SqlitePool` and `Option<BlobCas>` all resolve.
#[proc_macro_derive(RawStoreHandle)]
pub fn derive_raw_store_handle(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_raw_store_handle(input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// How a field contributes pools, or `None` when it is not a store.
enum StoreField {
    Pool,
    Cas,
    OptionalPool,
    OptionalCas,
    /// A handle that is itself a `RawStoreHandle`: `datalib_etl`'s
    /// `EntityStore` or `CasEntityStore`, which a provider's `RawDb` wraps.
    Nested,
}

fn classify_store_field(ty: &Type) -> Option<StoreField> {
    let Type::Path(TypePath { path, .. }) = ty else {
        return None;
    };
    let seg = path.segments.last()?;
    match seg.ident.to_string().as_str() {
        "SqlitePool" => Some(StoreField::Pool),
        "BlobCas" => Some(StoreField::Cas),
        "EntityStore" | "CasEntityStore" => Some(StoreField::Nested),
        "Option" => {
            let PathArguments::AngleBracketed(args) = &seg.arguments else {
                return None;
            };
            let GenericArgument::Type(inner) = args.args.first()? else {
                return None;
            };
            match classify_store_field(inner)? {
                StoreField::Pool => Some(StoreField::OptionalPool),
                StoreField::Cas => Some(StoreField::OptionalCas),
                _ => None,
            }
        }
        _ => None,
    }
}

fn expand_raw_store_handle(input: DeriveInput) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    let fields = collect_named_fields(&input)?;
    let mut pushes: Vec<TokenStream2> = Vec::new();
    let mut versioned: Vec<TokenStream2> = Vec::new();
    for f in &fields {
        let ident = f.ident.as_ref().expect("named field");
        match classify_store_field(&f.ty) {
            Some(StoreField::Pool) => {
                pushes.push(quote! { out.push(&self.#ident); });
                versioned.push(quote! { out.push(&self.#ident); });
            }
            Some(StoreField::Cas) => pushes.push(quote! { out.push(self.#ident.pool()); }),
            Some(StoreField::OptionalPool) => {
                let push = quote! { if let Some(p) = self.#ident.as_ref() { out.push(p); } };
                pushes.push(push.clone());
                versioned.push(push);
            }
            Some(StoreField::OptionalCas) => pushes.push(quote! {
                if let Some(c) = self.#ident.as_ref() { out.push(c.pool()); }
            }),
            Some(StoreField::Nested) => {
                pushes.push(quote! {
                    out.extend(::datalib_etl::store_handle::RawStoreHandle::pools(&self.#ident));
                });
                versioned.push(quote! {
                    out.extend(::datalib_etl::store_handle::RawStoreHandle::versioned_pools(&self.#ident));
                });
            }
            None => {}
        }
    }
    if pushes.is_empty() {
        return Err(syn::Error::new_spanned(
            name,
            "#[derive(RawStoreHandle)] found no store field; add a SqlitePool, BlobCas \
             or EntityStore, or drop the derive",
        ));
    }
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::datalib_etl::store_handle::RawStoreHandle
            for #name #ty_generics #where_clause
        {
            fn pools(&self) -> ::std::vec::Vec<&::sqlx::sqlite::SqlitePool> {
                let mut out = ::std::vec::Vec::new();
                #(#pushes)*
                out
            }

            fn versioned_pools(&self) -> ::std::vec::Vec<&::sqlx::sqlite::SqlitePool> {
                #[allow(unused_mut)]
                let mut out = ::std::vec::Vec::new();
                #(#versioned)*
                out
            }
        }
    })
}

// Field walking

fn collect_named_fields(input: &DeriveInput) -> syn::Result<Vec<&Field>> {
    let Data::Struct(DataStruct { fields, .. }) = &input.data else {
        return Err(syn::Error::new_spanned(
            &input.ident,
            "WirePayloadRow can only be derived on structs",
        ));
    };
    let Fields::Named(named) = fields else {
        return Err(syn::Error::new_spanned(
            fields,
            "WirePayloadRow requires a struct with named fields",
        ));
    };
    Ok(named.named.iter().collect())
}

/// Identify the single `WirePayload` field (by trailing
/// path segment, so it doesn't matter whether the user wrote
/// `WirePayload`, `dr::WirePayload`, or the full path).
/// Every other field becomes a promoted column.
fn split_id_and_payload<'a>(
    fields: &[&'a Field],
    struct_name: &Ident,
) -> syn::Result<(&'a Ident, Vec<PromotedField<'a>>)> {
    let mut id_and_payload: Option<&Ident> = None;
    let mut promoted: Vec<PromotedField<'a>> = Vec::new();
    for f in fields {
        let ident = f.ident.as_ref().expect("named field");
        if is_wire_payload(&f.ty) {
            if id_and_payload.is_some() {
                return Err(syn::Error::new_spanned(
                    f,
                    "duplicate WirePayload field; exactly one is allowed",
                ));
            }
            id_and_payload = Some(ident);
        } else {
            promoted.push(PromotedField::from_field(f)?);
        }
    }
    id_and_payload.map(|t| (t, promoted)).ok_or_else(|| {
        syn::Error::new_spanned(
            struct_name,
            "no WirePayload field; add one named field of type WirePayload",
        )
    })
}

fn is_wire_payload(ty: &Type) -> bool {
    let Type::Path(TypePath { path, .. }) = ty else {
        return false;
    };
    path.segments
        .last()
        .map(|seg| seg.ident == "WirePayload")
        .unwrap_or(false)
}

// Promoted-column type mapping

#[derive(Debug, Clone, Copy)]
enum PromotedKind {
    TextNotNull,
    TextNullable,
    IntegerNotNull,
    IntegerNullable,
    RealNotNull,
    RealNullable,
    /// `bool`. SQLite has no boolean type, so the column is an INTEGER
    /// holding 0 or 1, which is also what sqlx binds a `bool` as.
    BoolNotNull,
}

impl PromotedKind {
    fn sql_type(self) -> &'static str {
        match self {
            PromotedKind::TextNotNull => "TEXT NOT NULL",
            PromotedKind::TextNullable => "TEXT NULL",
            PromotedKind::IntegerNotNull => "INTEGER NOT NULL",
            PromotedKind::IntegerNullable => "INTEGER NULL",
            PromotedKind::RealNotNull => "REAL NOT NULL",
            PromotedKind::RealNullable => "REAL NULL",
            PromotedKind::BoolNotNull => "INTEGER NOT NULL",
        }
    }
}

struct PromotedField<'a> {
    name: &'a Ident,
    kind: PromotedKind,
    sql_type: &'static str,
}

impl<'a> PromotedField<'a> {
    fn from_field(f: &'a Field) -> syn::Result<Self> {
        let kind = classify(&f.ty).ok_or_else(|| {
            syn::Error::new_spanned(
                &f.ty,
                "unsupported field type for #[derive(WirePayloadRow)]; \
                 supported types: String, Option<String>, i64, Option<i64>, \
                 f64, Option<f64>, bool",
            )
        })?;
        Ok(Self {
            name: f.ident.as_ref().expect("named field"),
            kind,
            sql_type: kind.sql_type(),
        })
    }

    /// Emit the right `.bind(...)` argument expression for this field.
    /// sqlx wants `&String` for non-null TEXT, `Option<&str>` for
    /// nullable TEXT (use `.as_deref()`), and bare `i64` /
    /// `Option<i64>` by value for INTEGER columns, and the same
    /// by-value treatment for `f64` / `Option<f64>` REAL columns.
    fn bind_expr(&self) -> TokenStream2 {
        let name = self.name;
        match self.kind {
            PromotedKind::TextNotNull => quote! { &self.#name },
            PromotedKind::TextNullable => quote! { self.#name.as_deref() },
            PromotedKind::IntegerNotNull
            | PromotedKind::IntegerNullable
            | PromotedKind::RealNotNull
            | PromotedKind::RealNullable
            | PromotedKind::BoolNotNull => quote! { self.#name },
        }
    }
}

fn classify(ty: &Type) -> Option<PromotedKind> {
    let Type::Path(TypePath { path, .. }) = ty else {
        return None;
    };
    let seg = path.segments.last()?;
    match seg.ident.to_string().as_str() {
        "String" => Some(PromotedKind::TextNotNull),
        "i64" => Some(PromotedKind::IntegerNotNull),
        "f64" => Some(PromotedKind::RealNotNull),
        "bool" => Some(PromotedKind::BoolNotNull),
        "Option" => {
            let PathArguments::AngleBracketed(args) = &seg.arguments else {
                return None;
            };
            let GenericArgument::Type(inner) = args.args.first()? else {
                return None;
            };
            let Type::Path(TypePath { path, .. }) = inner else {
                return None;
            };
            let inner_seg = path.segments.last()?;
            match inner_seg.ident.to_string().as_str() {
                "String" => Some(PromotedKind::TextNullable),
                "i64" => Some(PromotedKind::IntegerNullable),
                "f64" => Some(PromotedKind::RealNullable),
                _ => None,
            }
        }
        _ => None,
    }
}

// RawTable

/// Derive a raw-store table's **entire** SQL surface from a Rust
/// struct: the `CREATE TABLE` DDL, any `CREATE INDEX` DDLs, and the
/// [`datalib_etl::bulk::BulkUpsertable`] impl that the generic
/// bulk-upsert helper writes through. The goal is that a provider's
/// `schema_raw.rs` contains *no* hand-written `CREATE TABLE` strings
/// and *no* hand-written `BulkUpsertable` impls — just structs.
#[proc_macro_derive(RawTable, attributes(raw_table))]
pub fn derive_raw_table(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_raw_table(input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

struct IndexSpec {
    name: String,
    columns: Vec<String>,
    /// Covers only the rows whose first column is not NULL (`filled_index`).
    only_filled: bool,
    /// No two rows hold the same (`unique_index`).
    unique: bool,
}

/// What `#[raw_table(...)]` says of a table.
struct RawTableAttrs {
    table: String,
    primary_key: Option<String>,
    indexes: Vec<IndexSpec>,
    /// Each `check = "…"`: a condition every row meets, as a table CHECK.
    checks: Vec<LitStr>,
}

fn parse_raw_table_attrs(attrs: &[Attribute], struct_name: &Ident) -> syn::Result<RawTableAttrs> {
    let mut table: Option<String> = None;
    let mut primary_key: Option<String> = None;
    let mut indexes: Vec<IndexSpec> = Vec::new();
    let mut checks: Vec<LitStr> = Vec::new();
    let mut saw_attr = false;
    for attr in attrs {
        if !attr.path().is_ident("raw_table") {
            continue;
        }
        saw_attr = true;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("table") {
                table = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("primary_key") {
                primary_key = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("index") {
                let lit: LitStr = meta.value()?.parse()?;
                indexes.push(parse_index_spec(&lit)?);
                Ok(())
            } else if meta.path.is_ident("check") {
                checks.push(meta.value()?.parse()?);
                Ok(())
            } else {
                Err(meta.error(
                    "unknown #[raw_table(...)] key; supported keys: `table`, `primary_key`, \
                     `index`, `check`",
                ))
            }
        })?;
    }
    if !saw_attr {
        return Err(syn::Error::new_spanned(
            struct_name,
            "#[derive(RawTable)] requires #[raw_table(table = \"…\")]",
        ));
    }
    let table = table.ok_or_else(|| {
        syn::Error::new_spanned(struct_name, "#[raw_table(table = \"...\")] is required")
    })?;
    Ok(RawTableAttrs {
        table,
        primary_key,
        indexes,
        checks,
    })
}

fn parse_index_spec(lit: &LitStr) -> syn::Result<IndexSpec> {
    let raw = lit.value();
    let (name, cols) = raw.split_once(':').ok_or_else(|| {
        syn::Error::new_spanned(
            lit,
            "index spec must be \"index_name:col1,col2\" (missing ':')",
        )
    })?;
    let name = name.trim().to_string();
    let columns: Vec<String> = cols
        .split(',')
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect();
    if name.is_empty() || columns.is_empty() {
        return Err(syn::Error::new_spanned(
            lit,
            "index spec must name an index and at least one column",
        ));
    }
    Ok(IndexSpec {
        name,
        columns,
        only_filled: false,
        unique: false,
    })
}

fn expand_raw_table(input: DeriveInput) -> syn::Result<TokenStream2> {
    let struct_name = input.ident.clone();
    let RawTableAttrs {
        table,
        primary_key: pk_attr,
        indexes,
        checks,
    } = parse_raw_table_attrs(&input.attrs, &struct_name)?;
    let fields = collect_named_fields(&input)?;

    // Index DDLs are mode-independent — they only reference column
    // names, which exist in both modes.
    let index_literals: Vec<LitStr> = indexes
        .iter()
        .map(|ix| {
            let cols = ix.columns.join(", ");
            LitStr::new(
                &format!(
                    "CREATE INDEX IF NOT EXISTS {name} ON {table}({cols})",
                    name = ix.name,
                ),
                proc_macro2::Span::call_site(),
            )
        })
        .collect();

    // Detect the optional WirePayload field.
    let mut wire_ident: Option<&Ident> = None;
    let mut other_fields: Vec<&Field> = Vec::new();
    for f in &fields {
        if is_wire_payload(&f.ty) {
            if wire_ident.is_some() {
                return Err(syn::Error::new_spanned(
                    f,
                    "duplicate WirePayload field; exactly one is allowed",
                ));
            }
            wire_ident = Some(f.ident.as_ref().expect("named field"));
        } else {
            other_fields.push(f);
        }
    }

    let table_lit = LitStr::new(&table, proc_macro2::Span::call_site());

    if let (Some(_), Some(check)) = (wire_ident, checks.first()) {
        return Err(syn::Error::new_spanned(
            check,
            "`check` is for a table with no payload; a payload table's DDL is \
             `wire_payload_table_ddl`'s",
        ));
    }
    let (ddl_tokens, bulk_impl) = if let Some(wp) = wire_ident {
        // ── Payload mode ────────────────────────────────────────────
        if let Some(pk) = &pk_attr {
            return Err(syn::Error::new_spanned(
                &struct_name,
                format!(
                    "primary_key = \"{pk}\" is invalid in payload mode; \
                     the WirePayload field already supplies the `id` PK"
                ),
            ));
        }
        let promoted: Vec<PromotedField> = other_fields
            .iter()
            .map(|f| PromotedField::from_field(f))
            .collect::<syn::Result<_>>()?;
        let ddl_literals = promoted_decl_literals(&promoted);
        let typed_col_names: Vec<LitStr> = promoted
            .iter()
            .map(|p| LitStr::new(&p.name.to_string(), proc_macro2::Span::call_site()))
            .collect();
        let promoted_binds: Vec<TokenStream2> = promoted.iter().map(|p| p.bind_expr()).collect();

        let ddl = quote! {
            ::datalib_etl::doltlite_raw::wire_payload_table_ddl(
                #table_lit,
                &[#(#ddl_literals),*],
            )
        };
        let bulk = quote! {
            impl ::datalib_etl::bulk::BulkUpsertable for #struct_name {
                const TABLE: &'static str = #table_lit;
                const TYPED_COLUMNS: &'static [&'static str] = &[#(#typed_col_names),*];

                fn id(&self) -> &str {
                    &self.#wp.id
                }

                fn bind_into<'q>(
                    &'q self,
                    q: ::sqlx::query::Query<'q, ::sqlx::Sqlite, ::sqlx::sqlite::SqliteArguments>,
                ) -> ::sqlx::query::Query<'q, ::sqlx::Sqlite, ::sqlx::sqlite::SqliteArguments> {
                    q.bind(&self.#wp.id)
                        #(.bind(#promoted_binds))*
                        .bind(&self.#wp.payload)
                }
            }
        };
        (ddl, bulk)
    } else {
        // ── Plain mode (no payload column) ──────────────────────────
        let pk_name = pk_attr.unwrap_or_else(|| "id".to_string());
        let pk_field = other_fields
            .iter()
            .find(|f| f.ident.as_ref().expect("named field") == &pk_name)
            .ok_or_else(|| {
                syn::Error::new_spanned(
                    &struct_name,
                    format!("primary_key column `{pk_name}` is not a field of this struct"),
                )
            })?;
        let pk_promoted = PromotedField::from_field(pk_field)?;
        let pk_decl = match pk_promoted.kind {
            PromotedKind::TextNotNull => format!("{pk_name} TEXT PRIMARY KEY"),
            PromotedKind::IntegerNotNull => format!("{pk_name} INTEGER PRIMARY KEY"),
            _ => {
                return Err(syn::Error::new_spanned(
                    &pk_field.ty,
                    "primary-key column must be `String` or `i64` (non-nullable)",
                ))
            }
        };

        // Typed columns = every field except the PK, declaration order.
        let typed: Vec<PromotedField> = other_fields
            .iter()
            .filter(|f| f.ident.as_ref().expect("named field") != &pk_name)
            .map(|f| PromotedField::from_field(f))
            .collect::<syn::Result<_>>()?;

        // CREATE TABLE: PK first, then typed columns, padded to align.
        let mut decls: Vec<String> = vec![pk_decl];
        decls.extend(typed.iter().map(|p| format!("{} {}", p.name, p.sql_type)));
        let max = decls
            .iter()
            .map(|d| d.split(' ').next().unwrap_or("").len())
            .max()
            .unwrap_or(0);
        let body = decls
            .iter()
            .map(|d| {
                let (name, rest) = d.split_once(' ').unwrap_or((d.as_str(), ""));
                let pad = " ".repeat(max.saturating_sub(name.len()) + 1);
                format!("{name}{pad}{rest}")
            })
            .collect::<Vec<_>>()
            .join(",\n    ");
        let checks: String = checks
            .iter()
            .map(|c| format!(",\n    CHECK ({})", c.value()))
            .collect();
        let ddl_string = format!("CREATE TABLE IF NOT EXISTS {table} (\n    {body}{checks}\n)");
        let ddl_lit = LitStr::new(&ddl_string, proc_macro2::Span::call_site());

        let pk_ident = pk_field.ident.as_ref().expect("named field");
        let pk_lit = LitStr::new(&pk_name, proc_macro2::Span::call_site());
        let typed_col_names: Vec<LitStr> = typed
            .iter()
            .map(|p| LitStr::new(&p.name.to_string(), proc_macro2::Span::call_site()))
            .collect();
        let typed_binds: Vec<TokenStream2> = typed.iter().map(|p| p.bind_expr()).collect();
        let pk_bind = pk_promoted.bind_expr();

        let ddl = quote! { ::std::string::String::from(#ddl_lit) };
        let bulk = quote! {
            impl ::datalib_etl::bulk::BulkUpsertable for #struct_name {
                const TABLE: &'static str = #table_lit;
                const ID_COLUMN: &'static str = #pk_lit;
                const TYPED_COLUMNS: &'static [&'static str] = &[#(#typed_col_names),*];
                const PAYLOAD_COLUMN: ::std::option::Option<&'static str> =
                    ::std::option::Option::None;

                fn id(&self) -> &str {
                    &self.#pk_ident
                }

                fn bind_into<'q>(
                    &'q self,
                    q: ::sqlx::query::Query<'q, ::sqlx::Sqlite, ::sqlx::sqlite::SqliteArguments>,
                ) -> ::sqlx::query::Query<'q, ::sqlx::Sqlite, ::sqlx::sqlite::SqliteArguments> {
                    q.bind(#pk_bind)
                        #(.bind(#typed_binds))*
                }
            }
        };
        (ddl, bulk)
    };

    Ok(quote! {
        impl #struct_name {
            /// `CREATE TABLE IF NOT EXISTS …` for this table.
            pub fn ddl() -> ::std::string::String {
                #ddl_tokens
            }
            /// `CREATE INDEX IF NOT EXISTS …` for each declared index.
            pub fn index_ddls() -> ::std::vec::Vec<::std::string::String> {
                ::std::vec![#(::std::string::String::from(#index_literals)),*]
            }
            pub fn all_ddl() -> ::std::vec::Vec<::std::string::String> {
                let mut v = ::std::vec![Self::ddl()];
                v.extend(Self::index_ddls());
                v
            }
        }

        #bulk_impl
    })
}

fn promoted_decl_literals(promoted: &[PromotedField]) -> Vec<LitStr> {
    let max_name_len = promoted
        .iter()
        .map(|p| p.name.to_string().len())
        .max()
        .unwrap_or(0);
    promoted
        .iter()
        .map(|p| {
            let name = p.name.to_string();
            let pad = " ".repeat(max_name_len.saturating_sub(name.len()) + 1);
            LitStr::new(
                &format!("{name}{pad}{}", p.sql_type),
                proc_macro2::Span::call_site(),
            )
        })
        .collect()
}

// CasEdgeRow

#[proc_macro_derive(CasEdgeRow, attributes(cas_edge_row))]
pub fn derive_cas_edge_row(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_cas_edge_row(input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn expand_cas_edge_row(input: DeriveInput) -> syn::Result<TokenStream2> {
    let struct_name = input.ident.clone();
    let (table, owner_index) = parse_cas_edge_table_attr(&input.attrs, &struct_name)?;
    let fields = collect_named_fields(&input)?;
    let shape = [
        ("id", false),
        ("owner_id", false),
        ("name", false),
        ("blake3", true),
    ];
    let wrong = fields.len() != shape.len()
        || fields.iter().zip(shape).any(|(field, (name, nullable))| {
            field.ident.as_ref().is_none_or(|i| i != name)
                || if nullable {
                    !is_option_string(&field.ty)
                } else {
                    !is_plain_string(&field.ty)
                }
        });
    if wrong {
        return Err(syn::Error::new_spanned(
            &struct_name,
            "CasEdgeRow requires exactly these fields, in this order: \
             id: String, owner_id: String, name: String, blake3: Option<String>",
        ));
    }

    let lit = |s: &str| LitStr::new(s, proc_macro2::Span::call_site());
    let table_lit = lit(&table);
    let by_name = lit(&format!("{table}_by_name"));
    let by_owner_id = if owner_index {
        let index = lit(&format!("{table}_by_owner_id"));
        quote! { ::std::option::Option::Some(#index) }
    } else {
        quote! { ::std::option::Option::None }
    };

    Ok(quote! {
        impl ::datalib_etl::bulk::BulkUpsertable for #struct_name {
            const TABLE: &'static str = #table_lit;
            const TYPED_COLUMNS: &'static [&'static str] = &["owner_id", "name", "blake3"];
            const PAYLOAD_COLUMN: ::std::option::Option<&'static str> = ::std::option::Option::None;

            fn id(&self) -> &str {
                &self.id
            }

            fn bind_into<'q>(
                &'q self,
                q: ::sqlx::query::Query<
                    'q,
                    ::sqlx::Sqlite,
                    ::sqlx::sqlite::SqliteArguments,
                >,
            ) -> ::sqlx::query::Query<
                'q,
                ::sqlx::Sqlite,
                ::sqlx::sqlite::SqliteArguments,
            > {
                q.bind(&self.id)
                    .bind(&self.owner_id)
                    .bind(&self.name)
                    .bind(self.blake3.as_deref())
            }
        }

        impl ::datalib_etl::blob_cas::CasEdgeRow for #struct_name {
            const BY_OWNER_ID: ::std::option::Option<&'static str> = #by_owner_id;
            const BY_NAME: &'static str = #by_name;
        }
    })
}

/// The table, and whether `owner_id` gets an index.
fn parse_cas_edge_table_attr(
    attrs: &[Attribute],
    struct_name: &Ident,
) -> syn::Result<(String, bool)> {
    for attr in attrs {
        if !attr.path().is_ident("cas_edge_row") {
            continue;
        }
        let mut table: Option<String> = None;
        let mut owner_index = true;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("table") {
                let lit: LitStr = meta.value()?.parse()?;
                table = Some(lit.value());
                Ok(())
            } else if meta.path.is_ident("owner_index") {
                let lit: syn::LitBool = meta.value()?.parse()?;
                owner_index = lit.value;
                Ok(())
            } else {
                Err(meta.error(
                    "unknown #[cas_edge_row(...)] key; supported keys: `table`, `owner_index`",
                ))
            }
        })?;
        let table = table.ok_or_else(|| {
            syn::Error::new_spanned(attr, "#[cas_edge_row(table = \"...\")] is required")
        })?;
        return Ok((table, owner_index));
    }
    Err(syn::Error::new_spanned(
        struct_name,
        "#[derive(CasEdgeRow)] requires #[cas_edge_row(table = \"…\")]",
    ))
}

fn is_plain_string(ty: &Type) -> bool {
    matches!(classify(ty), Some(PromotedKind::TextNotNull))
}

fn is_option_string(ty: &Type) -> bool {
    matches!(classify(ty), Some(PromotedKind::TextNullable))
}

// PortableTable

/// Derive the portable `CREATE TABLE` surface (`DDL` + `TABLES` +
/// `COLUMNS` module consts) for a hand-written *presentation* row
/// struct — the denormalized tables that back the grid / UI
/// (`datalib_nodes`, `edges`, `node_renders`).
#[proc_macro_derive(PortableTable, attributes(portable_table, col, derived))]
pub fn derive_portable_table(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_portable_table(input, None) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// The second half of a `PortableTable` with a `#[col(embed = m)]` field.
/// A derive sees only its own struct, so it hands the struct to `m!`, the
/// embedded struct's crate's list of its columns, which calls this back
/// with the struct, that list and the `CHECK`s the columns hold to:
/// `{ struct } { columns } { "check", … }`.
#[doc(hidden)]
#[proc_macro]
pub fn __portable_table_embedded(input: TokenStream) -> TokenStream {
    let EmbeddedCall { input, embedded } = parse_macro_input!(input as EmbeddedCall);
    match expand_portable_table(input, Some(embedded)) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

struct EmbeddedCall {
    input: DeriveInput,
    embedded: Embedded,
}

/// What an embedded struct's crate says of it: its columns, in order,
/// and the table `CHECK` expressions they hold to.
struct Embedded {
    columns: Vec<Field>,
    checks: Vec<LitStr>,
}

impl syn::parse::Parse for EmbeddedCall {
    fn parse(stream: syn::parse::ParseStream) -> syn::Result<Self> {
        let item;
        syn::braced!(item in stream);
        let input: DeriveInput = item.parse()?;
        let list;
        syn::braced!(list in stream);
        let columns = list
            .parse_terminated(Field::parse_named, syn::Token![,])?
            .into_iter()
            .collect();
        let held;
        syn::braced!(held in stream);
        let checks = held
            .parse_terminated(|s| s.parse::<LitStr>(), syn::Token![,])?
            .into_iter()
            .collect();
        Ok(EmbeddedCall {
            input,
            embedded: Embedded { columns, checks },
        })
    }
}

struct PortableColumn {
    name: String,
    decl: String,
    /// What the column holds, for `SAYS`.
    says: String,
    /// How this column's value is bound in the generated
    /// `BulkUpsertable::bind_into`. A struct field binds itself; a
    /// `#[derived]` column has no field to bind, so it calls a
    /// `derived_<column>()` method the struct must provide by hand.
    bind: TokenStream2,
    span: proc_macro2::Span,
    search: ColSearch,
    variants: Option<TokenStream2>,
}

/// `embedded` is `None` from the derive, and what the embedded struct's
/// crate says of it once its macro has called back.
fn expand_portable_table(
    input: DeriveInput,
    embedded: Option<Embedded>,
) -> syn::Result<TokenStream2> {
    let struct_name = input.ident.clone();
    let PortableTableAttr {
        table,
        primary_key,
        indexes,
        search,
    } = parse_portable_table_attr(&input.attrs, &struct_name)?;
    let fields = collect_named_fields(&input)?;

    // A field `#[col(embed = m)]` stands for the columns `m!` lists. Each
    // is a column with a field path of `self.<field>.<column>`.
    let mut flat: Vec<(&Field, TokenStream2)> = Vec::new();
    let mut embeds = 0;
    for f in &fields {
        let ident = f.ident.as_ref().expect("named field");
        let Some(list) = parse_embed_attr(f)? else {
            flat.push((f, quote! { self.#ident }));
            continue;
        };
        embeds += 1;
        if embeds > 1 {
            return Err(syn::Error::new_spanned(
                f,
                "a PortableTable embeds one struct; add support for more rather than \
                 declaring a second one's columns by hand",
            ));
        }
        let Some(Embedded { columns, .. }) = &embedded else {
            return Ok(quote! {
                #list! { (::datalib_etl_macros::__portable_table_embedded) { #input } }
            });
        };
        for c in columns {
            if parse_embed_attr(c)?.is_some() {
                return Err(syn::Error::new_spanned(
                    c,
                    "an embedded struct embeds nothing",
                ));
            }
            let inner = c.ident.as_ref().expect("named field");
            if *inner == primary_key.trim() {
                return Err(syn::Error::new_spanned(
                    f,
                    format!("{inner} is the primary key of {table}, so it is a field of its own"),
                ));
            }
            flat.push((c, quote! { self.#ident.#inner }));
        }
    }

    let mut columns: Vec<PortableColumn> = Vec::new();
    let mut pk_is_text = false;
    for (f, access) in &flat {
        let ident = f.ident.as_ref().expect("named field");
        let name = ident.to_string();
        let ColAttr {
            sql,
            is_enum,
            search,
        } = parse_col_attr(f)?;
        if name == primary_key.trim() {
            pk_is_text = matches!(classify(&f.ty), Some(PromotedKind::TextNotNull));
        }
        // Nullability follows the Rust type: Option<T> → nullable.
        let decl = if is_option(&f.ty) {
            format!("{name} {sql}")
        } else {
            format!("{name} {sql} NOT NULL")
        };
        // Same three shapes `PromotedKind::bind_expr` uses on the raw
        // side: a borrow for owned text, `as_deref` for optional text,
        // and a copy for scalars. Anything else is rejected rather than
        // guessed at — a silently mis-bound column is exactly the class
        // of bug generating this is meant to remove.
        let bind = match (is_enum, classify(&f.ty)) {
            // A closed vocabulary: the field is a `Copy` enum with
            // `as_str(self) -> &'static str` (strum's `IntoStaticStr`),
            // stored as the text `as_str` spells. Readers parse it back
            // with the enum's `parse` and never compare the column to a
            // literal.
            (true, _) if is_option(&f.ty) => quote! { #access.map(|v| v.as_str()) },
            (true, _) => quote! { #access.as_str() },
            (false, Some(PromotedKind::TextNotNull)) => quote! { &#access },
            (false, Some(PromotedKind::TextNullable)) => quote! { #access.as_deref() },
            (false, None) if is_byte_vec(&f.ty) => quote! { &#access },
            (
                false,
                Some(
                    PromotedKind::IntegerNotNull
                    | PromotedKind::IntegerNullable
                    | PromotedKind::RealNotNull
                    | PromotedKind::RealNullable
                    | PromotedKind::BoolNotNull,
                ),
            ) => quote! { #access },
            (false, None) => return Err(syn::Error::new_spanned(
                &f.ty,
                "PortableTable can only bind String, i64, f64, bool, Vec<u8> or Option of the first \
                     three, or an enum marked #[col(sql = \"…\", enum)]; \
                     add support to `classify` rather than binding this column by hand",
            )),
        };
        let variants = is_enum.then(|| {
            let inner = portable_search::option_inner(&f.ty);
            quote! { <#inner as ::strum::VariantArray>::VARIANTS }
        });
        columns.push(PortableColumn {
            says: first_paragraph(&f.attrs),
            name: name.clone(),
            decl,
            bind,
            span: ident.span(),
            search,
            variants,
        });
        // Load-time-derived columns trail their host field, always
        // nullable (they are absent from the struct).
        for Derived {
            name: dname,
            sql: dsql,
            search,
        } in parse_derived_attrs(f)?
        {
            // No field to bind, so the struct supplies the value
            // through a method named for the column. A missing one is a
            // compile error, which is the point: adding a derived
            // column without saying how to compute it should not
            // silently write NULL.
            let hook = Ident::new(&format!("derived_{dname}"), proc_macro2::Span::call_site());
            columns.push(PortableColumn {
                says: format!("`{name}` in UTC, worked out from it when the row is stored."),
                decl: format!("{dname} {dsql}"),
                name: dname,
                bind: quote! { self.#hook() },
                span: ident.span(),
                search,
                variants: None,
            });
        }
    }

    // An index naming a column the table does not have would fail at
    // `CREATE INDEX` on the first open of every store; say so at compile
    // time instead.
    let mut index_ddl_lits: Vec<LitStr> = Vec::new();
    for (lit, ix) in &indexes {
        if let Some(unknown) = ix
            .columns
            .iter()
            .find(|c| !columns.iter().any(|col| &col.name == *c))
        {
            return Err(syn::Error::new_spanned(
                lit,
                format!(
                    "index {} names {unknown:?}, which is not a column of {table}",
                    ix.name
                ),
            ));
        }
        let unique = if ix.unique { "UNIQUE " } else { "" };
        let only_filled = if ix.only_filled {
            format!(" WHERE {} IS NOT NULL", ix.columns[0])
        } else {
            String::new()
        };
        index_ddl_lits.push(LitStr::new(
            &format!(
                "CREATE {unique}INDEX IF NOT EXISTS {name} ON {table}({cols}){only_filled}",
                name = ix.name,
                cols = ix.columns.join(", "),
            ),
            proc_macro2::Span::call_site(),
        ));
    }

    let mut decl_lines: Vec<String> = columns.iter().map(|c| c.decl.clone()).collect();
    decl_lines.push(format!("PRIMARY KEY ({primary_key})"));
    for check in embedded.iter().flat_map(|e| &e.checks) {
        decl_lines.push(format!("CHECK ({})", check.value()));
    }
    let body = decl_lines.join(",\n    ");
    let ddl = format!("CREATE TABLE IF NOT EXISTS {table} (\n    {body}\n)");

    let table_lit = LitStr::new(&table, proc_macro2::Span::call_site());
    // `quote` repeats only iterables, so the table name is repeated once
    // per index.
    let index_table_lits = vec![table_lit.clone(); index_ddl_lits.len()];
    let struct_name_lit = LitStr::new(&struct_name.to_string(), proc_macro2::Span::call_site());
    let ddl_lit = LitStr::new(&ddl, proc_macro2::Span::call_site());
    let col_lits: Vec<LitStr> = columns
        .iter()
        .map(|c| LitStr::new(&c.name, proc_macro2::Span::call_site()))
        .collect();

    let says = std::iter::once(("*", first_paragraph(&input.attrs)))
        .chain(columns.iter().map(|c| (c.name.as_str(), c.says.clone())))
        .map(|(column, says)| quote! { (#column, #says) });

    // The write path. TYPED_COLUMNS and the bind order below are built
    // from one list, so they cannot disagree — which is the failure the
    // trait's docs warn about ("Mismatch → mis-binding at runtime") and
    // the reason to generate this rather than hand-write it. Only for a
    // single text key: `BulkUpsertable::id` returns `&str`, so an
    // integer key (a rowid alias the store assigns) gets DDL and
    // columns, and its owner writes its rows with statements of its own,
    // the same as a composite key.
    let composite_pk = primary_key.contains(',');
    let write_path = if composite_pk || !pk_is_text {
        quote! {}
    } else {
        let pk_ident = Ident::new(primary_key.trim(), proc_macro2::Span::call_site());
        let pk_lit = LitStr::new(primary_key.trim(), proc_macro2::Span::call_site());
        let typed: Vec<&PortableColumn> = columns
            .iter()
            .filter(|c| c.name != primary_key.trim())
            .collect();
        let typed_col_lits: Vec<LitStr> = typed
            .iter()
            .map(|c| LitStr::new(&c.name, proc_macro2::Span::call_site()))
            .collect();
        let typed_binds: Vec<TokenStream2> = typed.iter().map(|c| c.bind.clone()).collect();
        quote! {
        /// Generated write path, so the render schema binds its columns
        /// the same way the raw stores do. `datalib_etl::bulk`'s helpers
        /// take any `BulkUpsertable`.
        impl ::datalib_table::BulkUpsertable for #struct_name {
            const TABLE: &'static str = #table_lit;
            const ID_COLUMN: &'static str = #pk_lit;
            const TYPED_COLUMNS: &'static [&'static str] = &[#(#typed_col_lits),*];
            /// Presentation tables carry no JSONB wire payload; every
            /// column is typed.
            const PAYLOAD_COLUMN: ::std::option::Option<&'static str> =
                ::std::option::Option::None;

            fn id(&self) -> &str {
                &self.#pk_ident
            }

            fn bind_into<'q>(
                &'q self,
                q: ::sqlx::query::Query<'q, ::sqlx::Sqlite, ::sqlx::sqlite::SqliteArguments>,
            ) -> ::sqlx::query::Query<'q, ::sqlx::Sqlite, ::sqlx::sqlite::SqliteArguments> {
                q.bind(&self.#pk_ident)
                    #(.bind(#typed_binds))*
            }
        }
        }
    };

    let cols: Vec<portable_search::Col> = columns
        .iter()
        .map(|c| portable_search::Col {
            name: &c.name,
            span: c.span,
            search: &c.search,
            variants: c.variants.as_ref(),
        })
        .collect();
    let described = portable_search::expand(
        &struct_name,
        &input.vis,
        &table,
        &primary_key,
        &cols,
        search,
    )?;

    Ok(quote! {
        #write_path

        #described

        /// `(table_name, Rust struct name)` for the table this schema defines.
        pub const TABLES: &[(&str, &str)] = &[(#table_lit, #struct_name_lit)];

        /// Portable `CREATE TABLE IF NOT EXISTS` — the SQL subset
        /// accepted by Dolt, MySQL, and SQLite.
        pub const DDL: &[(&str, &str)] = &[(#table_lit, #ddl_lit)];

        /// Column names, in declaration order (struct fields plus any
        /// load-time-derived columns).
        pub const COLUMNS: &[(&str, &[&str])] = &[(#table_lit, &[#(#col_lits),*])];

        /// What the table (`*`) and each column holds: the first
        /// paragraph of its doc comment, empty where it has none.
        pub const SAYS: &[(&str, &[(&str, &str)])] = &[(#table_lit, &[#(#says),*])];

        /// `(table_name, CREATE INDEX IF NOT EXISTS …)` for each declared
        /// `index`. Separate from `DDL` so a store creates them only when
        /// it wants them.
        pub const INDEXES: &[(&str, &str)] = &[#((#index_table_lits, #index_ddl_lits)),*];
    })
}

/// The first paragraph of a doc comment, on one line, a link to a Rust
/// item as the item's name.
fn first_paragraph(attrs: &[Attribute]) -> String {
    let lines = attrs.iter().filter_map(|a| match &a.meta {
        syn::Meta::NameValue(doc) if doc.path.is_ident("doc") => match &doc.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(line),
                ..
            }) => Some(line.value().trim().to_string()),
            _ => None,
        },
        _ => None,
    });
    let first: Vec<String> = lines.take_while(|line| !line.is_empty()).collect();
    first.join(" ").replace("[`", "`").replace("`]", "`")
}

/// `#[portable_table(...)]`, parsed. Each index keeps its literal so an
/// error can point at it.
struct PortableTableAttr {
    table: String,
    primary_key: String,
    indexes: Vec<(LitStr, IndexSpec)>,
    search: Option<TableSearch>,
}

fn parse_portable_table_attr(
    attrs: &[Attribute],
    struct_name: &Ident,
) -> syn::Result<PortableTableAttr> {
    for attr in attrs {
        if !attr.path().is_ident("portable_table") {
            continue;
        }
        let mut table: Option<String> = None;
        let mut primary_key: Option<String> = None;
        let mut indexes: Vec<(LitStr, IndexSpec)> = Vec::new();
        let mut search: Option<TableSearch> = None;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("table") {
                table = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("primary_key") {
                primary_key = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("index") {
                let lit: LitStr = meta.value()?.parse()?;
                let spec = parse_index_spec(&lit)?;
                indexes.push((lit, spec));
                Ok(())
            } else if meta.path.is_ident("filled_index") {
                let lit: LitStr = meta.value()?.parse()?;
                let spec = IndexSpec {
                    only_filled: true,
                    ..parse_index_spec(&lit)?
                };
                indexes.push((lit, spec));
                Ok(())
            } else if meta.path.is_ident("unique_index") {
                let lit: LitStr = meta.value()?.parse()?;
                let spec = IndexSpec {
                    unique: true,
                    ..parse_index_spec(&lit)?
                };
                indexes.push((lit, spec));
                Ok(())
            } else if meta.path.is_ident("search") {
                search = Some(portable_search::parse_table_search(&meta)?);
                Ok(())
            } else {
                Err(meta.error(
                    "unknown #[portable_table(...)] key; supported keys: `table`, `primary_key`, \
                     `index`, `filled_index`, `unique_index`, `search`",
                ))
            }
        })?;
        let table = table.ok_or_else(|| {
            syn::Error::new_spanned(attr, "#[portable_table(table = \"...\")] is required")
        })?;
        let primary_key = primary_key.ok_or_else(|| {
            syn::Error::new_spanned(attr, "#[portable_table(primary_key = \"...\")] is required")
        })?;
        return Ok(PortableTableAttr {
            table,
            primary_key,
            indexes,
            search,
        });
    }
    Err(syn::Error::new_spanned(
        struct_name,
        "#[derive(PortableTable)] requires #[portable_table(table = \"…\", primary_key = \"…\")]",
    ))
}

/// `m` of `#[col(embed = m)]`: the macro that lists the field's
/// columns, which the field's own crate exports.
fn parse_embed_attr(field: &Field) -> syn::Result<Option<syn::Path>> {
    let mut list = None;
    for attr in &field.attrs {
        if !attr.path().is_ident("col") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("embed") {
                list = Some(meta.value()?.parse::<syn::Path>()?);
            } else if meta.input.peek(syn::Token![=]) {
                meta.value()?.parse::<syn::Expr>()?;
            } else if meta.input.peek(syn::token::Paren) {
                let inside;
                syn::parenthesized!(inside in meta.input);
                inside.parse::<TokenStream2>()?;
            }
            Ok(())
        })?;
    }
    Ok(list)
}

struct ColAttr {
    sql: String,
    /// `#[col(sql = "…", enum)]`: the field is a `Copy` enum with
    /// `as_str(self) -> &'static str`, bound as that text.
    is_enum: bool,
    search: ColSearch,
}

fn parse_col_attr(field: &Field) -> syn::Result<ColAttr> {
    for attr in &field.attrs {
        if !attr.path().is_ident("col") {
            continue;
        }
        let mut sql: Option<String> = None;
        let mut is_enum = false;
        let mut search = ColSearch::default();
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("sql") {
                sql = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("enum") {
                is_enum = true;
                Ok(())
            } else if search.parse_meta(&meta)? {
                Ok(())
            } else {
                Err(meta.error(format!(
                    "unknown #[col(...)] key; supported keys: `sql`, `enum`, {}",
                    portable_search::COL_KEYS
                )))
            }
        })?;
        let sql =
            sql.ok_or_else(|| syn::Error::new_spanned(attr, "#[col(sql = \"...\")] is required"))?;
        check_declared_type(attr, &sql)?;
        return Ok(ColAttr {
            sql,
            is_enum,
            search,
        });
    }
    Err(syn::Error::new_spanned(
        field,
        "every #[derive(PortableTable)] field needs #[col(sql = \"…\")]",
    ))
}

/// The types a column may declare: SQLite's four storage classes, each
/// spelled one way. Any other name (`VARCHAR(64)`, `BIGINT`) only maps
/// onto one of these by SQLite's affinity rules, and a length in it is
/// never checked, so it says something about the column that is not so.
const DECLARED_TYPES: &[&str] = &["TEXT", "INTEGER", "REAL", "BLOB"];

fn check_declared_type(span: &impl quote::ToTokens, sql: &str) -> syn::Result<()> {
    let ty = sql.split_whitespace().next().unwrap_or("");
    if DECLARED_TYPES.contains(&ty) {
        return Ok(());
    }
    Err(syn::Error::new_spanned(
        span,
        format!(
            "`{sql}` declares the type `{ty}`; a column declares one of {}",
            DECLARED_TYPES.join(", ")
        ),
    ))
}

struct Derived {
    name: String,
    sql: String,
    search: ColSearch,
}

fn parse_derived_attrs(field: &Field) -> syn::Result<Vec<Derived>> {
    let mut out = Vec::new();
    for attr in &field.attrs {
        if !attr.path().is_ident("derived") {
            continue;
        }
        let mut name: Option<String> = None;
        let mut sql: Option<String> = None;
        let mut search = ColSearch::default();
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                name = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("sql") {
                sql = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else if search.parse_meta(&meta)? {
                Ok(())
            } else {
                Err(meta.error(format!(
                    "unknown #[derived(...)] key; supported keys: `name`, `sql`, {}",
                    portable_search::COL_KEYS
                )))
            }
        })?;
        let name = name.ok_or_else(|| {
            syn::Error::new_spanned(
                attr,
                "#[derived(name = \"...\", sql = \"...\")] needs `name`",
            )
        })?;
        let sql = sql.ok_or_else(|| {
            syn::Error::new_spanned(
                attr,
                "#[derived(name = \"...\", sql = \"...\")] needs `sql`",
            )
        })?;
        check_declared_type(attr, &sql)?;
        out.push(Derived { name, sql, search });
    }
    Ok(out)
}

/// `Vec<u8>`: bytes, bound as a BLOB.
fn is_byte_vec(ty: &Type) -> bool {
    let Type::Path(TypePath { path, .. }) = ty else {
        return false;
    };
    let Some(seg) = path.segments.last() else {
        return false;
    };
    let PathArguments::AngleBracketed(args) = &seg.arguments else {
        return false;
    };
    seg.ident == "Vec"
        && matches!(
            args.args.first(),
            Some(GenericArgument::Type(Type::Path(TypePath { path, .. }))) if path.is_ident("u8")
        )
}

fn is_option(ty: &Type) -> bool {
    let Type::Path(TypePath { path, .. }) = ty else {
        return false;
    };
    path.segments
        .last()
        .map(|seg| seg.ident == "Option")
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `#[col(sql)]` naming anything but the four storage classes does
    /// not compile, whatever follows the type.
    #[test]
    fn a_column_declares_one_of_the_four_types() {
        let span = quote::quote!(x);
        for ok in ["TEXT", "INTEGER", "REAL", "BLOB", "INTEGER DEFAULT 0"] {
            assert!(check_declared_type(&span, ok).is_ok(), "{ok}");
        }
        for bad in ["VARCHAR(64)", "INT", "BIGINT", "BOOLEAN", "text", ""] {
            assert!(check_declared_type(&span, bad).is_err(), "{bad}");
        }
    }
}
