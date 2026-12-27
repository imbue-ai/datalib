# `datalib_embedder`: text and images to vectors

The embedder runs the search model, EmbeddingGemma 2's text model (Q8_0,
the file `datalib-step pull-models` puts in place), through llama.cpp
(`third-party/llama_cpp`) behind a small C shim (`csrc/embedder.cpp`),
and with the model's image projector it puts an image in the same space
(§ "Images"). `tests/parity.rs` holds its tokens and vectors against a
golden of the model's reference implementation, Google's release run in
float32 (`scripts/embeddinggemma2_golden.py`).

llama.cpp rather than a pure-Rust runtime such as `candle` (already a
dependency, through perseus): llama.cpp is what runs GGUF files, so
pinning a release of it brings its tokenizer, its `gemma-embedding2`
graph and its Q8_0 kernels as they are, where `candle` would mean writing
the model and the tokenizer ourselves and proving both equal to it.

**The facts below are tests.** `//datalib/backend/embedder:embedding_facts`
(`tests/embedding_facts.rs`) checks each one, in this order. Run it after
a llama.cpp or model bump: a fact that moved fails by name. Fix the fact
here, then the test, then whatever leaned on it. What CI cannot see,
having no GPU, is in § "Measured by hand".

## The model

- **A vector is 768 numbers, and an input up to 2,048 tokens**
  (`CONTEXT_TOKENS`). The model reads up to 8,192; a chunk's text is at
  most 900 tokens (`search_index::chunk::MAX_TOKENS`), and its prompt
  adds the `title: … | text: ` frame, the document's title and any head
  or lead in front of it (`search_index::prompt`). A call's scratch
  memory grows with the square of its tokens (§ "One call"), so the
  context is kept at 2,048.
- **Every input starts with BOS and ends with EOS**, which the tokenizer
  adds.
- **Text that spells a special token is plain text**: `<eos>` written in a
  message is not the end of the input.
- **The tokenizer alone counts as the model does.** `Tokenizer` reads only
  the vocabulary from the model file, without the weights, and gives each
  token's end as a byte offset into the text; the offsets end at the
  text's end, and there are two fewer than the model runs (no BOS, no
  EOS). A token's piece spells a `▁` (U+2581, the mark SentencePiece
  reads a space as) back as a space, so the offsets come from lining the
  pieces up against the text, not from adding their lengths. The chunker
  counts its budget with it.
- **A vector is not unit length.** The model's pooling leaves it about
  1,100 long, varying by input. Search compares by cosine, which reads
  only its direction; anything comparing by dot product must normalize
  first.
- **An input past the context is refused**; `fit` cuts it to the context,
  keeping its last token (EOS) last, and `embed_fitted` does that first.
  The chunker's budget is counted in these tokens, so a chunk is well
  inside the context; only an unusually long title or envelope in front
  of it can still push a prompt over.
- **The same input in the same call gives the same vector, to the bit**,
  on the CPU and on the best device. The inference cache keys a vector by
  its prompt alone and relies on this.
- **The thread count does not change a vector**, to the bit: 1, 3 and 4
  CPU threads agree. Tests run the embedder on fewer threads than a
  sync does (§ "Threads"), and their vectors are a sync's.

## One call

- **llama.cpp keeps no cache for this model.** So one call attends over
  every token in it, each prompt masked from the others, and a call's
  time and scratch memory grow with the square of its tokens.
  `Batching { prompts, tokens }` caps both: prompts are packed in order
  into calls of at most `prompts` inputs and `tokens` tokens, and a
  budget of one context (2,048) costs no more than one long prompt alone.
- **A prompt takes nothing from what shares its call**: beside two
  different neighbours of the same length, it comes out the same to the
  bit.
- **A prompt sharing a call gets its vector alone, to rounding**: cosine
  over 0.999, about 0.9995 at worst on arm64's CPU. The CPU picks its
  kernels by the call's token count, so the same prompt in a larger call
  rounds differently, though nothing of its neighbours reaches it.

## Devices

- **On a mac, the best device is Metal** (`MTL0`). A start that has to
  compile its shaders takes over 5 s, and one that finds them kept by macOS
  under 1 s; when every start is slow the app says so
  (`datalib/backend/runtime/src/model_starts.rs`).
- **The best device agrees with the CPU** to a cosine over 0.999 on
  this test's texts. Over the TNG fixture's 650 prompts, Metal's worst
  is 0.99893 (mean 0.99978), with flash attention on or off, so a check
  of one device's vectors against another's holds them to 0.998.

