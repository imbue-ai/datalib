# Searching images by meaning

**Status: proposed 2026-12-07. Step 2 of §7 (a vectors file per model,
chunks per model) is built, and of step 3 the move of text to
EmbeddingGemma 2 (llama.cpp b12418, the pins, the notice, a golden from
the reference implementation, the cutoff), then image input in the
embedder (the projector's pin, `Embedder::embed_image`, a golden of the
reference's image vectors); comparing the two models on a real library
is not. Of step 4 the previews crate and `embed_images` are built, as
§5.3 and §5.4 note, and search reads the image vectors (§5.7). Of step
5 the blob images are built, without the blob nodes, as §5.5 notes,
and step 6 without a table of its own, as §5.6 notes.** §2 and §3 are reads of
the tree and of the published models on that day. §9 lists what was
taken from third parties and not checked.

## 1. The problem

Search by meaning covers text only. A photo in a Lightroom catalog is
found by its caption and keywords, and an image attached to a Slack
message or an email is found by its file name and alt text. Neither is
found by what it shows.

This plan embeds images with a model whose text and image vectors share
one space, so a typed query, in any language the model reads, finds
images by their content. What a person notices:

- A search returns photos and attached images that match the query's
  meaning, beside the documents it returns today.
- Once, after the upgrade, every source's `embed` step runs again,
  because the text model changes (§4). Until a source's `embed` has
  finished, search by meaning finds less in that source.

## 2. What the tree does today

**Text embedding** (`datalib/backend/search_index/README.md`,
`datalib/backend/embedder/README.md`):

1. Each searched source has an `embed` step. It cuts the source's
   documents into chunks and embeds the chunks no vector exists for.
2. A vector is keyed by the BLAKE3 of the exact prompt and by the model
   (`vectors(model, hash, slot)` in `inference_cache.sqlite`), so the
   same text is embedded once.
3. Vectors are in one file, `vectors.<generation>.f16`, beside the
   cache: unit length, 16-bit floats, one dimension for the whole file.
   `put` refuses a batch of another dimension.
4. The `unified_grid_and_search_index` step deletes every vector whose
   model is not the one pinned model, and every vector no chunk names.
5. The applet embeds the query in process, takes the dot product with
   every vector in the memory-mapped file, and fuses that ranking with
   the keyword ranking by reciprocal rank.
6. The model is EmbeddingGemma 300M, run by llama.cpp behind a C shim
   whose only inputs are strings and token ids.

**Images:**

1. **No code of ours decodes an image to pixels.** The server sends
   stored bytes with their content type and the browser decodes them.
   `Cargo.lock` holds no image decoder, and the UI draws no image to a
   canvas.
2. **A Lightroom photo** has a grid row, a data node and
   `datalib:photo/<uuid>`. Its picture is read from the catalog's
   `Previews.lrdata` each time one is asked for, by code private to the
   photos applet (`datalib/backend/applets/src/photos/pictures.rs`).
   Previews are JPEGs at several sizes, with the person's edits
   applied. They are stored unrotated: `ImageCacheEntry.orientation`
   says how to turn them, and the applet writes that as an EXIF tag on
   what it serves.
3. **A blob** is a row of its source's `<group>/ingest/blobs.sqlite`:
   `cas_objects(blake3, byte_len, content_type, bytes)`. The content
   type is sniffed from the bytes. It is served at
   `/data/<group>/<function>/blob/<blake3>`.
4. **No blob or attachment has a grid row, a data node or a `datalib:`
   name.** A message's markdown links its attachments, and that is all.
5. **An email's attachments are not blob rows.** The whole `.eml` is
   one row, and a part is served at
   `…/blob/<eml blake3>/part/<part blake3>`.
6. **The vendored llama.cpp** (tag b10361) compiles none of
   `tools/mtmd`, the part that reads images.

## 3. The model

Requirements: text queries in many languages, a license an MIT project
can ship, and no Python when it runs.

| | EmbeddingGemma 2 | Qwen3-VL-Embedding-2B | SigLIP 2 |
|---|---|---|---|
| Released | 2026-10-06 | 2026-01-07 | 2025-02 |
| License | Apache 2.0 | Apache 2.0 | Apache 2.0 |
| Languages | 100+ | 30+ | 109, trained 90% on English |
| Text and images in one space | yes, 768 values | yes, 2048 values | no: its text side reads 64 tokens |
| Runs in llama.cpp | yes, upstream since PR #30054 | community GGUF; reports of vectors unlike the reference | no; needs ONNX Runtime |
| Download | 310 MB text, 555 MB vision (Q8) | 4.3 GB | 1.5 to 4.5 GB |

**Decision: EmbeddingGemma 2**, for text and for images. It is the only
one of the three that meets all the requirements and runs in the
runtime we already ship, on Metal and through our CUDA module.

Ruled out:

- **Apple's MobileCLIP2**: a research-only license, and English only as
  far as could be told.
- **Meta's MetaCLIP 2, Jina's CLIP v2 and v5**: non-commercial licenses.
- **Mistral Multimodal Embed 1B**: Apache 2.0 and ahead in Mistral's own
  table, but a week old and not loadable by upstream llama.cpp. Worth
  another look later.

**Nothing puts an image into the current EmbeddingGemma's space.**
Version 2 is a different model, so one space means embedding all text
again.

## 4. Decisions

1. **Text moves to EmbeddingGemma 2 now**, before any image is
   embedded. Search then uses one model and one query embedding. The
   old model's vectors stay on disk beside the new ones, in a file
   named for their model, so the two can be compared (§5.1).
2. **Images are embedded on this machine.** Modal is left out for
   images. Text keeps its Modal path.
3. **Lightroom first, then blob rows, then email parts.**
4. **A blob is a thing with a node.** Its home is its source and its
   hash: `<source-id>/BLOB/<blake3>`. Blobs are shared between the
   messages that carry them, so a blob is not a child of any one
   message.
5. **An email attachment is a node too**, by the same recipe, built
   last.

## 5. The design

### 5.1 Vectors

- **One vectors file per key, with the model's name in the file's
  name**, and its own row in `vector_file`. Text vectors and image
  vectors are in separate files even though one model makes both,
  because an image search reads only image vectors.
- **Note to ourselves: the old and the new text vectors live side by
  side.** The new model's vectors go into a file named for it, and the
  old model's are kept, not swept, so the two can be compared on one
  library. Three things follow:
  1. Today's file, `vectors.<generation>.f16`, names no model. It is
     renamed for the old model when the cache's shape changes, not
     emptied.
  2. The sweep keeps the files of a short list of models, not one.
     When the comparison is done the old model leaves the list and its
     file is deleted.
  3. A text vector's hash is of its prompt. If the new model's prompt
     format differs, the new chunks' hashes name no old vector, and the
     old vectors cannot be joined to documents through
     `search_chunks`. **Settled in step 2: each model keeps its own
     chunk rows** (`search_chunked` names the model). A model counts
     the chunk budget in its own tokens, so its chunks can fall
     elsewhere whatever its prompt says, and hashing the text without
     the framing would have needed every existing chunk's text again
     to rehash it, which the cache does not hold.
- **The text key** is the text model's file and SHA-256, as now.
- **The image key** adds the vision file's SHA-256 and the image token
  budget, since either changes the vector. The whole library uses one
  budget.
- **An image vector's hash** is the BLAKE3 of the image bytes handed to
  the model. A Lightroom preview's hash also covers its orientation
  code, because the same bytes turned another way are another image.
- **The sweep** runs per key: it deletes a key's vectors that nothing
  names, and whole files whose key is not on this build's list.

### 5.2 The embedder

- Bump the vendored llama.cpp to a tag with PR #30054 and compile
  `tools/mtmd`.
- The C shim gains one entry that takes encoded image bytes and returns
  a vector. llama.cpp's bundled decoder reads JPEG, PNG and GIF.
- **WebP, HEIC and AVIF are not decoded at first.** Each such image
  gets a `problems` row, so a Manage row shows how many images search
  cannot see.
- Pin the two new GGUFs in `runtime/src/models.rs` and
  `third-party/embedding_models/`. The Gemma Terms `NOTICE` is replaced
  by Apache 2.0's.

### 5.3 The `embed_images` step

One per source that has images, under the `embedder` lock, reading the
grid index as `embed` does.

- **Its input is a list of (node uuid, image hash, where the bytes
  are).** "Where the bytes are" is a closed set, an enum:
  1. a Lightroom preview,
  2. a blob row,
  3. a MIME part of a stored `.eml`.
  Adding a kind adds one reader and changes nothing in the cache, the
  vectors file or search.
- It embeds each hash no vector exists for and commits after each
  batch, so a run that is stopped loses one batch.
- It skips images under a minimum size (tracking pixels, icons). The
  size is to be chosen in the spike.

**As built for Lightroom** (`datalib_step/lib/src/embed_images.rs`):
there is one kind of bytes so far, so no enum yet. The step reads the
source's photos from the grid index's `source_photos`, and files each
in a `search_images` table of the inference cache with the words its
reader used for the picture (render, size, turn) and the hash of what
the model was handed, or why it was not. A photo whose words have not
moved is not read again. No minimum size: a Lightroom preview is never
an icon.

**As built for blobs**: the enum is `Where`, with two kinds, a
Lightroom photo's previews and a blob row. A `search_images` row is
keyed by its node and which of the node's pictures it is (`picture`),
since a message can carry several. The minimum size is in pixels, read
from the picture's header with `imagesize`: a blob no longer than 128
pixels on its long side (an icon, a custom emoji, a tracking pixel) is
not embedded. One whose header says no size is handed the model, which
says whether it decodes. A blob under the minimum is not filed, so each
run reads its few bytes again. A blob's turn is its EXIF orientation, read with
`kamadak-exif`.

### 5.4 Lightroom

- **The preview readers move to a crate of their own**, say
  `datalib/backend/lightroom_previews`, linked by the applet and by
  `datalib-step`. Its input is `Pictures::Lightroom` from
  `photo_schema`, so it needs no provider crate.
- It returns the current render's digest, its orientation code, the
  sizes on disk, and the JPEG of a chosen size.
  - The applet keeps `Size` and its EXIF tag.
  - The step asks for the smallest size at least as large as the model
    reads, and turns the pixels itself.
- **What changed:** `file_changes_scan` on `previews.db` says with one
  `stat` whether anything did. When it has, the step compares each
  photo's (file uuid, digest, orientation) with what it embedded last
  and reads only the JPEGs that differ.
- **A photo with no preview**: Lightroom builds one only once a photo
  has been viewed or previews were asked for. The step reads the
  original when it is a format it decodes, and otherwise records a
  `problems` row.

**As built:** the step reads `previews.db` once a run, one query for
every photo's render, rather than asking `file_changes_scan` first; it
then reads only the JPEGs whose render, size or turn moved. The
embedder's shim turns the decoded pixels by the EXIF orientation the
step passes, so the same code serves any image with an orientation. A
photo with no preview is a `no_picture` problem; the original is not
read yet.

### 5.5 Blobs

- **A blob's node uuid** is minted from (source id, `blob`, BLAKE3).
  The same bytes in two sources are two nodes and one cached vector.
- **Render writes the nodes and the edges.** A message that carries a
  blob gets an edge to the blob's node, a new `EdgeKind`, so an image
  that search finds can list the messages it is in.
- **A grid row for each image blob**, so search has a row to return.
  The uuid recipe holds for any blob; rows for blobs that are not
  images are left for later.
- **The address** `/data/<group>/<function>/blob/<blake3>` names a
  function that is in practice always `ingest`. Whether to serve
  `<source-id>/BLOB/<blake3>` as the one address, with the old one kept
  for links already written into rendered documents, is open (§8).

**As built: no blob node, no edge, no grid row for a blob.** A node has
one owner (`docs/dev/datalib_nodes.md` §"`parent_uuid`, `sort_key`,
`read_uuid`, `place_uuid`": a store refuses a second), and a blob in
three messages would have three documents telling of it. A node that
owns itself would need one render unit to emit every blob of a source.
So a picture is filed at the row that carries it instead, as a chunk of
text is: a document lists the images its rows carry in `row_images`
(the row, the blob's BLAKE3, the step whose blob store keeps it), the
index copies it, `embed_images` reads it, and search finds the message
or the note. The same bytes in two messages are two filings and one
vector. A list of the messages one image is in is a query over
`row_images` by `blake3`. Which renders fill it:
1. chat-common, for each attachment whose bytes the blob store holds:
   every chat source that stores files, and email (§5.6).
2. Markdown, for each image a note's links name.
Notion, GitHub, GitLab and Google Drive keep images in their blob
stores too but render them outside chat-common, and do not fill it
yet. Whether a blob still wants a node of its own, for the Library
tree, is §8's question 2.

### 5.6 Email parts

A part's node is minted from (source id, `blob`, the part's own
BLAKE3): the same recipe as a blob row, so an attachment has one
identity whether it arrived as a blob of its own or inside an `.eml`.
Render, which walks each message, writes a table from a part's hash to
the `.eml` that holds it. Serving and `embed_images` read a part
through that table.

**As built: no table of its own, and no part node** (§5.5 says why
there is no blob node). The email render tells chat-common which parts
each email carries, attached or inline, since no attachment of the
email's item lists them; chat-common writes each image part to
`row_images` with the key the `.eml` is kept under (`message_edge`,
`message_ref`). `embed_images` reads that key's message from the blob
store and takes the part whose decoded bytes hash to the row's BLAKE3,
the way serving already reads a part. An image sent once in Slack and
once in an email is one vector.

### 5.7 Search

- The applet embeds the query once, with the text model, and reads both
  vectors files.
- The image ranking is a third list in the reciprocal-rank fusion,
  beside words and meaning.
- A text-to-image cosine runs lower than a text-to-text one, so images
  get a cutoff of their own, chosen in the spike.
- `embedding_map` keeps reading text vectors only.

**As built:** one cutoff for both. The three made-up images the
embedder is tested on put a caption at about 0.73 from its own picture
and 0.57 from the others, which the text's default of 0.65 already
separates, and a second knob in the search bar is not worth it on that
evidence. A real library's figures may say otherwise. The applet's
cached result lists were keyed on the grid index's commit alone, so a
list ranked before an `embed` or `embed_images` outlived the vectors
they filed; the key now also holds the inference cache's file.

## 6. Existing data

- **Text vectors**: after the upgrade every `embed` step runs again
  and fills the new model's file; meanwhile keyword search is whole and
  search by meaning is partial. The old model's vectors are kept beside
  them until the comparison is done (§5.1), which costs their size on
  disk: 1.5 KB a chunk.
- **The inference cache's tables** change (a `vector_file` row per
  key). A change to those tables empties the cache today; this one
  needs a migration that keeps the old vectors and renames their file.
- **Raw stores** do not change. The blob and part nodes are written by
  render, so they cost a re-render of the sources that have blobs.
- **The `semantic:` cutoff** a person types keeps its meaning; its
  default is chosen again for the new model.

## 7. Order of work

1. **Spike**, on TNG data and on a clone of a real root:
   - bump llama.cpp; embed text and images on Metal and on a T4;
   - compare the vectors with the reference implementation's (an open
     llama.cpp report has CUDA image vectors about 3.5% off for a
     related model);
   - run `scripts/search_eval.py` on the old and the new text vectors;
   - measure images a second, and try queries in several languages;
   - check that `previews.db` can be read while Lightroom has the
     catalog open.
