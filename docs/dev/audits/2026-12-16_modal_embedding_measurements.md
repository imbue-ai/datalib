# Audit: what has been measured of embedding on Modal, 2026-12-16

A dated record, not reference. These measurements collected in
[`embed_on_modal.md`](../embed_on_modal.md) from releases 0.54.1 to
0.60.0 and were moved here on 2026-12-16, at `df0a85a3a`. **Each one is
labelled with the model it was taken on.** The search model has since
changed from EmbeddingGemma 300M to EmbeddingGemma 2
([`embedder/README.md`](../../../datalib/backend/embedder/README.md)),
and the 300M numbers have not been taken again. Read the code before
repeating a number here as current.

## Why a first embed goes to Modal

**On EmbeddingGemma 300M.** A first embed of a library of 710k chunks
ran at some 12 chunks a second on an M-series Mac's Metal: about 16
hours, and many times that on a Linux box with no GPU or in the docker
image. At that rate the 5,000 chunks of the config example in
`embed_on_modal.md` are about seven minutes of Metal, against a Sandbox
start that took about 107 s the first time an account pulled the image
(below, § "Through the step, first measured").

## One device at a time: `gpu_check`

**On EmbeddingGemma 300M.** `gpu_check` with the module beside it, in
the plain image of 0.54.1 plus cuBLAS from NVIDIA's
`nvidia-cublas-cu12` wheel, over the TNG fixture's 484 prompts (117,839
tokens), and the CPU over the first 352. The module loaded on every
GPU.

| device | prompts/s | tokens/s | $ per M tokens |
|---|---|---|---|
| Modal T4 | 41–43 | 10,000–10,500 | 0.016 |
| Modal A100 40 GB | 56.8 | 13,800 | 0.042 |
| Modal H100 | 87.8 | 21,400 | 0.051 |
| M-series Mac, Metal | 20.6–27.6 | 5,000–6,700 | — |
| Modal's x86 CPU, in the GPU container | 2.0–3.1 | 470–700 | — |

One prompt per call, the first call's start included; the price is the
GPU's list price per second over tokens per second, CPU and memory left
out.

**Agreement.** CUDA against Metal: worst cosine 0.99913, mean 0.99973,
as close as Metal is to the Mac's CPU (0.99936). CUDA against either
CPU: 0.9983 on one 26-token prompt, 0.9993 or better on every other,
the same on all three GPUs.

## Several prompts per call

**On EmbeddingGemma 300M**, over the same prompts, the first call left
out. How the embedder packs prompts into a call is `Batching` in
`datalib/backend/embedder/src/lib.rs`.

| device | 1 per call | 8 per call, 2,048 tokens | 16 per call, 4,096 | 128 per call, 32,768 |
|---|---|---|---|---|
| T4 | 44.3/s | 51.0/s | 29.5/s | 6.9/s |
| A100 40 GB | 81.3/s | 146.5/s | 82.0/s | 26.4/s |
| H100 | 97.1/s | 145.7/s | 82.2/s | 25.1/s |
| Metal (M-series) | 25.6/s | 27.1/s | 23.2/s (8 per call) | 26.2/s (32 per call, 8,192) |

The A100 and H100 tie, so at this size something other than the GPU's
arithmetic bounds them. CUDA against the CPU did not move with the
batching (worst cosine 0.9992 to 0.9995 over 64 prompts). On Metal,
sharing 2,048 tokens took no more memory (2.3 GB peak); 4,096 tokens
took 4.5 GB and 8,192 took 8 to 9 GB.

**Cost.** At 8 per call, a million tokens was $0.013 on a T4, $0.016 on
an A100 and $0.031 on an H100. A library of 710k chunks at some 560
tokens each is about 400M tokens: some $5 on T4s (9 GPU-hours). These
prompts average 243 tokens; a library's longer chunks share a call
less, and gain less. Splitting a run over many Sandboxes costs the same
GPU-seconds as one and divides the wait, plus each one's start.

## Through the step, first measured

**On EmbeddingGemma 300M**, `datalib-step` 0.55.0. The TNG fixture's
74 owed `claude-api` chunks went to one T4 Sandbox: 108.9 s, nearly all
of it the Sandbox's start on an account that had not pulled the image,
about $0.02 at list price. Against the fixture's own vectors the worst
cosine was 0.99966. Then 5,000 made-up prompts of about 2 KB came back
whole from two T4 Sandboxes, 4,096 in 132.8 s and 904 in 96.2 s, worst
cosine 0.99833 against Metal on 50 of them.

## Through the step, at scale

**On EmbeddingGemma 2**, the model 0.60.0's `-cuda` image carries. A
real library's upgrade to 0.60.0 re-embedded every chunk of its sources
on T4 Sandboxes, slices then cut by count: what was owed spread over
100 Sandboxes, 256 to 4,096 prompts a slice. Over ten of them, 1.04M
prompts and 1.0 GB of prompt text in 501 slices, each slice's time from
placement to its answer read back fits 40 ms a prompt and 18.4 µs a
byte, with no fixed part to speak of (least squares over the sources'
totals). These are the constants of `modal::expected_work`. The source
whose Sandboxes waited on their host's name (the comment on `reattach`
in `embed_on_modal.mjs`) is left out.

| prompts | bytes a prompt | slices | Sandbox time | the fit |
|---|---|---|---|---|
| 607,441 | 1,233 | 149 | 38,249 s | 1.00 |
| 321,445 | 372 | 100 | 15,122 s | 1.00 |
| 70,967 | 1,247 | 100 | 4,137 s | 1.08 |
| 11,594 | 656 | 46 | 943 s | 0.64 |
| 6,475 | 1,392 | 26 | 467 s | 0.91 |
| 6,096 | 1,311 | 24 | 523 s | 0.75 |
| 4,180 | 289 | 17 | 213 s | 0.89 |
| 4,004 | 2,515 | 16 | 431 s | 0.80 |
| 3,113 | 1,655 | 13 | 230 s | 0.95 |
| 2,450 | 1,113 | 10 | 143 s | 1.04 |

"The fit" is its estimate over what was measured. A prompt costs as
much as some 2,200 bytes of text besides its own, so in a chat source
of 300-byte messages nearly nine tenths of the time goes by the count.
Slices of 41 to 164 prompts took 7 to 14 s, of which 4 to 7 s went
before the first prompt was embedded.

By count, the largest source's slices of 4,096 prompts took 95 to
571 s, and the run waited on the slowest: 588 s from the first Sandbox
placed to the last answer. Its 38,249 s of Sandbox time over 100
Sandboxes is 382 s each. That is why slices are now cut by expected
work (`modal::Slicer`).

Every source's Sandboxes were placed 2 to 5 s after its run asked,
except the first source to run on the new image, whose 100 were placed
together 54 s after: the account pulling the image, once, before Modal
places any Sandbox and starts to bill. How many Sandboxes a run makes
does not change it.

Of 100 Sandboxes made at once in one of these runs, 69 found their
host's name did not resolve at the first call, and on their first
handles answered one to two minutes after the rest: about three
quarters of that run's Sandbox time. That is why a call made again goes
through a new handle (`reattach` in `embed_on_modal.mjs`).

## A GPU Sandbox's stdout

A slice's answer written to a GPU Sandbox's stdout, 32 MB, arrived as
702 of its 4,096 lines with no error, where the same bytes read as a
file arrived whole. Model not recorded; the loss is the Sandbox's, not
the model's. That is why a slice moves as files.
