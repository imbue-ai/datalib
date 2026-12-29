# Audit: what has been measured of search and the chunk encoding, 2026-12-16

A dated record, not reference. These measurements were collected in
[`search.md`](../search.md) and in the time-series `measure_chunks`
README, and moved here on 2026-12-16 at `df0a85a3`. The fusion table
was added to `search.md` in `4f4abaf6` (2026-12-08), the other two
search tables by v0.60.0 (2026-12-07). Read the docs and the code before
repeating a number here as current; what each one decided is in the doc
it came from.

## How the rankings are fused

What [`search.md`](../search.md) §"How the rankings are fused" chose,
measured on a private set of about 600 queries against one real library
of about 1.2M rows. `scripts/search_eval.py run --modes 0 --rankings 1000`
keeps every ranking of each query, so a fusion can be scored offline.
Three quarters of the targets chose the weights, the rest checked them.

Why rank and not score: on that library a description's own photo scored
0.67 to 0.83 against it by EmbeddingGemma 2's cosine, and a query about
something else found its nearest photo at 0.68 at the median.

Against equal weights and a `K` of 60, the textbook values:

| queries | equal, `K` 60: MRR@10, found first | ours |
|---|---|---|
| the held-out quarter, 162 | 0.44, 31% | 0.62, 49% |
| written without looking at any model's answers, 47 | 0.31, 15% | 0.63, 51% |
| a picture's description, 21 | 0.74, 52% | 0.92, 86% |
| in another language than the document, 56 | 0.22, 2% | 0.54, 41% |
| a few of the document's own words, 130 | 0.49, 37% | 0.46, 30% |
| words and a filter, 131 | 0.78, 69% | 0.75, 65% |

The last two rows are the price: a document a few typed words were copied
from now and then falls to second or third behind one that means them. With
`K` at 60 ranks count so evenly that a long document far down both lists
beats the best match by meaning.

Two things tried did no better on the held-out queries: fusing the scores
themselves lost the questions in another language, whose cosines run low,
and keeping pictures a ranking of their own traded the pictures' queries
against everyone else's.

## `ANALYZE` against declared ranks

Why [`search.md`](../search.md) §"Why not `ANALYZE`" declares ranks. On
a library of 1.2M rows in 21 sources, `ANALYZE` took 133 s over
`datalib_nodes`, rated one channel as holding more rows than one source,
and so started at the source. The same plain statements, run as
§"Measuring" there says, each given up at 30 s:

| search | nothing said | `ANALYZE` | ranks |
|---|---|---|---|
| an empty channel in a 585k-row source, grouped | over 30 s | over 30 s | under 1 ms |
| one account in that source, listed | 0.5 s | 21 s | 0.3 s |
| `at:<page> is:document`, a page with two ways, listed | over 30 s | under 1 ms | 10 ms |
| that account and one kind, listed | over 30 s | 7 s | 5 s |

## What each kind of search costs

On the same library, with the ranks, best of two runs, in seconds:

| search | listed | grouped by author |
|---|---|---|
| a 585k-row source | 0.11 | 1.6 |
| it, `is:document` | 0.05 | 3.8 |
| it, an empty channel | 0.00 | 0.00 |
| it, one kind (320k rows) | 0.07 | 4.2 |
| it, one account (585k rows) | 0.13 | 4.7 |
| it, one person (542 rows) | 0.03 | 0.03 |
| that account in a 2k-row source | 0.04 | 0.05 |
| `at:<page> is:document` | 0.01 | 0.01 |
| a label with 14.5k threads, beside its source | 0.03 | 0.08 |
| one account and one kind, no source | 4.5 | 8.4 |

Grouping reads each kept row for its author; the last row is the one no
index serves.

## What the time-series chunk encoding costs

Measured 2026-10-16 with `measure_chunks`, run as
[its README](../../../datalib/backend/etl/time_series/measure/README.md)
says, on one person's 13 Garmin activities: 167 series, 257,694 values
at one a second, 21,228 of them latitude or longitude. The FIT files
themselves take 5.32 bytes a value. The conclusions drawn from it are in
that README.

| points a chunk | as | deflate | blob B/value | lat/long B/value | rest B/value | on disk B/value | decode ns/value |
|---|---|---|---|---|---|---|---|
| 256 | integers | no | 0.98 | 1.39 | 0.94 |  | 4.0 |
| 256 | integers | when smaller | 0.73 | 1.39 | 0.67 | 1.09 | 12.4 |
| 256 | floats, raw | no | 1.48 | 8.05 | 0.89 |  | 2.6 |
| 256 | floats, raw | when smaller | 0.90 | 3.68 | 0.65 | 1.27 | 13.7 |
| 256 | floats, XOR | no | 1.06 | 2.95 | 0.89 |  | 4.0 |
| 256 | floats, XOR | when smaller | 0.84 | 2.94 | 0.65 | 1.21 | 12.0 |
| 256 | floats, binary | no | 0.94 | 1.40 | 0.89 |  | 3.0 |
| 256 | floats, binary | when smaller | 0.71 | 1.40 | 0.65 | 1.08 | 11.0 |
| 256 | floats, smaller | no | 0.94 | 1.40 | 0.89 |  | 3.2 |
| 256 | floats, smaller | when smaller | 0.71 | 1.40 | 0.65 | 1.08 | 11.8 |
| 1024 | integers | no | 1.19 | 1.36 | 1.18 |  | 2.9 |
| 1024 | integers | when smaller | 0.63 | 1.36 | 0.57 | 0.77 | 7.7 |
| 1024 | floats, raw | no | 1.70 | 8.02 | 1.13 |  | 2.9 |
| 1024 | floats, raw | when smaller | 0.79 | 3.44 | 0.55 | 0.93 | 10.2 |
| 1024 | floats, XOR | no | 1.29 | 3.06 | 1.13 |  | 3.5 |
| 1024 | floats, XOR | when smaller | 0.74 | 2.90 | 0.55 | 0.88 | 9.8 |
| 1024 | floats, binary | no | 1.15 | 1.36 | 1.13 |  | 2.8 |
| 1024 | floats, binary | when smaller | 0.62 | 1.36 | 0.55 | 0.75 | 8.3 |
| 1024 | floats, smaller | no | 1.15 | 1.36 | 1.13 |  | 3.0 |
| 1024 | floats, smaller | when smaller | 0.62 | 1.36 | 0.55 | 0.75 | 8.4 |
| 4096 | integers | no | 1.35 | 1.37 | 1.34 |  | 2.7 |
| 4096 | integers | when smaller | 0.61 | 1.37 | 0.54 | 0.70 | 7.7 |
| 4096 | floats, raw | no | 1.84 | 8.01 | 1.29 |  | 2.7 |
| 4096 | floats, raw | when smaller | 0.76 | 3.41 | 0.52 | 0.85 | 7.8 |
| 4096 | floats, XOR | no | 1.44 | 3.08 | 1.29 |  | 4.2 |
| 4096 | floats, XOR | when smaller | 0.72 | 2.87 | 0.52 | 0.81 | 8.3 |
| 4096 | floats, binary | no | 1.30 | 1.37 | 1.29 |  | 2.9 |
| 4096 | floats, binary | when smaller | 0.59 | 1.37 | 0.52 | 0.68 | 6.8 |
| 4096 | floats, smaller | no | 1.30 | 1.37 | 1.29 |  | 3.2 |
| 4096 | floats, smaller | when smaller | 0.59 | 1.37 | 0.52 | 0.68 | 6.8 |
