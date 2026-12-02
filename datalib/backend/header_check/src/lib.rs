//! Turns the C declarations in a Rust file into C that compiles only if
//! they match a header: one `_Static_assert` per function, static,
//! constant and type alias, which the C compiler checks against the
//! header's own declarations (README.md).

use std::collections::BTreeMap;

use syn::{Expr, ForeignItem, Item, Lit, PointerMutability, ReturnType, Type, UnOp};

/// What to read from the Rust file, and how its names are spelled in C.
#[derive(Debug, Default, Clone)]
pub struct Options {
    /// The file is a set of bindings (bindgen's): its top-level integer
    /// constants and type aliases are the header's too, so they are
    /// checked as well as its `extern` blocks.
    pub bindings: bool,
    /// A Rust type's name and the C name of the same type, for a type the
    /// Rust side spells differently (`Embedder` for `dl_embedder`).
    pub c_names: BTreeMap<String, String>,
    /// Names left unchecked. Each comes with its reason where it is
    /// listed (the BUILD file).
    pub skip: Vec<String>,
}

/// One declaration and the assertion that holds it to the header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub assertion: String,
}

/// What the file declares that has no C counterpart to check: a string
/// constant, a struct. Named so a reader of the generated file sees what
/// was left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unchecked {
    pub name: String,
    pub why: &'static str,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    pub checks: Vec<Check>,
    pub unchecked: Vec<Unchecked>,
}

pub fn plan(file: &syn::File, options: &Options) -> Result<Plan, String> {
    let mut plan = Plan::default();
    read_items(&file.items, true, options, &mut plan)?;
    let missing: Vec<&String> = options
        .skip
        .iter()
        .filter(|name| !plan.unchecked.iter().any(|u| &u.name == *name))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "skipped, but declared nowhere in the file: {missing:?}"
        ));
    }
    Ok(plan)
}

fn read_items(items: &[Item], top: bool, options: &Options, plan: &mut Plan) -> Result<(), String> {
    for item in items {
        match item {
            Item::ForeignMod(block) => {
                for foreign in &block.items {
                    foreign_item(foreign, options, plan)?;
                }
            }
            Item::Mod(module) => {
                if let Some((_, inner)) = &module.content {
                    read_items(inner, false, options, plan)?;
                }
            }
            Item::Const(c) if top && options.bindings => {
                let name = c.ident.to_string();
                match integer(&c.expr) {
                    _ if options.skip.contains(&name) => plan.unchecked.push(Unchecked {
                        name,
                        why: "skipped (see the BUILD file)",
                    }),
                    Some(value) => plan.checks.push(Check {
                        assertion: format!(
                            "_Static_assert(({name}) == ({value}LL), \"{name} is not {value}\");"
                        ),
                        name,
                    }),
                    None => plan.unchecked.push(Unchecked {
                        name,
                        why: "not an integer",
                    }),
                }
            }
            Item::Type(alias) if top && options.bindings => {
                let name = alias.ident.to_string();
                if options.skip.contains(&name) {
                    plan.unchecked.push(Unchecked {
                        name,
                        why: "skipped (see the BUILD file)",
                    });
                    continue;
                }
                let c = c_type(&alias.ty, options).map_err(|e| format!("type {name}: {e}"))?;
                plan.checks.push(same(&name, &name, &c));
            }
            Item::Struct(s) if top && options.bindings => plan.unchecked.push(Unchecked {
                name: s.ident.to_string(),
                why: "a struct: its layout is not checked",
            }),
            _ => {}
        }
    }
    Ok(())
}

