// One embedding context over one model, set up as node-llama-cpp 3.20.0
// sets up qmd's (llama/addon/AddonContext.cpp there): embeddings on, the
// model's own pooling, the sliding-window cache not kept full, and the
// whole input in one batch, which a model that attends both ways needs.

#include "embedder.h"

#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#endif

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <mutex>
#include <set>
#include <vector>

#include "llama.h"
#include "mtmd-helper.h"
#include "mtmd.h"

struct dl_embedder {
    // Held by every call that reads the model, and at exit.
    mutable std::mutex mu;
    // All three NULL once freed at exit.
    llama_model *model;
    llama_context *ctx;
    // The image projector, once dl_embedder_open_images has read one.
    mtmd_context *images;
    ggml_backend_dev_t dev;
    int32_t n_threads;
    const char *device;
};

struct dl_tokenizer {
    llama_model *model;
};

namespace {

void set_err(char *err, size_t err_len, const char *msg) {
    if (err && err_len) {
        std::snprintf(err, err_len, "%s", msg);
    }
}

// llama.cpp logs every load to stderr; a step's stderr is its log.
void quiet(ggml_log_level level, const char *text, void *) {
    if (level == GGML_LOG_LEVEL_ERROR) {
        std::fputs(text, stderr);
    }
}

void init_once() {
    static std::once_flag once;
    std::call_once(once, [] {
        llama_log_set(quiet, nullptr);
        mtmd_helper_log_set(quiet, nullptr);
        llama_backend_init();
    });
}

// Every embedder not yet closed. Never destroyed, since it is read
// while the process's statics are being torn down.
struct Open {
    std::mutex mu;
    std::set<dl_embedder *> all;
};

Open &open_embedders() {
    static Open *open = new Open;
    return *open;
}

void free_model(dl_embedder *e) {
    if (e->images) mtmd_free(e->images);
    e->images = nullptr;
    llama_free(e->ctx);
    llama_model_free(e->model);
    e->ctx = nullptr;
    e->model = nullptr;
}

// ggml's Metal device is a C++ static whose destructor asserts that no
// model's buffers are left on it, and aborts the process otherwise. Statics
// are torn down in the reverse of the order they were built, so this one,
// built when the first model has loaded, frees any model still loaded at
// exit before that device goes. (A static rather than atexit, which glibc
// keeps in libc_nonshared.a, where the CUDA build's link does not look.)
struct FreeModelsLeftAtExit {
    ~FreeModelsLeftAtExit() {
        Open &open = open_embedders();
        std::lock_guard<std::mutex> all(open.mu);
        for (dl_embedder *e : open.all) {
            std::lock_guard<std::mutex> one(e->mu);
            if (e->model) free_model(e);
        }
    }
};

void track(dl_embedder *e) {
    Open &open = open_embedders();
    {
        std::lock_guard<std::mutex> all(open.mu);
        open.all.insert(e);
    }
    static FreeModelsLeftAtExit at_exit;
}

void untrack(dl_embedder *e) {
    Open &open = open_embedders();
    std::lock_guard<std::mutex> all(open.mu);
    open.all.erase(e);
}

const char kFreedAtExit[] = "the process is exiting; its model is freed";

// A shared library opened only to learn whether it loads, and why not.
#ifdef _WIN32
void *open_library(const char *path, bool now) {
    (void)now;
    return (void *)LoadLibraryA(path);
}
void close_library(void *handle) { FreeLibrary((HMODULE)handle); }
const char *open_error() {
    static thread_local char why[64];
    snprintf(why, sizeof why, "LoadLibrary failed: error %lu", GetLastError());
    return why;
}
#else
void *open_library(const char *path, bool now) {
    return dlopen(path, (now ? RTLD_NOW : RTLD_LAZY) | RTLD_LOCAL);
}
void close_library(void *handle) { dlclose(handle); }
const char *open_error() { return dlerror(); }
#endif

}  // namespace

