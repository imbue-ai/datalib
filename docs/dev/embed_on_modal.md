# Embedding a source on Modal

A source's `embed` step turns each chunk of its documents into a vector
for search by meaning. The first embed of a large library is slow on the
machine it lives on: hours on a Mac's Metal, and many times that on a
Linux box with no GPU or in the docker image. So an `embed` step can
send what it owes to the person's own [Modal](https://modal.com)
account, to be embedded on rented GPUs. It is per source, and off unless
the person turns it on.

An `embed_images` step, which does the same for a source's pictures, can
send them too. Most of this page is about both; § "Pictures" is what
differs.

Words used here:

- **Chunk** and **prompt**: a piece of a document, and the text the
  model embeds for it (the document's title and the chunk's text). Each
  prompt is known by its hash.
- **Owed**: the prompts the inference cache has no vector for.
- **Sandbox**: a container Modal runs from a registry image, with a GPU,
  that our code talks to while it lives.
- **Slice**: the prompts, or pictures, one Sandbox is handed.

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

On a source's `embed_images` step the parameter is
`embed_on_modal_from_n_pictures`, with the same meaning. The two are
separate, so a person may send a source's text and keep its pictures, or
the other way round:

```toml
[[steps]]
id = "slack/embed_images"
command = "datalib-step run embed_images slack"
network = "any"
inputs = ["unified_grid_and_search_index/unified_grid_and_search_index"]
reads = "files"
locks = ["embedder"]
[steps.params]
embed_on_modal_from_n_pictures = 500
```

The 500 is a guess at the same trade, at about 0.6 s a picture on an
M-series Mac's Metal: nobody has timed pictures on Modal, and on a slow
uplink a Mac is the faster of the two (§ "Pictures").

## What leaves the machine

The text of every owed prompt and its hash, for a source that sets the
parameter and on a run that owes at least that many, and nothing else.
For pictures: the pixels the model reads of every owed picture, decoded,
turned upright and scaled here, and their hash. Nothing else of the file
goes: not its name, and not its EXIF, where a phone's photo names the place
it was taken.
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
the parameter out and embed here (`modal::check_model`).

**An image older than a command refuses it.** Its `datalib-step` exits
with 2, as for any command line that does not parse. The driver then ends
every Sandbox rather than trying each slice twice, and the run fails
naming the image and the same two ways on (`modal::command_refused`).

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
side is `datalib_step/lib/src/modal.rs`, the run itself in
`modal_run.rs`, and an `embed_on_modal` in each of `search_index.rs` and
`embed_images.rs`, which feeds it and keeps what comes back. Why the driver works around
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
  embed-prompts` on it with `exec`, and copies the output file to a
  temporary folder of the step's once it has exited.
- **The answers wait on disk, not in memory.** A slice's vectors are
  about 25 MB of text, and a hundred Sandboxes can finish together. The
  driver hands the step one file at a time, a line at a time, and deletes
  each once it is through; the step deletes the folder when the driver
  has ended, however it ended. At the worst that is 2.5 GB of disk for a
  short while.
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
- **The driver asks for image builder version 2025.06**
  (`MODAL_IMAGE_BUILDER_VERSION` on its process, pinned as
  `node_runtime::MODAL_IMAGE_BUILDER_VERSION` beside the SDK's version),
  over the profile's `image_builder_version` and the workspace's
  default. The SDK refuses an older workspace's 2023.12 when it looks up
  the image, before any Sandbox starts, so a run left to that default
  fails on every slice.
- **`DATALIB_MODAL_IMAGE`, `DATALIB_MODAL_GPU` and
  `DATALIB_MODAL_SANDBOXES`** change the image, the GPU and how many
  Sandboxes run at once, for measuring; the last wins over the
  config's.

Durable work, where a laptop that sleeps mid-backfill loses nothing,
would need a deployed Modal Function and its `spawn_map`. Modal's
JavaScript SDK (0.12.0, the newest release) has neither: its docs say
[batched invocation is not supported yet](https://modal.com/docs/sdk/js),
and a Function can only be written in Python (#1815).

### Pictures

What an `embed_images` step does on Modal that an `embed` does not
(`datalib_step/lib/src/embed_images.rs`):

- **What is sent is what the model reads**
  (`datalib_embedder::ModelPicture`): the picture's pixels, decoded, turned
  as it is shown and scaled to the model's 280 tokens, as a lossless WebP
  that holds nothing but them. The vector is kept under the BLAKE3 of those
  pixels, as a local embed keeps it. So a Sandbox decodes no file, scales
  nothing, and gives the vector this machine would give up to the last
  digits, and a HEIC a Mac decodes goes like any other picture.
- **It runs `datalib-step embed-pictures`**
  (`datalib_step/lib/src/embed_pictures.rs`): one `{"hash", "webp"}` a line
  in, the WebP in base64, and one `{"hash", "vector", "model"}` a line out.
  It refuses pixels that do not have the hash they were sent under. The
  `-cuda` image holds the image projector beside the model.
- **A picture that does not decode is never sent.** It is filed with why
  before anything starts on Modal.
- **It reads pictures until it has enough to decide, and reads each one
  once.** The cache knows how long a chunk is but not which pictures are
  owed: an icon is never filed, so every run lists it again, and a
  picture may be held already under another message. So where enough are
  listed to reach the threshold, the step reads them in order, files what
  needs no model, and holds the rest, each as the line a Sandbox is sent,
  in a temporary file deleted when the run ends: a photo's line is about
  a megabyte. Once it holds as many as the threshold it starts the
  driver, sends what it holds, and sends each picture after as it reads
  it. If the listing runs out first, it embeds what it holds here, from
  those same lines.
- **A slice holds at most 80 MB**, at least thirty pictures, and one to
  five minutes of expected work at a second each
  (`modal::Slicing::PICTURES`). The driver holds every slice it has out in
  memory, so a run has at most 8 Sandboxes at once, whatever
  `DATALIB_STEP_MODAL_MAX_SANDBOXES` allows.
- **At most 4 slices are sent at a time**, and a Sandbox is asked for only
  once its slice may be sent: they share the machine's uplink, and a
  Sandbox is billed while it waits.

A photo is 0.7 to 1.3 MB on the wire, in base64, whatever its file's size
was, since every picture is scaled to the same size. So the uplink sets a
run's speed: 10 Mbit/s sends about one photo a second, slower than an
M-series Mac's Metal embeds them, and 100 Mbit/s about ten. The run's
estimate of its cost counts the time a Sandbox waits for its slice. The
decoding is not what holds a run up: a 12-megapixel JPEG takes such a Mac
70 ms to decode and scale and 4 ms to encode, and 4 pictures are decoded
at once.

### What a run reports it spent

- **As it goes**, running totals the sync dashboard draws and `/metrics`
  exports: `modal_chunks_total` or `modal_pictures_total`, and by GPU `modal_sandboxes_total`,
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
  step and for its group (`http/src/manage/spend.rs`).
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
