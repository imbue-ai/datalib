# llama.cpp

[llama.cpp](https://github.com/ggml-org/llama.cpp) (MIT, its `LICENSE` in
the archive) at release `b12418`, fetched by `MODULE.bazel` as
`@llama_cpp` and built by [`llama_cpp.BUILD`](llama_cpp.BUILD): ggml with
its CPU backend, and on macOS its Metal backend, libllama over it, and
its multimodal library, `tools/mtmd`, which reads an image projector and
turns an image into input the model reads.
Metal's shader source, one library per `kernels/<kind>.metal`, is put in
the binary by [`embed_metal.py`](embed_metal.py), as llama.cpp's own
`GGML_METAL_EMBED_LIBRARY` does, and Metal compiles each when the device
opens, so the build needs no Metal compiler. The search index's embedder
(`datalib/backend/embedder`) is the one thing that links it.

**Why this release.** It is the first that runs EmbeddingGemma 2, the
model search runs (its `gemma-embedding2` graph,
`src/models/gemma-embedding2.cpp`), and its multimodal library reads that
model's image projector (`docs/dev/plans/image_embedding.md`).
`//datalib/backend/embedder:parity_test` compares its tokens and vectors,
for texts and images, with the model's reference implementation.

**Two patches.** [`ggml_barrier_sleeps.patch`](ggml_barrier_sleeps.patch)
changes `ggml_barrier`, where the CPU backend's threads meet hundreds of
times per forward pass. Upstream waits there in a pure busy loop, so on
a machine with more runnable threads than cores each crossing waits for
a thread the scheduler set aside, while the waiters burn the cores it
needs. Patched, a waiter spins 1,024 rounds and then sleeps on a futex
until the last thread arrives and wakes it; off Linux it yields
instead. Embedding 60 prompts on four threads on a 4-vCPU VM beside 3
busy processes took 166 s before and 70 s after; beside 6, 286 s and
84 s; idle, 25.7 s and 23.5 s, with the same vectors to the bit.
`datalib/backend/embedder/README.md` § "Threads" has the rest. A bump
re-applies it; if it no longer applies, re-read upstream's barrier first.

[`mtmd_gemma_image_size.patch`](mtmd_gemma_image_size.patch) takes the
scaling of an image out of Gemma's image projector and makes it a function
of its own, `mtmd_scale_image_to_fill`, which needs no model loaded. Two
things need that:

1. **The size.** Upstream rounds each side to the nearest multiple of 48
   pixels and scales up only an image under 70 tokens, so a 480×300 image
   becomes 81 tokens. The model's reference processor (transformers'
   `get_aspect_ratio_preserving_size`) scales every image, up or down, to
   the most pixels its token budget holds and rounds each side down: 277
   tokens for the same image, and a vector of its own. The function does
   what the reference does.
2. **Scaling once.** A picture's vector is kept under the hash of the
   pixels the model reads, and those pixels may be embedded on another
   machine. So they are scaled before anything is hashed or sent, and the
   projector takes the image at the size it comes.

The resize itself is upstream's, Pillow's bicubic. A bump re-applies it;
if it no longer applies, compare upstream's `calc_size_preserved_ratio`
with the reference again.

**Bumping it.** Change the tag, URL and `sha256` in `MODULE.bazel`, then
re-read `ggml/src/CMakeLists.txt`, `ggml/src/ggml-cpu/CMakeLists.txt`,
`ggml/src/ggml-metal/CMakeLists.txt`, `ggml/src/ggml-cuda/CMakeLists.txt`
(with `ggml/cmake/common.cmake`'s fattn-vec instances) and
`src/CMakeLists.txt` at the new tag for added or removed sources and
definitions, and run the embedder's tests; the parity test's lowest
cosine is the thing to say in the change.

**The static Linux builds.** The musl toolchain adds no C++ runtime to
the link rustc drives, so `llama_cpp.BUILD` names `libstdc++.a`, `libc.a`
and `libgcc.a` itself. CI links only x86_64 on a PR; after changing the
link, cross-build `//datalib/backend/datalib_step` from a mac with
`--config=musl-aarch64` too, where libgcc's outline atomics are needed.

**Shipped in `datalib-step`.** `//third-party:bundled_licenses` carries
its license, the header of llamafile's `sgemm.cpp` (Mozilla's
copyright), and the licenses of xxHash (BSD-2) and rotate-bits (MIT),
which `tools/mtmd` links from `vendor/hash/`, into a release's
`licenses/llama.cpp/`. Its other vendored code, stb_image, miniaudio and
the SHA-1 and SHA-256 sources, is public domain.
