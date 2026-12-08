# Repo history: what git cannot tell you

Facts about how this tree came to be that a reader cannot recover from
`git log` alone. Add a note here when you learn one; keep each to a
paragraph. Dated audits live in [`audits/`](audits/).

## Two placeholder git identities

`git shortlog` without `.mailmap` shows two authors who are not people:

- **`Test <test@example.com>`, 123 commits, 2026-05-13 → 2026-05-28.**
  Thad, working in a Sculptor sandbox whose `user.name`/`user.email`
  were never set. Every one of them is on `main`, in Thad's timezone,
  interleaved with his own commits on the same work (the M1 Slack port,
  the ETL crate split, the chatgpt/anthropic port, JSONB payloads), and
  118 carry a `Co-authored-by: Sculptor` trailer. Qi's first commit is a
  week after the last of these.
- **`x <x@y.z>`, one commit, `37dfab80`, 2026-07-31.** Qi, from an `mngr`
  agent sandbox: a CI probe on the `mngr/musl-bridge` branch, between two
  of Qi's commits and merged by Qi as PR #105.

The root `.mailmap` maps both to their owners so `shortlog` and `blame`
read right. History was left as it is on purpose — rewriting `main` is
off the table (see "Git: prefer merges over rebases" in `AGENTS.md`).

## blake3 is built with its SIMD code, so never with `pure`

blake3's `pure` feature leaves out its C and assembly kernels: NEON on
arm64, AVX-512 on x86-64 (SSE and AVX2 survive there as Rust). On an
Apple M4 that halves hashing speed, and blake3 hashes every file the
fingerprint cache records and every blob in the store. `pure` was
dropped on purpose in `175b51b3e` (Sep 30, 2026) and came back by
accident in `7966e3a6d` (Oct 9), when the per-crate `Cargo.toml` files
were folded into one; a profile of an ingest found it a month later.
The hashes are the same either way, so no stored hash moved.
`//datalib/backend/etl/files:blake3_simd_test` fails to link
without the kernel. Turning NEON on surfaced a clash CI does not build:
doltlite embeds blake3's portable C, and on aarch64 the blake3 crate
exports `blake3_compress_in_place_portable` too, so the static musl
link saw it twice. doltlite's amalgamation also turned its own SIMD
kernels off, so it hashed every chunk with the portable code. For a
while our build renamed doltlite's BLAKE3 symbols and compiled its
kernels itself; since doltlite 0.51.13 the amalgamation does both
(`third-party/doltlite/README.md` §"BLAKE3's SIMD kernels").

## The index group's three names

The untyped group that holds the grid and the search index was
`unified_index`, then `unified_document_index`, and is now
`unified_grid_and_search_index` (Nov 2026). It was renamed the second
time because the search index's tables had moved into the grid
index's file, so the group was no longer only a document index. Older
plans, audits and commit messages use the names of their day. The
data, the config, the applet's command and its `/applet/…` URLs all
still answer to both old names: `datalib_migrate_config::index_name`
rewrites the config, and `datalib-http`'s `config_upgrade::move_index_dir`
moves the folder at boot.

## `datalib-pipeline` lives in `dag/`

The runner's binary was called `datalib-dag` until 2026-11, when it was
renamed `datalib-pipeline` and every action became a verb (`sync`,
`check`, `reset`, `free-disk-space`, `serve`; `free-disk-space` became
`compact` in 2026-12, with the app's route and button). The crate kept its name,
`datalib_dag`, and its directory, `datalib/backend/dag/`, because "DAG"
still describes the code; only what a person types changed. The step
protocol's variables keep the old prefix too (`DATALIB_DAG_NOW`,
`DATALIB_DAG_PARAMS`, …), since every custom step reads them. No
`datalib-dag` alias was shipped: few people ran it on its own. Audits
and completed plans written before the rename still say `datalib-dag`.

## `DATALIB_STEP_SANDBOX=off` exists for gVisor

The Linux network hold (`datalib_step_sandbox`) installs its seccomp
filter with `SECCOMP_FILTER_FLAG_NEW_LISTENER`, so the runner can report
each refused call with the process that made it. gVisor, the kernel
Modal's sandboxes and Imbue Studio's workspaces run on, accepts no
seccomp flag but `TSYNC`, so there the `seccomp` call fails with
`EINVAL` and every step or applet with `network = "none"` failed at its
start with "start the step's sandbox: Invalid argument (os error 22)"
while the ingest steps ran (first seen in the minds evals on 2026-12-08,
with v0.59.0 and v0.60.0). The setting turns the hold off for such a
machine; it is not a general knob, and a step that runs with it is held
to nothing.
