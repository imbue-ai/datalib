# Plan: the runner downloads what a step needs

**Status: built (2026-12-09), kept as the record of what was decided
and why.** The three PRs of §"What to build, in order" landed: #2408,
#2413 and the PR that moved this file here. The Claude Doc it was
reviewed in (<https://claude.ai/artifact/D1PsetzCtEaHW9D6WuCQnf>) is no
longer kept up to date. Where the build departed from it:

1. There is no `PinnedModel::path()` or `PinnedModel::needs_file()`.
   `PinnedModel::relative_path()` is joined to the models folder,
   `datalib_embedding_models::find` reads a file without downloading it,
   and `datalib-step`'s `Emitter::needs_file` prints the line, because
   `datalib_runtime` takes no first-party dependency.
2. A Perseus `render_markdown` names its files only when its params set
   `alignment_pairs`; without them it reads no model.
3. Open question 3 went the recommended way: the search applet only
   reads. Questions 1, 2, 4 and 5 stay as they were: every config
   Datalib writes still says `network = "any"`, though the TNG fixture
   holds its `embed` steps to `"none"`.

## The problem

A local `embed` step cannot run with `network = "none"` today, only because it downloads its model itself the first time. Three programs keep the network for the same reason:

1. **`embed`** downloads EmbeddingGemma 2 (about 300 MB) and, for `embed_images`, its image projector, the first time it runs on a machine.
2. **Perseus's `render_markdown`** downloads Ancient-Greek-BERT for sentence alignment.
3. **The search applet** (`unified_grid_and_search_index`) downloads EmbeddingGemma 2 the first time someone searches by meaning.

Each of them reads only what is on disk after that first download. Holding them to no network would cost nothing, if something else put the files in place before they start.

This plan has the step name the files it needs, and the runner download them. The step then runs with no network. #2277 already promised this, in one line under "Not yet".

Since #2406, the network hold is opt-in: every config Datalib writes says `network = "any"`, because the Linux hold fails under gVisor. This plan doesn't change that default. It makes `"none"` work for the steps above, for anyone who sets it.

## What exists today

Every model file is already pinned in code, to a HuggingFace repo, a commit and a sha256. Two folder layouts hold them, and four places download them.

| Files | Pinned in | Kept in | Downloaded by |
| --- | --- | --- | --- |
| EmbeddingGemma 2 and its image projector | `datalib_runtime::models::PINNED_MODELS` | the library's own `unified_grid_and_search_index/models` if that folder exists, else `~/.cache/qmd/models/hf_<owner>_<file>` (`embedding_models::models_dir_for`) | `embed`, `embed_images`, the search applet's `ModelGate`, `datalib-step pull-models`; all through `embedding_models::ensure_models` |
| Ancient-Greek-BERT (3 files) | `perseus_render::render::align::embed::PINNED_FILES` | `~/.cache/datalib/models/<repo>/<commit>/<file>` | perseus's `render_markdown`, through `datalib_fetch::download_verified` |
| The CUDA module (Linux only) | the runtime manifest | `~/.cache/datalib/cuda/<asset>/` | `datalib-step`, through `datalib_fetch::ensure_cuda_module` |

The first row's folder and file names come from qmd. Datalib once ran qmd, a Node program, to embed, and kept its layout so its downloads could be reused. Nothing runs qmd now.

The Docker image bakes EmbeddingGemma 2 into `/root/.cache/qmd/models`, and the Modal image does the same (`datalib_step/lib/src/modal.rs`).

The library's own `models` folder exists only for tests. The e2e fixture puts the model there so a test downloads nothing.

## The design

A step's `--prepare` run prints one line for each file the step will need. When `--prepare` exits, the runner downloads whatever is missing and checks each file's sha256. Only then does it start the step's runs, which find the files in place and never download.

### What the step prints

One `needs_file` event per file, on stdout, beside the outcome line `--prepare` already prints:

```json
{"event":"needs_file","from":"huggingface","repo":"ggml-org/embeddinggemma-2-GGUF","revision":"6ea3e3a309d12a4779cfda98b8c19800d2d5da71","file":"embeddinggemma-2-Q8_0.gguf","sha256":"2188ac1d…"}
```

The line names a pin, not a URL or a path:

1. **No URL.** The runner builds it: `https://huggingface.co/<repo>/resolve/<revision>/<file>`. It refuses a `revision` that is not a 40-character commit, or a `repo` or `file` with `..` or anything but a name's characters. A step held to no network therefore cannot make the runner send what it read to a host of its choosing.
2. **No path.** The runner chooses where the file goes (next section). A step held to its own folder cannot make the runner write anywhere else.

`from` is a closed set with one member, `huggingface`. A new place to download from is a new member, added to the runner on purpose.

### What the runner does

1. It reads the `needs_file` lines of each step's `--prepare` and keeps them in memory, for as long as the runner runs.
2. Before each run of the step, it checks that each file is in place with its sha256. It hashes a file only when its size or modification time changed since the last check, as `ensure_models` does now.
3. It downloads a file that is missing or hashes wrong with `datalib_fetch::download_verified`, the code perseus already uses: retries, a partial file renamed into place only once it verifies.
4. A download that fails fails the step's run without starting it, with the error naming the file and the step. The next run tries again.
5. Downloads show in the step's progress line, so a first run that downloads 300 MB doesn't look stuck.

The runner still names no program: any program may print `needs_file` lines, a package's included.

### What the step does

It finds each file at the path the shared function gives (next section). It never downloads. A missing file is an error that names the file, which can happen only if the step ran without the runner, for example by hand.

## Where the files go

Every pinned model file goes in one place, shared by every library on the machine:

```
~/.cache/datalib/models/<repo>/<revision>/<file>
```

`$XDG_CACHE_HOME/datalib/models/…` when that variable is set, through `datalib_runtime::cache::cache_dir`, which the Node runtime and Ancient-Greek-BERT already use. EmbeddingGemma 2 lands at `~/.cache/datalib/models/ggml-org/embeddinggemma-2-GGUF/6ea3e3a…/embeddinggemma-2-Q8_0.gguf`.

### One type and one function for every pin

1. **One type.** `datalib_runtime::models::PinnedModel` (repo, revision, file, sha256) becomes the type of every pinned model file. Perseus's `PINNED_FILES` becomes three of them.
2. **One function.** `PinnedModel::path()` gives the file's path in the cache. The step, the search applet, the runner and `datalib-step pull-models` all call it, so they agree on where a file is without passing a path between them.
3. **One event.** `PinnedModel::needs_file()` writes the `needs_file` line from the pin, so a step cannot print a pin that differs from the one it reads.

The runner already links `datalib_runtime`. It gains `datalib_fetch` (and through it `reqwest` and `rustls`), which the server already links for the Node runtime. It learns nothing about embedding.

Naming each file by its commit means two builds pinned to different commits keep both copies side by side. Neither overwrites the file the other is reading.

### What goes away

1. `~/.cache/qmd/models` and qmd's `hf_<owner>_<file>` names. Nothing reads them any more. Each machine downloads EmbeddingGemma 2 once more, about 300 MB. The old folder is left for the person to delete; the release notes say where it is and that it is safe to delete.
2. `embedding_models::models_dir_for(root)`, the library's own `unified_grid_and_search_index/models` folder, and `datalib-step`'s `--models-dir` flags. One variable, `DATALIB_MODELS_DIR`, names another models folder; a test sets it, or passes the folder in, to a folder that holds a link to Bazel's copy of the model at its `<repo>/<revision>/<file>`.
3. `DATALIB_QMD_MODELS_NO_FETCH`, the retired name of `DATALIB_MODELS_NO_FETCH`.
4. Every mention of the qmd folder in the Dockerfile, the Modal image (`modal.rs`), `.github/workflows/cuda.yml`, `third-party/embedding_models/BUILD.bazel` and the docs (`docker.md`, `first_time_dev.md`, `testing.md`, `embed_on_modal.md`, `docs/user/docker.md`). The Docker and Modal images bake the model at its new path.
5. The search keys `qmd:` and `qmd_vsearch:`, older spellings of free text, and everything that reads them: the parser's case in `unified_grid_and_search_index/src/query.rs`, the reserved names in `etl/macros/src/portable_search.rs`, the Search card's handling in `ui/src/cards/search.ts`, and their tests. A search saved with either is then refused, naming the key, as any key the table lacks is.
6. The two pins nothing loads, the query-expansion model and the Qwen3 reranker, which only qmd could use, from `PINNED_MODELS` and from `third-party/embedding_models/BUILD.bazel`.

## The search applet

The search applet stops downloading and only reads the model, at `PinnedModel::path()`. Searching by meaning needs vectors, and only an `embed` step makes them. Before any `embed` runs, the runner has already put the model in place, at the same path the applet reads.

When the file isn't there, `ModelGate` answers as it does now while the model downloads: searching by words works, and searching by meaning says the model is not on this machine yet. The message changes from "is being fetched" to "is downloaded by the next sync of a source that is searched by meaning". That case means vectors without a model on this machine: a library copied from another machine, or one whose `embed` steps are all turned off.

The search applet can then run with `network = "none"` too. Applets take no verbs today, so this adds nothing to how the gateway starts one.

The alternative is for the gateway to run the applet with `--prepare` and download what it names, as the runner does for steps. That is a new verb for applets, for a case only a copied library reaches. It is listed under the open questions.

## Existing libraries

Nothing in a config changes. Every step keeps the `network` it has, `"any"` for all of them since #2406, and a step that still has the network simply never needs it for its model.

What a person notices after upgrading:

1. **One download of the model per machine.** The first start of the new build runs each `embed`'s `--prepare`, and the runner downloads EmbeddingGemma 2 (about 300 MB) into the new folder before the first `embed` runs. A library with `embed_images` also downloads the image projector. The step's progress line says so while it downloads.
2. **Searching by meaning waits for that download.** Until it ends, the search applet says the model is not on this machine yet; searching by words works throughout.
3. **`~/.cache/qmd/models` stays on disk** until the person deletes it. Nothing reads it.
4. **Ancient-Greek-BERT is not downloaded again**: perseus already keeps it at its new path.

An older build on the same machine, such as a pinned one Minds runs, keeps reading the qmd folder. The two builds don't share a copy, and neither breaks the other.

## What to build, in order

Three PRs, each shippable alone.

1. **One folder for every pinned model.** `PinnedModel::relative_path()` under `~/.cache/datalib/models/`, perseus's files moved onto `PinnedModel`, and everything under "What goes away" removed. The step and the applet still download for themselves, now through one function, at the new path. Tests: the path for a pin; the models folder with and without `DATALIB_MODELS_DIR`; the e2e suite, `dev_tng` and the applet tests reading the model from a models folder they lay out.
2. **The runner downloads what `--prepare` names.** The `needs_file` event in `datalib_step_protocol`; the runner reads it, checks each file before a run, downloads what is missing, and fails the run when a download fails. Tests: a stub step that prints `needs_file` and runs with `network = "none"` finds its file in place; a `revision` that is not a commit and a `file` with `..` are refused; a failed download fails the run and names the file. The tests serve the file from a local server, at an address the runner takes from a test-only setting. `step_protocol.md` §"Prepare" and the runner's README say what the runner does.
3. **`datalib-step` stops downloading.** `embed`, `embed_images` and perseus's `render_markdown` print `needs_file` from `--prepare` and only read. The search applet only reads. Tests: each one's `--prepare` prints exactly its pins; `embed` run with `network = "none"` on a mac, with the model in place, embeds. `config_model.md` §"What a step may reach" says these steps may say `"none"`.

## Open questions

1. **Should the wizard and the starter config write `network = "none"` for a local `embed`?** #2406 made the hold opt-in because it fails under gVisor. Writing `"none"` on a mac only is one answer; leaving every config at `"any"` is the other.
2. **The CUDA module.** It is an archive the step unpacks, not one file, from a Datalib release rather than HuggingFace. This plan leaves it to the step, so a GPU `embed` on Linux keeps `"any"`. A second `from` member, for a release asset, would cover it later.
3. **The search applet.** It only reads (recommended), or the gateway runs it with `--prepare` and downloads what it names, a new verb for applets.
4. **qmd in the config upgrade.** The rewrites of configs from when Datalib ran qmd stay (`migrate_config/src/qmd_steps.rs`, `lock_names.rs` and others). Removing them leaves those libraries unable to upgrade.
5. **Deleting `~/.cache/qmd/models`.** The plan leaves it: it is outside every library, and a person who runs qmd themselves may use it.
