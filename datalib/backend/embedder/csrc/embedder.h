// The part of llama.cpp the embedder calls, in plain C types, so the Rust
// side declares a handful of functions and no llama.cpp struct.

#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct dl_embedder dl_embedder;

// NULL on failure, with the reason in err. With use_gpu, the model and its
// work go to the GPU where this build and machine have one (Metal on a
// mac); without it, everything stays on the CPU. Each input may be n_ctx
// tokens; one call takes up to n_seq_max inputs and n_tokens tokens in all
// (raised to n_ctx when less).
dl_embedder *dl_embedder_open(const char *model_path, int32_t n_ctx, int32_t n_threads,
                              int32_t use_gpu, int32_t n_seq_max, int32_t n_tokens, char *err,
                              size_t err_len);

// The device dl_embedder_open would choose: "CPU", or the GPU's name.
const char *dl_embedder_device_for(int32_t use_gpu);

// Loads a ggml backend module (libggml-cuda.so) from exactly path, before
// any embedder opens. The count of devices it offers, or -1 with the reason
// (the loader's own message) in err.
int32_t dl_embedder_load_module(const char *path, char *err, size_t err_len);

// Whether this build and machine offer a GPU at all.
// 1 when the dynamic loader can load `name` (a library's soname), else 0.
int32_t dl_embedder_can_load(const char *name);

int32_t dl_embedder_gpu_available(void);
// An embedder still open when the process exits has its model freed then;
// a call on it after that fails. Close it still, to free the handle.
void dl_embedder_close(dl_embedder *e);

// The device the model runs on: "CPU", or the GPU's name ("MTL0").
const char *dl_embedder_device(const dl_embedder *e);

int32_t dl_embedder_n_embd(const dl_embedder *e);
// Tokens one input may be.
int32_t dl_embedder_n_ctx(const dl_embedder *e);
int32_t dl_embedder_n_seq_max(const dl_embedder *e);
int32_t dl_embedder_n_tokens(const dl_embedder *e);
// Whether llama.cpp keeps a cache (KV or other memory) for this model.
int32_t dl_embedder_keeps_cache(const dl_embedder *e);

// The model's tokens for text, with its BOS and EOS added and special-token
// text read as plain text. Returns the count; when it exceeds cap, nothing
// past cap is written and the caller asks again with room for the count.
// Negative on failure.
int32_t dl_embedder_tokenize(const dl_embedder *e, const char *text, int32_t text_len,
                             int32_t *out, int32_t cap);

// The model's tokenizer alone: its vocabulary read from the file, without
// its weights or a context. NULL on failure, with the reason in err.
typedef struct dl_tokenizer dl_tokenizer;
dl_tokenizer *dl_tokenizer_open(const char *model_path, char *err, size_t err_len);
void dl_tokenizer_close(dl_tokenizer *t);

// Where each of text's tokens ends, as a byte offset into text, with no
// BOS or EOS and special-token text read as plain text. Returns the count;
// when it exceeds cap, nothing past cap is written and the caller asks
// again with room for the count. -2 when a token's piece cannot be lined
// up with the text; -1 on any other failure.
int32_t dl_tokenizer_ends(const dl_tokenizer *t, const char *text, int32_t text_len,
                          int32_t *out, int32_t cap);

// The pooled embedding of n tokens, n_embd floats into out. 0 on success.
int32_t dl_embedder_embed(dl_embedder *e, const int32_t *tokens, int32_t n, float *out,
                          char *err, size_t err_len);

// The pooled embeddings of n_seqs inputs in one call, n_embd floats each
// into out, in order. tokens holds the inputs end to end, lens[s] long
// each. 0 on success.
int32_t dl_embedder_embed_seqs(dl_embedder *e, const int32_t *tokens, const int32_t *lens,
                               int32_t n_seqs, float *out, char *err, size_t err_len);

// Reads the image projector (an mmproj GGUF) made for this embedder's
// model, onto the embedder's device, for images of up to image_tokens
// tokens. 0 on success, -1 with the reason in err.
int32_t dl_embedder_open_images(dl_embedder *e, const char *mmproj_path, int32_t image_tokens,
                                char *err, size_t err_len);

// The pooled embedding of rgb, nx by ny pixels of three bytes, n_embd
// floats into out. The model takes them as they are, so both sides are
// multiples of DL_IMAGE_TOKEN_SIDE: what dl_image_scaled gives. Returns the
// count of tokens they were evaluated as (more than 0), or -1 with the
// reason in err.
int32_t dl_embedder_embed_rgb(dl_embedder *e, const uint8_t *rgb, uint32_t nx, uint32_t ny,
                              float *out, char *err, size_t err_len);

// Pixels of three bytes, row by row from the top left, that the caller
// frees with dl_image_free. These functions read no model.
typedef struct dl_image dl_image;
void dl_image_free(dl_image *image);
const uint8_t *dl_image_rgb(const dl_image *image);
uint32_t dl_image_nx(const dl_image *image);
uint32_t dl_image_ny(const dl_image *image);

// One encoded image as stored (its EXIF is not read), or NULL when
// stb_image does not decode it: it reads JPEG, PNG, GIF and BMP.
dl_image *dl_image_decode(const uint8_t *bytes, size_t len);

// The side, in pixels, of the square one image token stands for.
#define DL_IMAGE_TOKEN_SIDE 48

// rgb scaled, up or down, to as near image_tokens tokens as its shape
// allows, its sides in proportion and cut to whole tokens, as the model's
// reference processor does. NULL for no pixels.
dl_image *dl_image_scaled(const uint8_t *rgb, uint32_t nx, uint32_t ny, int32_t image_tokens);

// rgb, nx by ny pixels of three bytes, as EXIF's orientation (1 to 8)
// says to show it, into out (as many bytes), its size into out_nx and
// out_ny. 0 on success, -1 for an orientation outside 1 to 8.
int32_t dl_embedder_turn_rgb(const uint8_t *rgb, uint32_t nx, uint32_t ny, int32_t orientation,
                             uint8_t *out, uint32_t *out_nx, uint32_t *out_ny);

#ifdef __cplusplus
}
#endif
