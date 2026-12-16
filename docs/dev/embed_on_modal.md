# Embedding a source on Modal

A source's `embed` step turns each chunk of its documents into a vector
for search by meaning. The first embed of a large library is slow on the
machine it lives on: hours on a Mac's Metal, and many times that on a
Linux box with no GPU or in the docker image. So an `embed` step can
send what it owes to the person's own [Modal](https://modal.com)
account, to be embedded on rented GPUs. It is per source, and off unless
the person turns it on.

Words used here:

- **Chunk** and **prompt**: a piece of a document, and the text the
  model embeds for it (the document's title and the chunk's text). Each
  prompt is known by its hash.
- **Owed**: the prompts the inference cache has no vector for.
- **Sandbox**: a container Modal runs from a registry image, with a GPU,
  that our code talks to while it lives.
- **Slice**: the prompts one Sandbox is handed.

## What a person writes

On a source's `embed` step, and nowhere else:

```toml
[[steps]]
id = "slack/embed"
command = "datalib-step run embed slack"
network = "any"
inputs = ["unified_grid_and_search_index/unified_grid_and_search_index"]
reads = "files"
locks = ["embedder"]
[steps.params]
embed_on_modal_from_n_chunks = 5000
```

`reads` and `locks` are what the wizard writes on every `embed` step:
the `embedder` lock, a `[[locks]]` entry of one slot, keeps two embeds
from running at once
([`config_model.md`](config_model.md) § "What keeps steps apart:
`[[locks]]`, `locks`, `reads`, `start`").

**Absent, nothing of the source leaves the machine.** Present, a run
that owes at least that many prompts sends all of them to Modal, and a
run that owes fewer embeds them here (`modal::route`). So a source's
first embed goes to Modal and the few new chunks of a daily sync stay
local, where a Sandbox's start would cost more than it saves. `0` sends
every run. A run counts only what it owes, so a run after an
interrupted one may fall under the threshold and finish here.

The parameter is a whole number and the step's only one;
`datalib-pipeline check` refuses anything else (`datalib_step/src/check.rs`).
What every such step shares is in the config's `[env]`:
`DATALIB_STEP_MODAL_MAX_SANDBOXES`, how many Sandboxes one step runs at
once, 100 when it is not set
([`config_model.md`](config_model.md), [`step_protocol.md`](step_protocol.md)).

Why the example says 5,000: § "Measured on Modal".

## What leaves the machine

The text of every owed prompt and its hash, for a source that sets the
parameter and on a run that owes at least that many, and nothing else.
What comes back is one vector per prompt, which goes into the inference
cache under the prompt's hash, the entry a local embed would have made,
so the next local `embed` finds it and skips the chunk. It goes to the
person's own Modal account, signed in the way Modal's own tools sign in.
Who sees the text, what guards it and what is not guarded:
[`security_posture.md`](security_posture.md) § "What leaves the machine
for Modal".

## What runs there

**The `-cuda` docker image of this release,
`ghcr.io/imbue-ai/datalib:<version>-cuda`**, the image a person with an
NVIDIA GPU would run themselves ([`docker.md`](docker.md) § "The CUDA
variant"). It holds `datalib-step`, the pinned embedding model, the CUDA
module and cuBLAS. Each Sandbox runs `datalib-step embed-prompts`
(`datalib_step/lib/src/embed_prompts.rs`): one `{"hash", "prompt"}` JSON
object a line on stdin, one `{"hash", "vector", "cut", "model"}` a line
on stdout, in order and 64 at a time, through the same `datalib_embedder`
the local step uses. So the prompts, the hashing and the model are one
code path wherever they run, and there is no second embedder to keep in
line with the first.

**Every vector names the model that made it.** `model` is the key the
inference cache files vectors under, `<file>@<sha256>` of the model
`embed-prompts` loaded (`datalib_search_index::model_key`). The step
caches a vector only when that key is its own, since another model's
vectors have the same 768 numbers and search would read them as this
model's without a word. The image is the one this build's *version*
names, and a build of `main` keeps the last release's version until the
next release bump, so between a change to the pinned model and that
release the Sandboxes embed with the old model. A run fails at the
first vector from another model, or from an `embed-prompts` that names
none, ends its Sandboxes and caches nothing from them. Its error names
the model that came, the one wanted, and the two ways on: set
`DATALIB_MODAL_IMAGE` to a `-cuda` image built from this tree, or take
`embed_on_modal_from_n_chunks` out and embed here (`modal::check_model`).

**The CUDA module** is llama.cpp's CUDA backend, `libggml-cuda.so`. A
gnu Linux `datalib-step` loads it at start where it finds one that
loads, and otherwise runs on the CPU, saying which and why. How it is
built, where it is looked for, which GPUs its kernels cover, its
licence, and how it is checked without a GPU in CI:
[`embedder/README.md`](../../datalib/backend/embedder/README.md)
§ "CUDA".

## How the step drives Modal

`datalib-step` is Rust and Modal has no Rust SDK. Its JavaScript SDK
(npm's `modal`) runs on the Node we bundle and can start a Sandbox from
a registry image, with a GPU, and talk to it; it cannot deploy a
Function or `map` one, which only the Python SDK, a tool we do not
ship, can. So the step's Modal half is a small driver on that Node,
`datalib_step/lib/src/modal/embed_on_modal.mjs`, compiled into
`datalib-step` and run with `node --eval`. It imports the SDK pinned in
`third-party/modal/runtime/` and staged into the runtime as
`modal/<version>/` ([`runtime_fetch.md`](runtime_fetch.md)). The step's
side is `datalib_step/lib/src/modal.rs` and `embed_on_modal` in
`datalib_step/lib/src/search_index.rs`. Why the driver works around
the SDK where it does is in its comments.

- **The step reads what is owed from the inference cache**, as it does
  locally, and writes those prompts to the driver's stdin as it reads
  the documents, with a line after each slice that ends it; the driver
  cuts where those lines say.
- **Slices are cut by the work they are expected to take, not by how
  many prompts they hold** (`modal::Slicer`): a T4's time for a prompt,
  a fixed part and a part for each byte of its chunk
  (`modal::expected_work`). The cache knows every owed chunk's length,
  so the step adds up what the run owes before it reads any text, and
  each slice gets an equal share of it over every Sandbox allowed, but
  at least a minute of work, at most 8 minutes, and at most 4,096
  prompts (`modal::Slicing`, which says why for each). Every slice but
  the last holds at least its share, so a run makes no more slices than
  it has Sandboxes unless a bound says otherwise. On another GPU
  (`DATALIB_MODAL_GPU`) the shares stay equal and only the bounds are
  off. The driver logs each slice's bytes and expected time beside how
  long it took.
- **One Sandbox per slice**, from the `-cuda` image with a T4, under the
  Modal App `datalib-embed`, as many at once as
  `DATALIB_STEP_MODAL_MAX_SANDBOXES` allows. Modal's own limit for the
  account may hold a run to fewer; the rest wait their turn there.
- **A Sandbox has no network** (`blockNetwork`): the model is in the
  image, and the slice arrives and leaves through the SDK's calls to
  Modal. So the code reading a source's text has nowhere to send it.
- **A slice moves as files, never through the Sandbox's stdin and
  stdout**, which on a GPU Sandbox lose most of a large answer without
  an error. The Sandbox idles (`sleep`); the driver writes the slice to
  `/tmp/datalib-embed/in.jsonl`, runs `/opt/datalib/datalib-step
  embed-prompts` on it with `exec`, and reads the output file once it
  has exited.
- **What comes back is checked line by line** against what was sent: a
  line that answers a prompt of the slice is kept, each prompt once.
  The prompts still missing go to a second Sandbox; what is missing after
  that is reported as failed, and the run fails saying how many, with
  what came back already cached. The driver passes each line's `model`
  through, and the step refuses the run at a vector whose model is not
  its own (above, § "What runs there").
- **A Sandbox that does not answer is asked again, not replaced.** Each
  call is made again, after pauses of 1 s doubling to 30 s, each time on
  a new handle, while Modal says the Sandbox is running, for about two
  minutes; one Modal says has ended is replaced at once. A Sandbox that
  answers after waiting says how long it took in the step's log.
- **A laptop with no network does not use up the waits.** While Modal
  itself cannot be reached, the calls go on until the Sandbox's life is
  over, and a `create` that finds no network is tried for ten minutes of
  waiting before it counts as a failure. The waits are added up by their
  length, not by the clock, so an hour asleep spends none of them.
  Ending a Sandbox waits out the network the same way, since one not
  ended is billed to its limit.
- **A Sandbox lives at most 15 minutes**, which is also how long its
  idle `sleep` runs.
- **Each Sandbox asks only for its GPU**, so Modal reserves its minimum
  CPU and memory and bills what more the run uses.
- **A stop ends every Sandbox the run asked for.** The step sends the
  driver SIGTERM; the driver ends the Sandboxes it holds and those still
  waiting for a GPU, which it finds by this run's tag
  (`datalib_embed_run`). One asked for in the instant of the stop,
  before Modal lists it, can still be missed. A driver killed outright
  (SIGKILL, a crash) ends nothing; its Sandboxes stop at their limit and
  go uncounted.
- **Nothing about the remote work is stored** but how much of it there
  was: no Sandbox to go back to. An interrupted run loses the slices in
  flight and nothing already cached, and the next run owes what is
  still missing.
- **The driver is handed only what it needs** of the step's environment:
  what every child gets, and Modal's own variables (`MODAL_TOKEN_ID`,
  `MODAL_TOKEN_SECRET`, `MODAL_PROFILE`, `MODAL_CONFIG_PATH`,
  `MODAL_ENVIRONMENT`, `MODAL_SERVER_URL`; `datalib_env::Child::Modal`).
  A sync's runner hands a step none of those, so under a sync the
  sign-in is `~/.modal.toml`. Naming the token's variables in
  `DATALIB_CHILD_ENV` would get them to the step, and to every other
  child of the sync too: custom and package steps, applets and latchkey.
- **`DATALIB_MODAL_IMAGE`, `DATALIB_MODAL_GPU` and
  `DATALIB_MODAL_SANDBOXES`** change the image, the GPU and how many
  Sandboxes run at once, for measuring; the last wins over the
  config's.

Durable work, where a laptop that sleeps mid-backfill loses nothing,
would need a deployed Modal Function and its `spawn_map`, which the
JavaScript SDK cannot reach (#1815).

### What a run reports it spent

- **As it goes**, running totals the sync dashboard draws and `/metrics`
  exports: `modal_chunks_total`, and by GPU `modal_sandboxes_total`,
  `modal_sandboxes_failed_total`, `modal_sandbox_seconds_total` and
  `modal_cost_estimate_micro_usd_total` (`datalib_metrics`). A Sandbox is
  counted as it ends, failed attempts too, for its life from when Modal
  placed it, which is when Modal starts to bill; the wait for a GPU is
  not counted.
- **The estimate errs high on purpose.** It prices each Sandbox's life at
  Modal's list price for its GPU plus an assumed core and 2 GiB, at the
  Sandbox's rate, three times a Function's (`modal::estimated_micro_usd`):
  a T4 Sandbox comes to $0.78 an hour, of which the GPU is $0.59. The
  price table in `modal.rs` is read from modal.com/pricing and has to
  follow it. Modal's own bill is the one to trust.
- **The estimate is summed over the runs the run store keeps**, per
  `embed` step and for its group (`http/src/manage/spend.rs`).
- **The run ends with one line** on its Manage row's Status and in its
  log: "embedded 8192 chunks on Modal: 3 T4 Sandbox(es), 6 min 0 s of
  Sandbox time, about $0.08 at list price" (`modal::summary`). A failed
  run puts the same words in its error, since the row shows the error.

## What a person notices

- With the parameter set, a source's first embed takes minutes rather
  than hours; its daily embeds run here as before.
- A run over the threshold with no Modal sign-in fails and says how to
  sign in or raise the threshold (`modal::not_signed_in`). It does not
  quietly embed here, which would cost the hours the person chose not to
  spend.
- A search reads these vectors as any other. Vectors from a GPU and from
  a Mac differ in the last digits, as Metal's and the CPU's do.

## Measured on Modal

The runs are in
[`audits/2026-12-16_modal_embedding_measurements.md`](audits/2026-12-16_modal_embedding_measurements.md),
each labelled with its model. What they decided:

- **A T4 by default**: at 8 prompts a call it was the cheapest per token
  of the T4, A100 and H100, measured on EmbeddingGemma 300M, the model
  before EmbeddingGemma 2, and not measured again since.
- **The 5,000 of the example** was about seven minutes of a Mac's Metal
  on EmbeddingGemma 300M, against a Sandbox start of about 107 s on an
  account's first pull of the image.
- **The constants of `modal::expected_work`** were fitted on
  EmbeddingGemma 2, to every slice of a real library's re-embed on T4
  Sandboxes.
- How CUDA's vectors agree with the CPU's and Metal's, and how many
  prompts share a call on each device:
  [`embedder/README.md`](../../datalib/backend/embedder/README.md)
  § "Measured by hand".