extern "C" {

// The one GPU to run on, or NULL for none.
ggml_backend_dev_t gpu() {
    ggml_backend_dev_t dev = ggml_backend_dev_by_type(GGML_BACKEND_DEVICE_TYPE_GPU);
    return dev ? dev : ggml_backend_dev_by_type(GGML_BACKEND_DEVICE_TYPE_IGPU);
}

int32_t dl_embedder_load_module(const char *path, char *err, size_t err_len) {
    // ggml_backend_load logs a failure without saying why; the loader does.
    // Asked first, a module that will not load never starts ggml.
    void *probe = open_library(path, true);
    if (!probe) {
        const char *why = open_error();
        set_err(err, err_len, why ? why : "dlopen failed");
        return -1;
    }
    close_library(probe);
    init_once();
    ggml_backend_reg_t reg = ggml_backend_load(path);
    if (!reg) {
        set_err(err, err_len, "loaded, but ggml did not take it as a backend");
        return -1;
    }
    return (int32_t)ggml_backend_reg_dev_count(reg);
}

int32_t dl_embedder_can_load(const char *name) {
    void *handle = open_library(name, false);
    if (!handle) return 0;
    close_library(handle);
    return 1;
}

int32_t dl_embedder_gpu_available(void) {
    init_once();
    return gpu() ? 1 : 0;
}

const char *dl_embedder_device_for(int32_t use_gpu) {
    init_once();
    ggml_backend_dev_t dev = use_gpu ? gpu() : nullptr;
    return dev ? ggml_backend_dev_name(dev) : "CPU";
}

dl_embedder *dl_embedder_open(const char *model_path, int32_t n_ctx, int32_t n_threads,
                              int32_t use_gpu, int32_t n_seq_max, int32_t n_tokens, char *err,
                              size_t err_len) {
    init_once();
    if (n_seq_max < 1) n_seq_max = 1;
    if (n_tokens < n_ctx) n_tokens = n_ctx;
    llama_model_params mp = llama_model_default_params();
    ggml_backend_dev_t dev = use_gpu ? gpu() : nullptr;
    ggml_backend_dev_t devices[] = {dev, nullptr};
    mp.devices = devices;
    mp.n_gpu_layers = dev ? -1 : 0;
    llama_model *model = llama_model_load_from_file(model_path, mp);
    if (!model) {
        set_err(err, err_len, "llama.cpp could not load the model");
        return nullptr;
    }
    llama_context_params cp = llama_context_default_params();
    // Each input has n_ctx positions of its own. The model keeps no cache,
    // so one call attends over every token in it, inputs masked from each
    // other: its cost grows with the square of n_tokens, not of n_ctx.
    cp.n_ctx = n_ctx * n_seq_max;
    cp.n_batch = n_tokens;
    cp.n_ubatch = n_tokens;
    cp.n_seq_max = n_seq_max;
    cp.embeddings = true;
    cp.swa_full = false;
    cp.no_perf = true;
    // Otherwise llama.cpp sends a large batch's matrix products to the GPU
    // even with every layer on the CPU.
    cp.op_offload = dev != nullptr;
    if (n_threads > 0) {
        cp.n_threads = n_threads;
        cp.n_threads_batch = n_threads;
    }
    llama_context *ctx = llama_init_from_model(model, cp);
    if (!ctx) {
        llama_model_free(model);
        set_err(err, err_len, "llama.cpp could not make an embedding context");
        return nullptr;
    }
    if (llama_pooling_type(ctx) == LLAMA_POOLING_TYPE_NONE) {
        llama_free(ctx);
        llama_model_free(model);
        set_err(err, err_len, "the model pools nothing: not an embedding model");
        return nullptr;
    }
    auto *e = new dl_embedder{{}, model, ctx, nullptr, dev, n_threads,
                              dev ? ggml_backend_dev_name(dev) : "CPU"};
    track(e);
    return e;
}

void dl_embedder_close(dl_embedder *e) {
    if (!e) return;
    untrack(e);
    {
        std::lock_guard<std::mutex> one(e->mu);
        if (e->model) free_model(e);
    }
    delete e;
}

const char *dl_embedder_device(const dl_embedder *e) { return e->device; }

int32_t dl_embedder_n_embd(const dl_embedder *e) {
    std::lock_guard<std::mutex> one(e->mu);
    return e->model ? llama_model_n_embd_out(e->model) : 0;
}

int32_t dl_embedder_n_ctx(const dl_embedder *e) {
    std::lock_guard<std::mutex> one(e->mu);
    return e->model ? (int32_t)llama_n_ctx_seq(e->ctx) : 0;
}

int32_t dl_embedder_n_seq_max(const dl_embedder *e) {
    std::lock_guard<std::mutex> one(e->mu);
    return e->model ? (int32_t)llama_n_seq_max(e->ctx) : 0;
}

int32_t dl_embedder_keeps_cache(const dl_embedder *e) {
    std::lock_guard<std::mutex> one(e->mu);
    return e->model ? llama_get_memory(e->ctx) != nullptr : 0;
}

int32_t dl_embedder_n_tokens(const dl_embedder *e) {
    std::lock_guard<std::mutex> one(e->mu);
    return e->model ? (int32_t)llama_n_ubatch(e->ctx) : 0;
}

dl_tokenizer *dl_tokenizer_open(const char *model_path, char *err, size_t err_len) {
    init_once();
    llama_model_params mp = llama_model_default_params();
    mp.vocab_only = true;
    mp.n_gpu_layers = 0;
    llama_model *model = llama_model_load_from_file(model_path, mp);
    if (!model) {
        set_err(err, err_len, "llama.cpp could not read the model's vocabulary");
        return nullptr;
    }
    return new dl_tokenizer{model};
}

void dl_tokenizer_close(dl_tokenizer *t) {
    if (!t) return;
    llama_model_free(t->model);
    delete t;
}

int32_t dl_tokenizer_ends(const dl_tokenizer *t, const char *text, int32_t text_len,
                          int32_t *out, int32_t cap) {
    const llama_vocab *vocab = llama_model_get_vocab(t->model);
    int32_t n = llama_tokenize(vocab, text, text_len, nullptr, 0, false, false);
    if (n == INT32_MIN) return -1;
    n = n < 0 ? -n : n;
    if (n > cap) return n;
    std::vector<llama_token> tokens(n);
    if (n > 0 && llama_tokenize(vocab, text, text_len, tokens.data(), n, false, false) != n) {
        return -1;
    }
    // A piece spells its token as the model reads it, so it is lined up
    // against the text rather than measured: the tokenizer reads a space
    // as U+2581 (the "▁" SentencePiece marks one with), and a piece spells
    // that back as a space, whether the text had a space or a literal ▁.
    static const char kSpaceMark[] = "\xE2\x96\x81";
    int32_t at = 0;
    char piece[256];
    for (int32_t i = 0; i < n; i++) {
        int32_t len = llama_token_to_piece(vocab, tokens[i], piece, sizeof piece, 0, false);
        if (len < 0) return -1;
        for (int32_t k = 0; k < len; k++) {
            if (at < text_len && text[at] == piece[k]) {
                at += 1;
            } else if (piece[k] == ' ' && at + 3 <= text_len &&
                       std::memcmp(text + at, kSpaceMark, 3) == 0) {
                at += 3;
            } else {
                return -2;
            }
        }
        out[i] = at;
    }
    return n;
}

int32_t dl_embedder_tokenize(const dl_embedder *e, const char *text, int32_t text_len,
                             int32_t *out, int32_t cap) {
    std::lock_guard<std::mutex> one(e->mu);
    if (!e->model) return -1;
    const llama_vocab *vocab = llama_model_get_vocab(e->model);
    int32_t n = llama_tokenize(vocab, text, text_len, out, cap, true, false);
    // llama.cpp answers "too small" with the negated count.
    return n < 0 && n != INT32_MIN ? -n : n;
}

int32_t dl_embedder_embed(dl_embedder *e, const int32_t *tokens, int32_t n, float *out,
                          char *err, size_t err_len) {
    std::lock_guard<std::mutex> one(e->mu);
    if (!e->model) {
        set_err(err, err_len, kFreedAtExit);
        return -1;
    }
    if (n <= 0 || n > (int32_t)llama_n_ctx_seq(e->ctx)) {
        set_err(err, err_len, "the input is empty or longer than the context");
        return -1;
    }
    llama_memory_clear(llama_get_memory(e->ctx), true);
    const bool encoder_only = llama_model_has_encoder(e->model) && !llama_model_has_decoder(e->model);
    llama_batch b = llama_batch_init(n, 0, 1);
    for (int32_t i = 0; i < n; i++) {
        b.token[i] = tokens[i];
        b.pos[i] = i;
        b.n_seq_id[i] = 1;
        b.seq_id[i][0] = 0;
        b.logits[i] = 1;
    }
    b.n_tokens = n;
    const int32_t rc = encoder_only ? llama_encode(e->ctx, b) : llama_decode(e->ctx, b);
    llama_batch_free(b);
    if (rc != 0) {
        set_err(err, err_len, "llama.cpp failed to evaluate the input");
        return -1;
    }
    const float *pooled = llama_get_embeddings_seq(e->ctx, 0);
    if (!pooled) {
        set_err(err, err_len, "llama.cpp returned no pooled embedding");
        return -1;
    }
    std::memcpy(out, pooled, sizeof(float) * (size_t)llama_model_n_embd_out(e->model));
    return 0;
}

int32_t dl_embedder_embed_seqs(dl_embedder *e, const int32_t *tokens, const int32_t *lens,
                               int32_t n_seqs, float *out, char *err, size_t err_len) {
    std::lock_guard<std::mutex> one(e->mu);
    if (!e->model) {
        set_err(err, err_len, kFreedAtExit);
        return -1;
    }
    if (n_seqs <= 0 || n_seqs > (int32_t)llama_n_seq_max(e->ctx)) {
        set_err(err, err_len, "no inputs, or more than the context takes at once");
        return -1;
    }
    int32_t total = 0;
    for (int32_t s = 0; s < n_seqs; s++) {
        if (lens[s] <= 0 || lens[s] > (int32_t)llama_n_ctx_seq(e->ctx)) {
            set_err(err, err_len, "an input is empty or longer than the context");
            return -1;
        }
        total += lens[s];
    }
    if (total > (int32_t)llama_n_ubatch(e->ctx)) {
        set_err(err, err_len, "the inputs are more tokens than one call takes");
        return -1;
    }
    llama_memory_clear(llama_get_memory(e->ctx), true);
    llama_batch b = llama_batch_init(total, 0, 1);
    int32_t i = 0;
    for (int32_t s = 0; s < n_seqs; s++) {
        for (int32_t p = 0; p < lens[s]; p++, i++) {
            b.token[i] = tokens[i];
            b.pos[i] = p;
            b.n_seq_id[i] = 1;
            b.seq_id[i][0] = s;
            b.logits[i] = 1;
        }
    }
    b.n_tokens = total;
    const bool encoder_only = llama_model_has_encoder(e->model) && !llama_model_has_decoder(e->model);
    const int32_t rc = encoder_only ? llama_encode(e->ctx, b) : llama_decode(e->ctx, b);
    llama_batch_free(b);
    if (rc != 0) {
        set_err(err, err_len, "llama.cpp failed to evaluate the inputs");
        return -1;
    }
    const size_t n_embd = (size_t)llama_model_n_embd_out(e->model);
    for (int32_t s = 0; s < n_seqs; s++) {
        const float *pooled = llama_get_embeddings_seq(e->ctx, s);
        if (!pooled) {
            set_err(err, err_len, "llama.cpp returned no pooled embedding");
            return -1;
        }
        std::memcpy(out + (size_t)s * n_embd, pooled, sizeof(float) * n_embd);
    }
    return 0;
}

int32_t dl_embedder_open_images(dl_embedder *e, const char *mmproj_path, int32_t image_tokens,
                                char *err, size_t err_len) {
    std::lock_guard<std::mutex> one(e->mu);
    if (!e->model) {
        set_err(err, err_len, kFreedAtExit);
        return -1;
    }
    if (e->images) {
        set_err(err, err_len, "this embedder has read an image projector already");
        return -1;
    }
    mtmd_context_params mp = mtmd_context_params_default();
    mp.use_gpu = e->dev != nullptr;
    mp.device = e->dev;
    mp.print_timings = false;
    mp.warmup = false;
    if (e->n_threads > 0) mp.n_threads = e->n_threads;
    if (image_tokens <= 0) {
        set_err(err, err_len, "an image must be some tokens");
        return -1;
    }
    // With third-party/llama_cpp's patch, Gemma's projector scales every
    // image to fill this budget, as the model's reference processor does.
    mp.image_max_tokens = image_tokens;
    mtmd_context *images = mtmd_init_from_file(mmproj_path, e->model, mp);
    if (!images) {
        set_err(err, err_len, "llama.cpp could not read the image projector for this model");
        return -1;
    }
    if (!mtmd_support_vision(images)) {
        mtmd_free(images);
        set_err(err, err_len, "the projector reads no images");
        return -1;
    }
    e->images = images;
    return 0;
}

int32_t dl_embedder_turn_rgb(const uint8_t *rgb, uint32_t nx, uint32_t ny, int32_t orientation,
                             uint8_t *out, uint32_t *out_nx, uint32_t *out_ny) {
    if (orientation < 1 || orientation > 8) return -1;
    const bool across = orientation >= 5;
    const uint32_t w = across ? ny : nx, h = across ? nx : ny;
    for (uint32_t oy = 0; oy < h; oy++) {
        for (uint32_t ox = 0; ox < w; ox++) {
            // The stored pixel shown at (ox, oy), for each of EXIF's turns.
            uint32_t sx = ox, sy = oy;
            switch (orientation) {
                case 2: sx = nx - 1 - ox; break;
                case 3: sx = nx - 1 - ox; sy = ny - 1 - oy; break;
                case 4: sy = ny - 1 - oy; break;
                case 5: sx = oy; sy = ox; break;
                case 6: sx = oy; sy = ny - 1 - ox; break;
                case 7: sx = nx - 1 - oy; sy = ny - 1 - ox; break;
                case 8: sx = nx - 1 - oy; sy = ox; break;
                default: break;
            }
            std::memcpy(out + 3 * ((size_t)oy * w + ox), rgb + 3 * ((size_t)sy * nx + sx), 3);
        }
    }
    *out_nx = w;
    *out_ny = h;
    return 0;
}

static bool ready_for_images(dl_embedder *e, char *err, size_t err_len) {
    if (!e->model) {
        set_err(err, err_len, kFreedAtExit);
        return false;
    }
    if (!e->images) {
        set_err(err, err_len, "no image projector: call dl_embedder_open_images first");
        return false;
    }
    return true;
}

// Embeds bitmap, as stored, turned as EXIF's orientation says; frees it.
// The caller holds e->mu.
static int32_t embed_bitmap(dl_embedder *e, mtmd_bitmap *bitmap, int32_t orientation, float *out, char *err,
                            size_t err_len) {
    if (orientation != 1) {
        const uint32_t nx = mtmd_bitmap_get_nx(bitmap), ny = mtmd_bitmap_get_ny(bitmap);
        std::vector<uint8_t> shown((size_t)nx * ny * 3);
        uint32_t w = 0, h = 0;
        const int32_t turned =
            dl_embedder_turn_rgb(mtmd_bitmap_get_data(bitmap), nx, ny, orientation, shown.data(), &w, &h);
        mtmd_bitmap_free(bitmap);
        if (turned != 0) {
            set_err(err, err_len, "an orientation that is not one of EXIF's 1 to 8");
            return -1;
        }
        bitmap = mtmd_bitmap_init(w, h, shown.data());
    }
    // The prompt is the image alone; mtmd frames it with the model's
    // image-begin and image-end tokens, and add_special with BOS and EOS.
    mtmd_input_chunks *chunks = mtmd_input_chunks_init();
    const char *marker = mtmd_default_marker();
    mtmd_input_text text{marker, std::strlen(marker), true, true};
    const mtmd_bitmap *one_image = bitmap;
    const int32_t tokenized = mtmd_tokenize(e->images, chunks, &text, &one_image, 1);
    mtmd_bitmap_free(bitmap);
    if (tokenized != 0) {
        mtmd_input_chunks_free(chunks);
        set_err(err, err_len, "llama.cpp could not cut the image into the model's tokens");
        return -1;
    }
    size_t n = 0;
    for (size_t c = 0; c < mtmd_input_chunks_size(chunks); c++) {
        n += mtmd_input_chunk_get_n_tokens(mtmd_input_chunks_get(chunks, c));
    }
    if (n == 0 || n > llama_n_ctx_seq(e->ctx) || n > llama_n_ubatch(e->ctx)) {
        mtmd_input_chunks_free(chunks);
        set_err(err, err_len, "the image is more tokens than the context takes");
        return -1;
    }
    // One batch of text tokens and image rows together: the model attends
    // both ways, so an image evaluated apart from its framing tokens pools
    // to another vector.
    const size_t n_embd_inp = (size_t)llama_model_n_embd_inp(e->model);
    llama_memory_clear(llama_get_memory(e->ctx), true);
    llama_batch_ext *b = llama_batch_ext_init(e->ctx);
    const char *failed = nullptr;
    llama_pos at = 0;
    for (size_t c = 0; c < mtmd_input_chunks_size(chunks) && !failed; c++) {
        const mtmd_input_chunk *chunk = mtmd_input_chunks_get(chunks, c);
        const mtmd_input_chunk_type type = mtmd_input_chunk_get_type(chunk);
        if (type == MTMD_INPUT_CHUNK_TYPE_TEXT) {
            size_t n_text = 0;
            const llama_token *tokens = mtmd_input_chunk_get_tokens_text(chunk, &n_text);
            for (size_t i = 0; i < n_text && !failed; i++, at++) {
                const llama_pos pos[4] = {at, at, at, at};
                const int32_t idx = llama_batch_ext_add_token(b, 0, tokens[i]);
                if (idx < 0 || !llama_batch_ext_set_pos(b, idx, pos) ||
                    !llama_batch_ext_set_output_embd(b, idx, true)) {
                    failed = "llama.cpp refused a text token of the image's prompt";
                }
            }
        } else if (type == MTMD_INPUT_CHUNK_TYPE_IMAGE) {
            if (mtmd_encode_chunk(e->images, chunk) != 0) {
                failed = "llama.cpp failed to encode the image";
                break;
            }
            const float *rows = mtmd_get_output_embd(e->images);
            const size_t n_rows = mtmd_input_chunk_get_n_tokens(chunk);
            for (size_t i = 0; i < n_rows && !failed; i++, at++) {
                const llama_pos pos[4] = {at, at, at, at};
                const int32_t idx =
                    llama_batch_ext_add_embd(b, 0, llama_embd{rows + i * n_embd_inp, 1, n_embd_inp});
                if (idx < 0 || !llama_batch_ext_set_pos(b, idx, pos) ||
                    !llama_batch_ext_set_output_embd(b, idx, true)) {
                    failed = "llama.cpp refused a row of the encoded image";
                }
            }
        } else {
            failed = "the projector made a chunk that is neither text nor image";
        }
    }
    mtmd_input_chunks_free(chunks);
    if (failed) {
        llama_batch_ext_free(b);
        set_err(err, err_len, failed);
        return -1;
    }
    const bool encoder_only = llama_model_has_encoder(e->model) && !llama_model_has_decoder(e->model);
    const int32_t rc =
        llama_process(e->ctx, encoder_only ? LLAMA_PROCESS_TYPE_ENCODE : LLAMA_PROCESS_TYPE_DECODE, b);
    llama_batch_ext_free(b);
    if (rc != 0) {
        set_err(err, err_len, "llama.cpp failed to evaluate the image");
        return -1;
    }
    const float *pooled = llama_get_embeddings_seq(e->ctx, 0);
    if (!pooled) {
        set_err(err, err_len, "llama.cpp returned no pooled embedding");
        return -1;
    }
    std::memcpy(out, pooled, sizeof(float) * (size_t)llama_model_n_embd_out(e->model));
    return (int32_t)n;
}

int32_t dl_embedder_embed_image(dl_embedder *e, const uint8_t *bytes, size_t len, int32_t orientation,
                                float *out, char *err, size_t err_len) {
    std::lock_guard<std::mutex> one(e->mu);
    if (!ready_for_images(e, err, err_len)) return -1;
    mtmd_helper_bitmap_wrapper decoded =
        mtmd_helper_bitmap_init_from_buf(e->images, bytes, len, false, mtmd_helper_init_opt_default());
    if (decoded.video_ctx) mtmd_helper_video_free(decoded.video_ctx);
    if (!decoded.bitmap || mtmd_bitmap_is_audio(decoded.bitmap)) {
        if (decoded.bitmap) mtmd_bitmap_free(decoded.bitmap);
        set_err(err, err_len, "the bytes are not an image llama.cpp decodes (JPEG, PNG, GIF, BMP)");
        return -2;
    }
    // stb_image reads no EXIF, so the pixels come out as stored; the
    // caller says how they are shown.
    return embed_bitmap(e, decoded.bitmap, orientation, out, err, err_len);
}

int32_t dl_embedder_embed_rgb(dl_embedder *e, const uint8_t *rgb, uint32_t nx, uint32_t ny, int32_t orientation,
                              float *out, char *err, size_t err_len) {
    std::lock_guard<std::mutex> one(e->mu);
    if (!ready_for_images(e, err, err_len)) return -1;
    if (nx == 0 || ny == 0) {
        set_err(err, err_len, "an image with no pixels");
        return -1;
    }
    return embed_bitmap(e, mtmd_bitmap_init(nx, ny, rgb), orientation, out, err, err_len);
}

}  // extern "C"