2. **A vectors file per key, named for its model**, with the old
   model's file kept (§5.1). This comes before the model changes, so
   the old vectors are never swept.
3. **Text on EmbeddingGemma 2**: the pins, the notice, the model's own
   prompt formats and context length, a new golden (today's parity test
   compares with qmd's answers for the old model), the cutoff, the
   Docker image. Then compare the two models' vectors on one library,
   and drop the old model from the sweep's list. After that, image
   input in the embedder.
4. **Lightroom**: the previews crate, `embed_images`, search.
5. **Blob nodes, then blob images.**
6. **Email parts.**

## 8. Open questions

1. Does every blob get a grid row, or only an image?
2. Is `<source-id>/BLOB/<blake3>` a served address, a place in the
   Library tree, or both?
3. Which image token budget: the default of 280, or more for photos
   with small detail? It is fixed for a library once chosen.
4. Is a `datalib:photo/<uuid>` enough for a Lightroom photo, or does an
   image blob want the same kind of name?
5. Images on Modal: when, and behind a setting of its own, since
   sending photos off the machine is a larger step than sending text.

## 9. Not checked

- **Quality figures** are the model cards' and papers' own. The one
  table that puts these models side by side is Mistral's.
- **About 5 images a second** for EmbeddingGemma 2 is a third party's
  figure on other hardware. At that rate 300,000 photos take 17 hours.
  No figure was found for a T4. **Measured since, on the CPU only**:
  about 10 s an image on a 4-vCPU x86 VM at the 280-token budget
  (`datalib/backend/embedder/README.md` § "Images"), so 300,000 photos
  would take about 35 days on such a machine. Metal and CUDA are not
  measured yet; the budget (§8, question 3) is the other lever, since
  the encoder's cost grows with the patches it reads.
- **That version 1 and version 2 vectors are incompatible** is assumed:
  nothing published says they are compatible.
- **EmbeddingGemma 2's prompt formats and context length**, read since
  from its `config_sentence_transformers.json` and model card: the same
  prompts as the old model's, and 8,192 tokens; the embedder keeps its
  2,048-token context, twice the longest chunk.
- **That a Lightroom preview has the crop applied**: the ingest notes
  say "edits applied" and do not name the crop.
- **The published vision GGUF** bundles the audio encoder; no
  vision-only file was found.
