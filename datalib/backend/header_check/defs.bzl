"""`header_check_test`: a `cc_test` that compiles only if the C
declarations in a Rust file match a C header (README.md).

    load("//datalib/backend/header_check:defs.bzl", "header_check_test")

    header_check_test(
        name = "ffi_matches_header",
        rust = "src/lib.rs",
        headers = ["datalib/backend/embedder/csrc/embedder.h"],
        deps = [":embedder_shim"],
        c_names = {"Embedder": "dl_embedder"},
    )
"""

load("@rules_cc//cc:defs.bzl", "cc_test")

def header_check_test(
        name,
        rust,
        headers,
        deps,
        rust_member = None,
        bindings = False,
        c_names = {},
        skip = {},
        copts = [],
        **kwargs):
    """Compiles `rust`'s C declarations against `headers`.

    Args:
      name: the `cc_test`.
      rust: the Rust file, or a directory holding it (`rust_member`).
      headers: what the generated C file `#include`s, as `deps` expose them.
      deps: the `cc_library` targets that provide `headers`.
      rust_member: the file's name inside `rust`, when `rust` is a directory.
      bindings: also check the file's top-level integer constants and type
        aliases, as bindgen writes them.
      c_names: Rust type name to the C name of the same type.
      skip: declaration name to the reason it is not checked.
      copts: more flags for the C compile.
      **kwargs: passed to the `cc_test`.
    """
    path = "$(execpath %s)" % rust
    if rust_member:
        path += "/" + rust_member
    args = ["--rust", path, "--out", "$@"]
    for header in headers:
        args += ["--header", header]
    if bindings:
        args.append("--bindings")
    for rust_name, c_name in sorted(c_names.items()):
        args += ["--c-name", "%s=%s" % (rust_name, c_name)]
    for skipped in sorted(skip):
        args += ["--skip", skipped]
    # The generator is in `srcs`, not `tools`, so it is the build's one
    # copy and not a second, exec-configuration one (docs/dev/ci.md § "A
    # `[for tool]` suffix").
    native.genrule(
        name = name + "_c",
        srcs = [rust, "//datalib/backend/header_check"],
        outs = [name + ".c"],
        cmd = "$(execpath //datalib/backend/header_check) " + " ".join(args),
    )
    cc_test(
        name = name,
        size = "small",
        srcs = [name + ".c"],
        # The address of a deprecated function is still a declaration to
        # check.
        copts = ["-Wno-deprecated-declarations"] + copts,
        deps = deps,
        **kwargs
    )