## Threads

- **A caller that passes 0 threads gets `DATALIB_EMBED_THREADS`**, and
  llama.cpp's own choice where that is unset: four, on any machine. The
  step's `embed` and the search applet pass 0. A value that is not a
  count is an error, not a fallback.
- **llama.cpp's threads sleep while they wait for each other.** A
  forward pass crosses `ggml_barrier` hundreds of times, and upstream
  waits there in a pure busy loop: on a machine with more runnable
  threads than cores, each crossing waited for a thread the scheduler
  had set aside, while the waiters held the cores. We patch it to spin
  briefly and then sleep on a futex (`third-party/llama_cpp/README.md`).
  So four threads pinned to one core embed about as fast as one; on the
  busy wait they took 17 times as long. Measured on a 4-vCPU VM,
  embedding 60 prompts:

  | threads | idle | beside 3 busy processes | beside 6 |
  | --- | --- | --- | --- |
  | 4, upstream's busy wait | 25.7 s | 166 s | 286 s |
  | 4, patched | 23.5 s | 70 s | 84 s |
  | 2, patched | 38.9 s | 70 s | 81 s |

  Tests run the embedder on two threads (`.bazelrc`'s `--test_env`), since
  several of them share CI's four cores; the steps and applets a test starts
  inherit it (`datalib_env::hands_down`).

## Images

These are checked by `//datalib/backend/embedder:parity_test`, against
the reference's answers for three made-up TNG images (a JPEG, a palette
PNG and a GIF), rather than by `embedding_facts`.

- **An image needs the projector beside the model.** `open_images` reads
  `mmproj-embeddinggemma-2-Q8_0.gguf` (`datalib_runtime::models::
  IMAGE_PROJECTOR`, 555 MB) onto the embedder's device. A text embed never
  loads it.
- **The model is handed pixels and nothing else** (`embed_picture`). A
  `ModelPicture` (`src/picture.rs`) is a picture's pixels decoded, turned
  as it is shown and scaled, made without loading a model. Its vector
  depends on them alone, so it is kept under their BLAKE3
  (`ModelPicture::hash`): two files that decode to the same pixels are one
  picture, and one sent to another machine as a lossless WebP gives the
  vector it gives here.
- **JPEG, PNG, GIF and BMP are decoded by llama.cpp's bundled
  stb_image; WebP, and on a mac HEIC and AVIF, by
  `datalib_image_decode`** (`DECODES` names them). Anything else, HEIC and
  AVIF on Linux among it, is refused with why. ImageIO turns a HEIC or an
  AVIF as it is shown, so its orientation is not applied again.
