# What the chunk encoding costs

`measure_chunks` encodes real activity data with the chunk encoding in
`../src/chunk.rs` and prints what it costs at three chunk sizes. The
encoding itself is described in `docs/dev/time_series.md` §"The chunk
encoding".

## Running it

The input is a Garmin source's FIT activity files, exported one time
series per activity and record field:

```sh
uv run python -I scripts/fit_time_series_export.py \
    <root>/<garmin source>/ingest/blobs.sqlite > /tmp/series.jsonl
bazelisk build -c opt //datalib/backend/etl/time_series:measure_chunks
bazel-bin/datalib/backend/etl/time_series/measure_chunks /tmp/series.jsonl /tmp/measure
```

Each series is encoded as:

- **Integers:** the raw values the FIT file holds (speed in mm/s,
  latitude in semicircles).
- **Floats:** the values in their unit, as a render stores them (speed
  in m/s, latitude in degrees), with the floats that have no short
  decimal form laid out four ways: raw 8-byte floats, XOR floats,
  binary-scaled integers, and whichever of the three makes the smallest
  blob, which is what the store writes.

"On disk" is a time-series store holding only those chunks, after
`dolt_commit` and `dolt_gc()`, divided by the number of values.

## Results

Measured 2026-10-16 on one person's 13 activities: 167 series,
257,694 values at one a second, 21,228 of them latitude or longitude.
The FIT files themselves take 5.32 bytes a value. Every layout at every
chunk size is in the
[audit of that run](../../../../../docs/dev/audits/2026-12-16_search_measurements.md#what-the-time-series-chunk-encoding-costs).

What it says:

1. **1,024 points a chunk.** With the smallest float layout, going
   from 1,024 to 4,096 saves 9% on disk and going down to 256 costs
   44%. At 1,024, an append rewrites at
   most a kilobyte or so, and a range read decodes at most two chunks
   it does not need whole.
2. **Deflate pays.** Without it, bit-packing alone grows with the chunk
   size, because one large change sets the width for the whole chunk.
   Deflate takes out most of that, at about 10 ns a value to decode:
   10 ms for a million points.
3. **Floats with few decimals cost what integers cost** (0.55 against
   0.57 bytes a value, latitude and longitude aside), because they are
   stored as integers over a power of ten. That only works when the
   render computes a value without rounding error: take an offset off
   before dividing (`docs/dev/time_series.md` §"The chunk encoding" has
   the example).
4. **Latitude and longitude need the binary layout.** In degrees they
   have no short decimal form. As raw 8-byte floats, deflated, they
   cost 3.44 bytes a value at 1,024 points a chunk, 36% of all the
   bytes for 8% of the values. XOR floats (Gorilla's layout) bring that
   to 2.90. But a FIT latitude is semicircles times 180/2^31, which is
   45/2^29, so every value is exactly an integer over 2^29 and they all
   share the factor 45. Stored as those integers divided by 45, which
   is the semicircles again, they cost 1.36, what the raw integers
   cost. Taking the smallest layout per chunk, the store comes to 0.75
   bytes a value on disk, less than storing the raw integers (0.77).
   XOR never made the smallest blob on this data; it is kept for floats
   with neither a short decimal nor a small binary form.
