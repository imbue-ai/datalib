# doltlite (bazel-vendored)

This directory wires **doltlite** — a SQLite fork with content-addressed
prolly-tree storage and `dolt_commit()` / `dolt_log()` SQL functions —
into the Rust build as a statically-linked dependency. After the build,
every binary that touches sqlx-sqlite ships doltlite inside itself; no
runtime `brew install`, no system libsqlite3 dependency.

This page is about the vendoring, and what each pin brought us. What
the engine does is [`docs/dev/doltlite.md`](../../docs/dev/doltlite.md).

## Dependency graph

```
   MODULE.bazel
       │
       │  http_archive(name="doltlite_amalgamation", sha256="…")
       ▼
   @doltlite_amalgamation//
       (extracted zip: doltlite.c + doltlite.h)
       │
       │  exports_files(...) from amalgamation.BUILD
       ▼
   //third-party/doltlite:rename_amalgamation
       (genrule: doltlite.{c,h}  →  sqlite3.{c,h})
       │
       ▼
   //third-party/doltlite:sqlite3
       (cc_library — compiles sqlite3.c into libsqlite3.a)
       │
       ├─────────────────────────────┐
       │                             │
       │  crate.annotation(          │  deps=[":sqlite3"]
       │    crate="libsqlite3-sys",  │
       │    deps=[":sqlite3"])       ▼
       │                     //third-party/doltlite:doltlite
       │                         (cc_binary — the CLI, for tests
       │                          and hand-inspecting raw stores)
       │
       │  //third-party/doltlite:libdoltlite.{so,dylib}
       │      (cc_binary — sqlite3.c again, as a shared library; ships
       │       in the release tarball's lib/, not on the musl platforms)
       │                             ▲
       │                             │  srcs=[shell.c]
       │                     @doltlite_autoconf//
       │                         (tarball; we take only its
       │                          pre-generated ext/wasm/.../shell.c)
       │                             ▲
       │                             │  http_archive(name="doltlite_autoconf")
       ▼                        MODULE.bazel
   @datalib_crates//:libsqlite3-sys
   @datalib_crates//:sqlx-sqlite
   …all the way up to the binaries.
```

The two `http_archive`s must name the same doltlite release;
`//tools:version_pins_test` checks that they and `DOLTLITE_VERSION`
agree.

## BLAKE3's SIMD kernels

doltlite names every chunk it stores by its BLAKE3 hash, and hashes
again on the way back in to check what it read. The amalgamation
embeds BLAKE3 1.8.5 with its dispatcher, which asks the CPU at run time
which kernel it can run, and its SIMD kernels: SSE2, SSE4.1, AVX2 and
AVX-512 on x86_64, each compiled for its own instructions inside the
one file, and NEON on aarch64. An x86 CPU without AVX2 still runs: the
dispatcher picks the widest kernel it has. It names every BLAKE3 symbol
`doltlite_<name>`, so the Rust `blake3` crate's own kernels, under the
plain names, never meet it in a static musl link. Nothing here compiles
a kernel: `:sqlite3`, `libdoltlite` and the reader wheels
(`scripts/release/compile_reader_library.sh`) each compile the one file.

The kernels matter. On the portable code alone, a 1.46 GB Lightroom
catalog's ingest spent over 40% of its writer thread hashing.

`:blake3_kernels_test` checks doltlite's hashing against BLAKE3's own
test vectors, that the dispatcher has a SIMD kernel to pick, and that
`@blake3_c`, which supplies the vectors and the header the test
declares BLAKE3's functions with, is the version the amalgamation
embeds.

## Our one patch