fn foreign_item(item: &ForeignItem, options: &Options, plan: &mut Plan) -> Result<(), String> {
    let (name, check) = match item {
        ForeignItem::Fn(f) => {
            let name = f.sig.ident.to_string();
            let args = f
                .sig
                .inputs
                .iter()
                .map(|arg| match arg {
                    syn::FnArg::Typed(t) => c_type(&t.ty, options),
                    syn::FnArg::Receiver(_) => Err("a `self` argument".to_string()),
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("fn {name}: {e}"))?;
            let ret = c_return(&f.sig.output, options).map_err(|e| format!("fn {name}: {e}"))?;
            let pointer = fn_pointer(&ret, &args, f.sig.variadic.is_some());
            (name.clone(), same(&name, &format!("&{name}"), &pointer))
        }
        ForeignItem::Static(s) => {
            let name = s.ident.to_string();
            // An array static is an `extern T name[]` in C, whose length the
            // header leaves open; its element is what can be compared, and
            // the comparison ignores the element's `const`, which Rust has
            // no way to spell.
            let check = match &*s.ty {
                Type::Array(array) => {
                    let elem = c_type(&array.elem, options).map_err(|e| format!("{name}: {e}"))?;
                    same(&name, &format!("{name}[0]"), &elem)
                }
                ty => {
                    let c = c_type(ty, options).map_err(|e| format!("{name}: {e}"))?;
                    same(&name, &name, &c)
                }
            };
            (name, check)
        }
        _ => return Ok(()),
    };
    if options.skip.contains(&name) {
        plan.unchecked.push(Unchecked {
            name,
            why: "skipped (see the BUILD file)",
        });
    } else {
        plan.checks.push(check);
    }
    Ok(())
}

/// `typeof(expr)` and `ty` are the same C type, top-level qualifiers
/// aside.
fn same(name: &str, expr: &str, ty: &str) -> Check {
    let shown = ty.replace('"', "'");
    Check {
        name: name.to_string(),
        assertion: format!(
            "_Static_assert(__builtin_types_compatible_p(__typeof__({expr}), {ty}), \
             \"{name} is not declared as {shown}\");"
        ),
    }
}

/// An integer literal, negated or not.
fn integer(expr: &Expr) -> Option<i128> {
    match expr {
        Expr::Lit(lit) => match &lit.lit {
            Lit::Int(i) => i.base10_parse::<i128>().ok(),
            _ => None,
        },
        Expr::Unary(u) if matches!(u.op, UnOp::Neg(_)) => integer(&u.expr).map(|v| -v),
        Expr::Paren(p) => integer(&p.expr),
        Expr::Group(g) => integer(&g.expr),
        _ => None,
    }
}

fn c_return(output: &ReturnType, options: &Options) -> Result<String, String> {
    match output {
        ReturnType::Default => Ok("void".to_string()),
        ReturnType::Type(_, ty) => c_type(ty, options),
    }
}

/// A pointer to a function returning `ret` and taking `args`. Every part is
/// wrapped in `__typeof__`, so no C declarator has to be built inside out.
fn fn_pointer(ret: &str, args: &[String], variadic: bool) -> String {
    let mut params: Vec<String> = args.iter().map(|a| wrap(a)).collect();
    if variadic {
        params.push("...".to_string());
    }
    let params = if params.is_empty() {
        "void".to_string()
    } else {
        params.join(", ")
    };
    format!("__typeof__({} (*)({params}))", wrap(ret))
}

/// `ty` usable where a C declaration takes a type specifier.
fn wrap(ty: &str) -> String {
    if ty
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ' ')
    {
        ty.to_string()
    } else {
        format!("__typeof__({ty})")
    }
}

/// The C spelling of a Rust type that crosses the boundary.
pub fn c_type(ty: &Type, options: &Options) -> Result<String, String> {
    match ty {
        Type::Ptr(p) => {
            let elem = c_type(&p.elem, options)?;
            Ok(match p.mutability {
                PointerMutability::Const(_) => format!("const {} *", wrap(&elem)),
                PointerMutability::Mut(_) => format!("{} *", wrap(&elem)),
            })
        }
        Type::FnPtr(f) => {
            let args = f
                .inputs
                .iter()
                .map(|a| c_type(&a.ty, options))
                .collect::<Result<Vec<_>, _>>()?;
            let ret = c_return(&f.output, options)?;
            Ok(fn_pointer(&ret, &args, f.variadic.is_some()))
        }
        Type::Paren(p) => c_type(&p.elem, options),
        Type::Group(g) => c_type(&g.elem, options),
        Type::Tuple(t) if t.elems.is_empty() => Ok("void".to_string()),
        Type::Path(p) if p.qself.is_none() => {
            let last = p.path.segments.last().ok_or("an empty path")?;
            let name = last.ident.to_string();
            if name == "Option" {
                // `Option<fn>` is a nullable function pointer; nothing else
                // is a C type.
                let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
                    return Err("Option without its argument".to_string());
                };
                return match args.args.first() {
                    Some(syn::GenericArgument::Type(inner @ Type::FnPtr(_))) => {
                        c_type(inner, options)
                    }
                    _ => Err("Option of something other than a fn pointer".to_string()),
                };
            }
            if !last.arguments.is_none() {
                return Err(format!("{name} with arguments"));
            }
            Ok(primitive(&name)
                .map(str::to_string)
                .or_else(|| options.c_names.get(&name).cloned())
                .unwrap_or(name))
        }
        other => Err(format!(
            "a type with no C spelling here: {}",
            quote_type(other)
        )),
    }
}