- **Every image is scaled, up or down, to fill 280 tokens**
  (`datalib_runtime::models::IMAGE_TOKENS`, the reference processor's
  `max_soft_tokens`), its sides kept in proportion and cut to multiples of
  48 pixels: 480×300 becomes 273 image tokens, 200×120 becomes 252. With
  the four that frame it (BOS, the image's begin and end, EOS) the input is
  the reference's to the token. The scaling is a function of its own
  (`third-party/llama_cpp/README.md` has the patch) and is done once: more
  than a quarter of the sizes it gives would be scaled again by the same
  rule.
- **An image is embedded as it is shown**: `ModelPicture::of` takes EXIF's
  orientation, 1 to 8, and turns the decoded pixels so (`turn_rgb`),
  since the decoder reads no EXIF.
- **The image and its framing are one call**, as a text's tokens are:
  the model attends both ways, so the framing pooled apart from the
  image would give another vector.
- **An image's vector is the reference's**, to a cosine over 0.9998 on
  the CPU (0.9996 on a 2400×1600 image scaled down, checked by hand).
  On Metal and on CUDA it has not been measured: CI has neither, and
  `gpu_check` compares text alone.
- **An image costs about 10 s on four CPU cores** (a 4-vCPU x86 VM,
  `measure_image_rate` in `tests/parity.rs`): the projector's encoder
  reads 2,520 patches through about 550 million weights. That is about
  a thousand times a chunk of text's cost there. No GPU figure has been
  taken.
- **A text and an image share one space**: a caption embedded as a
  query is nearest its own image of the three, about 0.73 against
  about 0.57 for the others.

## Exit

- **A process may exit with a model loaded.** ggml's Metal device is a
  C++ static whose destructor aborts the process when a model's buffers
  are still on it. Statics are torn down in the reverse of the order
  they were built, so the shim builds one of its own when the first
  model loads, after that device, and its destructor frees every
  embedder still open before the device goes. So an embedder may live in
  a static (the search applet's tests share one) and need not be dropped
  before exit. A call still running on another thread finishes first;
  one made after that fails. On a Linux build, with no Metal, this test
  cannot fail.

## CUDA

The CUDA module is llama.cpp's CUDA backend, `libggml-cuda.so`, built by
Bazel (`third-party/llama_cpp/llama_cpp.BUILD`, with NVIDIA's toolkit
from its redistributable manifest through `rules_cuda` in
`MODULE.bazel`).

- **One binary runs on the CPU and on CUDA.** A gnu Linux build loads
  `libggml-cuda.so` from `lib/` beside the running binary when it is
  there (the `-cuda` image). Otherwise, where NVIDIA's driver library
  `libcuda.so.1` loads, it loads the module the release tarball's
  `runtime.manifest` names, fetched into `~/.cache/datalib/cuda/` on
  first use (`datalib_runtime::cuda_module`,
  [`docs/dev/runtime_fetch.md`](../../../docs/dev/runtime_fetch.md)
  § "The CUDA module"). It runs on the CPU when neither gives a module
  that loads, logging which and why (`cuda_module_report`). The module
  takes ggml from the program that loads it, so the binaries stay
  self-contained.
- **Only a binary that passes in the lookup looks for the module.** The
  embedder links no install layout: `datalib-step`, `datalib-applet` and
  `gpu_check` pass `datalib_runtime::cuda_module::find` to `look_for_cuda_module`
  at start. `embed_prompts`, the fixture's embed, passes nothing and
  runs on the CPU on Linux, so a change to `datalib_runtime` does not
  make Bazel embed the fixture again.
- **cuBLAS 12 comes from the host** (`libcublas.so.12`,
  `libcublasLt.so.12`), as does the driver's `libcuda.so.1`; the small
  CUDA runtime is linked in. Linked in statically, cuBLAS made the
  module 939 MB. The `-cuda` image carries cuBLAS itself.
- **Its kernels are for the GPUs Modal rents**: compute capability 7.5
  (T4), 8.0, 8.6 and 8.9 (A100, A10G, L4, L40S) and 9.0 (H100, H200),
  with 9.0's PTX for newer ones, which the driver compiles on first
  load.
- **musl stays CPU-only**: a static musl binary cannot load a glibc
  library, and NVIDIA's are glibc builds.
- **It cannot be built on a Mac**, where `nvcc` does not run. CI builds
  it (`.github/workflows/cuda.yml`, and the release's `cuda` job:
  [`docs/dev/release_steps.md`](../../../docs/dev/release_steps.md)).
  CI has no GPU, so it is run on a GPU by hand with `gpu_check`
  (`tools/gpu_check.rs`), which fails when a GPU's vectors and the
  CPU's disagree (§ "Measured by hand").

NVIDIA's libraries are not open source. The module carries the CUDA
runtime and the `-cuda` image cuBLAS, both redistributable under the
CUDA Toolkit EULA; each archive carries
[`CUDA-NOTICE.md`](../../../third-party/llama_cpp/CUDA-NOTICE.md) and
NVIDIA's own `LICENSE` for the component.

## Measured by hand

CI has no GPU, so these were measured with `gpu_check` on Modal's GPUs
and on an M-series Mac, over the TNG fixture's 484 prompts. **They were
taken on EmbeddingGemma 300M**, the model search ran before
EmbeddingGemma 2, and have not been taken again on the new model. The
runs:
[`docs/dev/audits/2026-12-16_modal_embedding_measurements.md`](../../../docs/dev/audits/2026-12-16_modal_embedding_measurements.md).

- **CUDA agrees with Metal** as closely as any two devices do (worst
  cosine 0.9991), and with the CPU to 0.9983 at worst, on one 26-token
  prompt; `gpu_check` holds it to 0.998.
- **Sharing a call pays on CUDA, not on Metal.** 8 prompts in 2,048
  tokens ran 15% (T4) to 80% (A100) faster than one per call; any larger
  token budget was slower on every GPU. On Metal, sharing 2,048 tokens
  gained nothing and cost no memory (2.3 GB peak); 4,096 tokens took
  4.5 GB and 8,192 took 8 to 9 GB, neither faster. So
  `Batching::for_device` gives the CPU and Metal one prompt per call, and
  any other GPU 8 in 2,048 tokens.
