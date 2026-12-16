# Rust's C declarations, compiled against their header

Rust calls a C function through a declaration it writes itself
(`extern "C" { fn f(...) -> ...; }`). The compiler takes that
declaration on trust. If it disagrees with the C side, for example an
argument that is `u32` in Rust and `size_t` in C, or a constant whose
value moved, the program still builds and the call is undefined
behaviour. `header_check_test` makes such a disagreement a build failure.

## What it does

`header_check` reads a Rust file with `syn` and writes a C file. That
file includes the header and holds one `_Static_assert` per declaration:

- **a function**: its address has the type the Rust declaration
  describes, as
  `__builtin_types_compatible_p(__typeof__(&f), int (*)(const char *, ...))`;
- **a static**: its type, or for an array its element's type;
- **with `bindings = True`**, as for a file bindgen wrote: **an integer
  constant** has the same value as the header's macro, and **a type
  alias** names the same C type.

`header_check_test` compiles that file with the target's C toolchain in a
`cc_test`. A declaration that does not match fails the build, with a
message naming the declaration and the type the Rust side gave it:

```
error: static assertion failed due to requirement '__builtin_types_compatible_p(
  const char *(*)(const struct dl_embedder *),
  const char *(*)(struct dl_embedder *))':
  dl_embedder_device is not declared as ...
```

It reads every `extern` block in the file, test modules included, and
ignores `#[cfg]`: the header must declare what every configuration of
the file declares.

## How Rust types are spelled in C

`c_int` and its family are the C types of the same name; `i32` and the
other fixed-width integers are `int32_t` and its family; `usize` is
`size_t`; `*const T` is `const T *`; `Option<extern "C" fn>` is a
function pointer; `()` as a return is `void`. Any other name is taken as
the C name of the same type, unless `c_names` maps it (`Embedder` to
`dl_embedder`). A type with no C spelling here (a reference, a slice, a
tuple) is an error, not a guess.

The comparison is the C compiler's, so it is exact: `long` and
`long long` differ even where both are 64 bits, and so do `char *` and
`const char *`. It ignores top-level qualifiers, so a `static` whose C
type is `const` matches a Rust `static`.

## What it does not check

- **A struct's layout.** The SQLite bindings' 39 structs are listed as
  not checked in the generated file. No first-party code uses one.
- **A string constant.** `SQLITE_VERSION` and its kind are listed too.
- **Anything in `skip`**, each with its reason in the BUILD file.

## Where it is used

- `//third-party/doltlite:bindings_match_header`: the bindings
  `libsqlite3-sys` compiles, which bindgen made from stock SQLite's
  header, against the header of the doltlite every binary links. Every
  Rust caller of SQLite's C API goes through these bindings, or through
  rusqlite, which uses them; `scripts/lint_repo.py` check 27 refuses a
  hand-written one. Its `skip` names the few that differ and why.
- `//datalib/backend/embedder:ffi_matches_header`: the embedder's
  declarations of its C shim and of ggml's CPU feature probes.

A new set of hand-written C declarations gets a `header_check_test`
beside it.