fn quote_type(ty: &Type) -> &'static str {
    match ty {
        Type::Array(_) => "an array",
        Type::Reference(_) => "a reference",
        Type::Slice(_) => "a slice",
        Type::Tuple(_) => "a tuple",
        Type::Never(_) => "!",
        _ => "an unsupported type",
    }
}

fn primitive(name: &str) -> Option<&'static str> {
    Some(match name {
        "c_char" => "char",
        "c_schar" => "signed char",
        "c_uchar" => "unsigned char",
        "c_short" => "short",
        "c_ushort" => "unsigned short",
        "c_int" => "int",
        "c_uint" => "unsigned int",
        "c_long" => "long",
        "c_ulong" => "unsigned long",
        "c_longlong" => "long long",
        "c_ulonglong" => "unsigned long long",
        "c_float" => "float",
        "c_double" => "double",
        "c_void" => "void",
        "i8" => "int8_t",
        "u8" => "uint8_t",
        "i16" => "int16_t",
        "u16" => "uint16_t",
        "i32" => "int32_t",
        "u32" => "uint32_t",
        "i64" => "int64_t",
        "u64" => "uint64_t",
        "f32" => "float",
        "f64" => "double",
        "usize" => "size_t",
        "isize" => "ptrdiff_t",
        "bool" => "_Bool",
        _ => return None,
    })
}