[`drain_waits_for_readers.patch`](drain_waits_for_readers.patch) makes a
transaction of more than 64 MB wait for a reader. Doltlite writes such a
transaction's chunks to the store before it commits, and upstream tries
for the lock that takes for about 0.1 s and never asks the busy handler
(dolthub/doltlite#6638). A reader catching up with a store that has grown
by hundreds of megabytes holds the lock for longer, and the transaction
failed with `database is locked`. Patched, it takes the lock the way
`COMMIT` does. `MODULE.bazel` applies it to the amalgamation, so the
library, the CLI, `libdoltlite` and the reader wheels all have it; the
PyPI `doltlite` wheel is upstream's and does not.

**A bump re-applies it.** Where it no longer applies, look at whether
#6638 is fixed. If it is, delete the patch, and
`locks::a_transaction_past_64_mb_waits_out_the_busy_timeout_for_a_reader`
in `doltlite_facts_test` still has to pass.

## How caching works

Each arrow above is a Bazel action with its own cache entry:

- **Fetch** the zip: keyed on the http_archive `sha256`. Once per
  workstation, forever, until the pin changes.
- **Genrule** to rename: keyed on the source file digests. Trivial cost.
- **cc_library** compile: keyed on `sqlite3.c`'s digest + the C
  toolchain hermetic key. One ~30-second compile per (toolchain,
  doltlite-version) pair, then cached in `bazel-out/` and (if
  configured) on RBE.
- **libsqlite3-sys** Rust compile: pulls the cc_library output as a
  native dep. Recompiles only when libsqlite3-sys's source or our
  cc_library output moves.

In normal day-to-day edits to Rust code, none of these actions re-run.

## Upgrading doltlite

A version lives in **four** places and they must all move together:

| # | Location |
|---|----------|
| 1 | `MODULE.bazel` → `http_archive(name = "doltlite_amalgamation")` — the library |
| 2 | `MODULE.bazel` → `http_archive(name = "doltlite_autoconf")` — the CLI's `shell.c` |
| 3 | `BUILD.bazel` → `DOLTLITE_VERSION` |
| 4 | `pyproject.toml` → `doltlite==…`, dolthub's PyPI wheel, behind `import doltlite` in the Python docs; then regenerate `requirements.txt` (AGENTS.md §"Python deps") |

and two files ride along: `LICENSE.md` and `APACHE_LICENSE`, upstream's
notices at the pinned version, which every release ships under
`licenses/doltlite/` (DoltLite is Apache-2.0). Neither archive carries
them, so re-fetch both from the release's tag when you bump.

Steps:

1. Find the new release: <https://github.com/dolthub/doltlite/releases>,
   the newest one published **at least 7 days ago**. Nothing bumps
   doltlite for us, so this is the same wait Dependabot's `cooldown`
   (`.github/dependabot.yml`) and `cargo-update.yml` keep for the
   dependencies they bump ([`first_time_dev.md`](../../docs/dev/first_time_dev.md)
   § "Version policy").
2. You need **two** assets, at the same version:
   - `doltlite-amalgamation-X.Y.Z.zip` — the library (`doltlite.{c,h}`).
   - `doltlite-autoconf-X.Y.Z.tar.gz` — for its pre-generated `shell.c`
     only. The amalgamation is library-only (no `main()`), so the CLI
     has to come from here.
3. Check the BLAKE3 the new amalgamation embeds: grep
   `BLAKE3_VERSION_STRING` in it, and move `@blake3_c` in
   `MODULE.bazel` to that version (`:blake3_kernels_test` fails until
   they agree, and fails too if the release stops dispatching a SIMD
   kernel).
4. Check the chunk-store format before anything else: grep
   `CHUNK_STORE_VERSION` in the old and new `doltlite.c`. A different
   number means every existing `.doltlite_db` is refused at open — a
   migration, not a bump ([`docs/dev/doltlite.md` § Versions](../../docs/dev/doltlite.md#versions-the-storage-format-and-what-each-pin-brought)).
5. Compute both sha256s:
   ```sh
   curl -fsSL <url> | shasum -a 256
   ```
6. Update `urls` + `sha256` + `strip_prefix` in **both** `MODULE.bazel`
   `http_archive`s, and the version line in the comment above them. If
   the fetch then fails on [our one patch](#our-one-patch), see there.
7. Bump the `DOLTLITE_VERSION` constant at the top of `BUILD.bazel`.
   It feeds `-DDOLTLITE_VERSION` into both the library and the CLI.
8. `bazelisk test //tools:version_pins_test
   //third-party/doltlite:cli_version_test
   //third-party/doltlite:blake3_kernels_test` — the pins agree, and the
   CLI links and its dolt-SQL surface works. Not every release
   reaches PyPI (0.50.5–0.50.7 never did); pick one that did.
9. Run what holds the engine facts:
   `//datalib/backend/doltlite_facts:doltlite_facts_test` (one test per
   single-process fact, a module per section of `doltlite.md`) and
   `//datalib/backend/etl:doltlite_two_process_test` (a writer and a
   reader in two processes), and
   `//datalib/backend/doltlite_facts:python_package_test` and
   `:python_reader_test` (the PyPI wheel at the new pin, and the shipped
   library). A PR that moves the pin also runs `reader-wheels.yml`, which
   compiles it on glibc 2.17, musl and a Mac and reads a store under each
   ([`release_steps.md`](../../docs/dev/release_steps.md) §"The reader wheels").
   Where a fact moved, fix
   [`docs/dev/doltlite.md`](../../docs/dev/doltlite.md) first, then the
   test, and add a row to [What each pin brought](#what-each-pin-brought)
   saying what the new pin gave us.
   A failed count assertion elsewhere may be upstream getting *more*
   right; check before calling it a regression.
10. Classify every function the new engine registers.
   `//datalib/backend/sql_guard:sql_guard_unittests` lists them on a
   guarded connection and fails on any name that is on neither
   `ALLOWED_FUNCTIONS` (what `/sql` may call) nor the test's
   `REFUSED_FUNCTIONS`. Read what a new one does in `doltlite.c` before
   allowing it: a read-only open does not stop a function writing
   (`dolt_dump` writes a file at any path), so the allowlist is the only
   thing that does.
11. Run `//third-party/doltlite:bindings_match_header`, which compiles
   the SQLite bindings every Rust caller uses (`libsqlite3-sys`'s, made
   from stock SQLite's header) against the new `sqlite3.h`. A function
   whose type moved, or a constant whose value did, fails it by name.
   Where the new value is right and the bindings' wrong, add the name to
   `BINDINGS_WRONG_FOR_DOLTLITE` in `BUILD.bazel` with its reason, and
   move any caller off it (`scripts/lint_repo.py` check 27 refuses one).
12. Then `bazelisk test //...`: every store open goes through the new
   engine.

## What each pin brought

What the recent pins were taken for, newest first:

| version | what it brought us |
|---|---|
| 0.51.20 | a bulk load takes about 20% less time than on 0.51.19; commits, an FTS5 build, reads, diffs and `dolt_gc` are the same within noise (2 runs each on a busy Mac, CLIs at `-O2`). Two processes creating one store at the same moment no longer race (dolthub/doltlite#6580), and an out-of-bounds read of a corrupt index record is fixed (#6597). It saves a checkpoint every 2,048 chunks of log again, as before 0.51.19. New table-valued functions: `dolt_json_diff` and `dolt_merge_bases` |
| 0.51.19 | writes about 15% faster: a bulk load, 40 one-commit runs that each touch 1% of 200k rows, and an FTS5 build each took 14–18% less time than on 0.51.16, reads and `dolt_gc` the same (3 runs each, CLIs at `-O2`). An FTS5 query on a store another process commits to no longer reads half of a newer commit and fails `fts5: corruption found` (dolthub/doltlite#6494); our pinned readers were not exposed. `dolt_merge('--squash', b)` no longer commits, as in git; `draft.rs` passes `--no-commit` and is unchanged |
| 0.51.16 | a read-only open replays the store without holding its read lock (dolthub/doltlite#5257), so a writer's commit does not wait for a reader to finish opening a large store. Its PyPI wheel's `import doltlite` raises `DoltliteLoadError` where it did not take over the `sqlite3` module |
| 0.51.13 | the amalgamation compiles BLAKE3's SIMD kernels itself (dolthub/doltlite#4956) |
| 0.51.12 | a plain SQLite file in WAL mode is checkpointed by itself (dolthub/doltlite#4402), and a writer waiting on one gets in between another process's transactions |
| 0.50.16 | a plain SQLite file honours `journal_mode` (dolthub/doltlite#3740). It does not reuse chunks 0.50.14 or earlier wrote ([`docs/dev/doltlite.md` § Versions](../../docs/dev/doltlite.md#versions-the-storage-format-and-what-each-pin-brought)) |
| 0.50.0 | the beta and its frozen format |

## Files in this package

| Path                        | Purpose                                                                |
|-----------------------------|------------------------------------------------------------------------|
| `BUILD.bazel`               | `DOLTLITE_VERSION` + shared defines, `rename_amalgamation` genrule, `sqlite3` cc_library, `bindings_match_header` and `BINDINGS_WRONG_FOR_DOLTLITE`, `doltlite` CLI cc_binary, `libdoltlite` shared library, `library_copts` (the flags, for the reader wheels' compile), `cli_version_test`. |
| `amalgamation.BUILD`        | BUILD file injected into the `@doltlite_amalgamation//` external repo. |
| `blake3.BUILD`              | BUILD file injected into the `@blake3_c//` external repo: BLAKE3's header and test vectors, for `blake3_kernels_test`. |
| `blake3_kernels_test.c`     | doltlite's BLAKE3 against BLAKE3's test vectors, with a SIMD kernel to dispatch to. |
| `autoconf.BUILD`            | BUILD file injected into the `@doltlite_autoconf//` external repo; `:shell_c` is `shell.c` copied away from the tarball's own `sqlite3.h`. |
| `cli_version_test.sh`       | Smoke-tests the built CLI: that it links, runs, and has a real dolt-SQL surface. Its `--version` check compares `DOLTLITE_VERSION` with itself, so pin drift is `//tools:version_pins_test`'s job. |
| `drain_waits_for_readers.patch` | [Our one patch](#our-one-patch) to the amalgamation. |
| `libsqlite3-sys.patch`      | Absolutize `$(BINDIR)`-derived paths inside libsqlite3-sys's build.rs. |
| `LICENSE.md`, `APACHE_LICENSE` | Upstream's notices at the pinned version; shipped in every release's `licenses/doltlite/`. |
| `README.md`                 | This file.                                                             |