/// The C file: the headers, then every assertion. It compiles only if each
/// holds.
pub fn c_source(headers: &[String], plan: &Plan) -> String {
    let mut out = String::from(
        "// Generated by //datalib/backend/header_check: it compiles only if\n\
         // every declaration below matches the header's.\n\
         #include <stddef.h>\n#include <stdint.h>\n",
    );
    for header in headers {
        out.push_str(&format!("#include \"{header}\"\n"));
    }
    out.push('\n');
    for unchecked in &plan.unchecked {
        out.push_str(&format!(
            "// not checked: {}: {}\n",
            unchecked.name, unchecked.why
        ));
    }
    out.push('\n');
    for check in &plan.checks {
        out.push_str(&check.assertion);
        out.push('\n');
    }
    out.push_str("\nint main(void) { return 0; }\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned(src: &str, options: &Options) -> Plan {
        plan(&syn::parse_file(src).unwrap(), options).unwrap()
    }

    fn bindings() -> Options {
        Options {
            bindings: true,
            ..Options::default()
        }
    }

    #[test]
    fn a_function_is_compared_as_a_pointer_to_it() {
        let plan = planned(
            r#"extern "C" {
                pub fn sqlite3_open_v2(
                    filename: *const ::core::ffi::c_char,
                    ppDb: *mut *mut sqlite3,
                    flags: ::core::ffi::c_int,
                    zVfs: *const ::core::ffi::c_char,
                ) -> ::core::ffi::c_int;
                pub fn sqlite3_free(p: *mut c_void);
                pub fn sqlite3_libversion_number() -> c_int;
            }"#,
            &Options::default(),
        );
        let lines: Vec<&str> = plan.checks.iter().map(|c| c.assertion.as_str()).collect();
        assert_eq!(
            lines,
            [
                "_Static_assert(__builtin_types_compatible_p(__typeof__(&sqlite3_open_v2), \
                 __typeof__(int (*)(__typeof__(const char *), __typeof__(__typeof__(sqlite3 *) *), \
                 int, __typeof__(const char *)))), \"sqlite3_open_v2 is not declared as \
                 __typeof__(int (*)(__typeof__(const char *), __typeof__(__typeof__(sqlite3 *) *), \
                 int, __typeof__(const char *)))\");",
                "_Static_assert(__builtin_types_compatible_p(__typeof__(&sqlite3_free), \
                 __typeof__(void (*)(__typeof__(void *)))), \"sqlite3_free is not declared as \
                 __typeof__(void (*)(__typeof__(void *)))\");",
                "_Static_assert(__builtin_types_compatible_p(__typeof__(&sqlite3_libversion_number), \
                 __typeof__(int (*)(void))), \"sqlite3_libversion_number is not declared as \
                 __typeof__(int (*)(void))\");",
            ]
        );
    }

    #[test]
    fn a_callback_variadic_and_renamed_type_are_spelled_in_c() {
        let options = Options {
            c_names: [("Embedder".to_string(), "dl_embedder".to_string())].into(),
            ..Options::default()
        };
        let callback: Type = syn::parse_str(
            "Option<unsafe extern \"C\" fn(*mut c_void, c_int, *const Embedder) -> c_int>",
        )
        .unwrap();
        assert_eq!(
            c_type(&callback, &options).unwrap(),
            "__typeof__(int (*)(__typeof__(void *), int, __typeof__(const dl_embedder *)))"
        );
        let plan = planned(
            "extern \"C\" { fn sqlite3_db_config(db: *mut sqlite3, op: c_int, ...) -> c_int; }",
            &options,
        );
        assert!(
            plan.checks[0]
                .assertion
                .contains("__typeof__(int (*)(__typeof__(sqlite3 *), int, ...))"),
            "{}",
            plan.checks[0].assertion
        );
    }

    #[test]
    fn constants_and_aliases_are_checked_only_in_bindings() {
        let src = "pub const SQLITE_OK: i32 = 0; pub const SQLITE_X: i32 = -1;
                   pub const SQLITE_VERSION: &CStr = c\"3.51.3\";
                   pub type sqlite3_int64 = ::core::ffi::c_longlong;
                   pub struct sqlite3_vfs { pub iVersion: c_int }";
        assert_eq!(planned(src, &Options::default()), Plan::default());
        let plan = planned(src, &bindings());
        let names: Vec<&str> = plan.checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["SQLITE_OK", "SQLITE_X", "sqlite3_int64"]);
        assert_eq!(
            plan.checks[1].assertion,
            "_Static_assert((SQLITE_X) == (-1LL), \"SQLITE_X is not -1\");"
        );
        let unchecked: Vec<&str> = plan.unchecked.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(unchecked, ["SQLITE_VERSION", "sqlite3_vfs"]);
    }

    #[test]
    fn a_static_array_is_compared_by_its_element() {
        let plan = planned(
            "extern \"C\" { pub static sqlite3_version: [c_char; 0usize]; \
             pub static mut sqlite3_temp_directory: *mut c_char; }",
            &Options::default(),
        );
        assert!(plan.checks[0]
            .assertion
            .contains("__typeof__(sqlite3_version[0]), char)"));
        assert!(plan.checks[1]
            .assertion
            .contains("__typeof__(sqlite3_temp_directory), char *)"));
    }

    /// The extern blocks of a test module count: a declaration a test makes
    /// is as unchecked as any other.
    #[test]
    fn nested_modules_are_read() {
        let plan = planned(
            "mod tests { extern \"C\" { fn ggml_cpu_has_avx2() -> i32; } }",
            &Options::default(),
        );
        assert_eq!(plan.checks.len(), 1);
    }

    #[test]
    fn a_skip_must_name_a_declaration() {
        let src = "extern \"C\" { fn f() -> c_int; }";
        let skip = |names: &[&str]| Options {
            skip: names.iter().map(|s| s.to_string()).collect(),
            ..Options::default()
        };
        assert_eq!(planned(src, &skip(&["f"])).checks, vec![]);
        let err = plan(&syn::parse_file(src).unwrap(), &skip(&["g"])).unwrap_err();
        assert!(err.contains("\"g\""), "{err}");
    }

    #[test]
    fn a_type_with_no_c_spelling_is_an_error_not_a_guess() {
        let err = plan(
            &syn::parse_file("extern \"C\" { fn f(s: &str); }").unwrap(),
            &Options::default(),
        )
        .unwrap_err();
        assert!(
            err.contains("fn f: a type with no C spelling here: a reference"),
            "{err}"
        );
    }
}
