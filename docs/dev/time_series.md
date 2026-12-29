# Time series

A source whose data is numbers over time has a `render_time_series`
step, which writes those numbers to a store of their own. This doc
covers that path: the stores, how points are encoded, units, the index
and the applet.

Three sources do:

- **Garmin:** its daily metrics, its weigh-ins and each activity's
  per-second samples from the activity's FIT file
  (`datalib/backend/etl/providers/garmin_render/TRANSLATE.md`).
- **YoLink** and **AirVisual:** one time series per device and metric, in
  the unit the raw store holds it, about the device's node. Both go
  through `datalib/backend/etl/timeseries_render/src/time_series.rs`,
  which takes each metric's UCUM unit from the provider's metric table
  (`MetricSpec::unit`).

## The path

```
<source>/ingest  ──render_time_series──▶  <source>/render_time_series/time_series.doltlite_db
                                              rows + points, as chunks
                                                    │
                                    time_series_index (reads each at one commit)
                                                    ▼
             unified_time_series_index/time_series_index/time_series.doltlite_db
                                              rows + where each source's store is, no points
                                                    │
                       unified_time_series_index applet ──▶ Time series card
```

- **`render_time_series`** (`datalib/backend/datalib_step/src/time_series.rs`)
  brings the store to what the source's raw store now holds. What it
  makes again goes to `datalib_etl_time_series::apply`, which writes only
  what differs (§"What a new reading costs"). A file whose time series could not be read (a FIT file that
  will not parse, or one the blob store no longer holds) costs only its
  own time series: it is a warning row in the store's `problems`
  (`datalib_etl_time_series::unreadable_problems`), which
  the index files as a node under the record's (`etl/README.md` §"Problems stay in the step that found them").
- **`time_series_index`** (same file) reads each source store its
  `inputs` name (`*/render_time_series`) at that store's newest commit. It copies the store's
  rows and records the store's path and that commit. It copies no
  points.
- **The applet** (`datalib/backend/applets/src/unified_time_series_index.rs`)
  lists from the index, and reads points from each source's store at
  the commit the index recorded for it.

## A source's store

Two tables (`datalib/backend/time_series_schema/src/`), a `problems`
table (§"The path"), and `organize_raw_cursor`: the raw store's commit
the store was last brought to (§"What a new reading costs").

**`time_series`**, one row per time series:

| Column | Meaning |
| --- | --- |
| `time_series_id` | The primary key, stable across renders: minted by the provider from the source id and `name` (`docs/dev/entity_ids.md`) |
| `source_id` | The source's id |
| `about_uuid` | The node the time series belongs to (an activity, a device), or null for one about the source as a whole |
| `about_name` | What a list calls that node, such as `Morning run · 2369-04-14` |
| `name` | The provider's key for what is measured, such as `resting_hr`; unique within the source and `about_uuid` |
| `human_name` | What is measured, as a person says it, such as `Resting HR`.  |
| `unit` | A UCUM code (§"Units") |
| `value_type` | `integer`, `float` or `text` (`ValueType`) |
| `time_kind` | `instant`: `t` is unix milliseconds. `day`: `t` is days since 1970-01-01, a calendar day as the person lived it, never stored as midnight UTC (`TimeKind`) |
| `point_count`, `first_t`, `last_t` | For listing without reading points |

**`time_series_chunks`**, one row per run of up to 1,024 points of one
time series:

| Column | Meaning |
| --- | --- |
| `time_series_id`, `first_t` | The primary key, so one time series' chunks sit together, in time order |
| `last_t`, `n` | The last `t` in the chunk and how many points it holds |
| `min`, `max`, `sum` | Over the values as numbers; null for text. A bucketed read uses them in place of decoding a chunk that lies inside one bucket |
| `encoding` | Which layout `points` is in; a reader refuses one it does not know |
| `points` | The encoded points (§"The chunk encoding") |

A time series is cut into **months**, runs of thirty days counted from
1970, and each month into chunks by position from its first point. So the
chunks of a month depend on the points of that month and no others: an
append changes only the last chunk, a point added late changes chunks of
its own month, and one month can be made again without reading the rest.

## What a new reading costs

**A sensor source (AirVisual, YoLink)** makes again only the months a
changed reading is in (`Sensors::follow`,
`datalib/backend/etl/timeseries_render/src/sensors.rs`):

1. It asks the raw store which rows changed between the commit in
   `organize_raw_cursor` and the newest one.
2. A changed reading makes its month stale, for its device. A changed
   device, or a change to its clock, makes every month of that device
   stale, since it can move every reading in time.
3. It reads the readings of the stale months, by the raw table's index on
   device and month (`yolink_readings_by_month`,
   `airvisual_samples_by_month`), and replaces those months' chunks.

An AirVisual sample is stored under the time its own clock said, so a
sample can be in the raw store's month before or after the one it was
taken in. The step reads far enough to either side to cover the most that
clock was ever off by.

Where there is no commit to go on from (a first run, a new version of the
render, a raw store whose shape changed), it makes every month, one device
at a time. The cursor is the one a rendered page's store keeps, and moves
only when something was written
([`etl/organize/README.md`](/datalib/backend/etl/organize/README.md)).

**Garmin** reads its whole raw store on every run. An account has a few
values a day and an activity's points come in one file, so there is little
to save.

## The chunk encoding

`datalib/backend/etl/time_series/src/chunk.rs`. A blob is one byte
saying whether the rest is deflated, then:

1. **The count**, as a varint.
2. **The times:** the first `t` and the first gap as zigzag varints,
   then each gap's change from the one before, bit-packed. Evenly
   spaced times pack to a single byte, however many there are.
3. **The values**, after a tag byte saying which of these follows:
   - **Integers:** the first value, then each value's change from the
     one before, bit-packed.
   - **Floats with few decimals:** the fewest decimals `e` (up to 15)
     for which every value times 10^e is an integer that reads back to
     the same bits. Those integers are then stored as integers are, so
     a reading with two decimals costs what an integer costs.
   - **Other floats**, in whichever of three layouts makes the smallest
     blob:
     - **Raw:** 8 bytes each, little-endian.
     - **Binary-scaled:** the fewest binary places `e` for which every
       value times 2^e is an integer, those integers' greatest common
       factor, then the integers divided by it, stored as integers are.
       A latitude from a FIT file is semicircles times 45/2^29, so this
       stores the semicircles.
     - **XOR:** the first value's 64 bits, then each value's bits XORed
       with the one before's, without the zeros at either end, as
       Gorilla does.
   - **Text:** a dictionary of the distinct texts in order of first
     appearance, then each point's index into it, bit-packed.

"Bit-packed" means one byte giving the narrowest bit width that holds
every number in the run, then the numbers at that width, least
significant bit first. The body is deflated when that makes it smaller.
Every layout reads back exactly what was written, NaN, infinities and
-0.0 included; the tests in `chunk.rs` check that, and check that a
cut-off or corrupt blob is an error rather than a panic.

A chunk's `encoding` is the oldest layout version that can read it.
Encoding 1 has every layout above but the binary-scaled and XOR
floats; encoding 2 adds those two. A build that reads only encoding 1
refuses the chunks that use them and reads the rest.

Measured on one person's 13 Garmin activities, 257,694 values at one a
second, the store takes 0.75 bytes a value on disk, against 5.32 for
the FIT files themselves. How to run the measurement, and what the
other chunk sizes and layouts tried showed, are in
`datalib/backend/etl/time_series/measure/README.md`.

A render computing a float should take an offset off before dividing.
For an altitude stored as 2501 with scale 5 and offset 500,
`(2501 - 2500) / 5` is 0.2, but `2501 / 5 - 500` is
0.19999999999998863, which has no short decimal form and costs 8 bytes.

## Units

A unit is a code in UCUM, the Unified Code for Units of Measure
(<https://ucum.org/ucum>), which HL7 FHIR and OpenTelemetry also use.
Some examples:

| What | UCUM |
| --- | --- |
| seconds, metres, kilograms | `s`, `m`, `kg` |
| milliseconds, minutes | `ms`, `min` |
| acceleration | `m/s2` |
| BMI | `kg/m2` |
| heart rate | `{beats}/min` |
| steps, a score | `{steps}`, `{score}` |
| °C, °F | `Cel`, `[degF]` |
| percent | `%` |
| a pure number | `1` |

`Unit::parse` (`datalib/backend/time_series_schema/src/unit.rs`) reads
the whole grammar: prefixes, `.` and `/`, integer exponents,
parentheses, `{annotations}` and integer factors. It knows only the
atoms in its `ATOMS` table; add one there when a source needs it.
`apply` refuses a time series whose unit does not parse.

A parsed unit gives:

- **`quantity()`:** the powers of the seven base quantities, then the
  annotations, such as `L1.T-2` or `T-1{beats}`. Two time series can
  share a chart axis when their quantities are equal. UCUM gives an
  annotation no meaning, but we keep units that differ only in one
  apart, so steps and a score never share an axis.
- **`factor()` and `offset()`:** a value times the factor, plus the
  offset, is in the coherent SI unit of its quantity (kg, not g). The
  offset is non-zero only for °C and °F, which UCUM allows only alone.
- **`label()`:** what an axis prints: `m/s²`, `beats/min`, `°C`.

A source stores values in the unit it gets them in (Garmin's HRV in
`ms`, its intensity minutes in `min`). The reader converts between
units of one quantity.

## The index

The index holds the same `time_series` table as a source's store, with
every source's rows, and one more:

**`time_series_sources`**: `source_id`, `store` (the store's path under
the data root, `/`-separated), and `commit_hash`, the commit of that
store the rows were read at.

A reader opens each source's store at that commit, with a detached
read-only open (`doltlite_raw::open_reader(path, Some(commit))`). So:

- **One index commit is one consistent view.** A render writing its
  store's next commit changes nothing a reader of the index sees until
  `time_series_index` runs again and records the new commit.
- **The index stays small.** It holds one row per time series and one
  per source, so indexing a source costs reading its rows, not its
  points.
- **A source store can change under the index.** A store that was
  deleted no longer has the recorded commit, and one rebuilt in a new
  shape has it only in the old shape, which this build's reads fail on.
  The applet then reports that source's time series as unreadable until
  the index runs again.

A source named in `inputs` with no store yet keeps whatever the index
held for it. A source no longer in `inputs` is dropped: its rows and
its `time_series_sources` row are deleted.

## The applet

`datalib-applet unified_time_series_index`; its routes are in
[`docs/user/applets.md`](../user/applets.md#unified_time_series_index).
The bucketing is `read::answer`
(`datalib/backend/etl/time_series/src/read.rs`), a pure function over the
chunks that overlap the range.

The Time series card (`timeSeriesView()`, its rules in
`datalib/ui/src/cards/timeSeries.ts`) asks for points with a `budget` of
the chart's width in pixels, and asks again for the range a zoom picks,
so a bucket is never wider than a pixel. It converts every value to SI
units with `unit_factor` and `unit_offset` and gives each quantity its
own axis, two at most.

## Charts in documents

A render that wants a chart on a page writes

```html
<div class="time-series-chart" data-time-series="<id> <id>"></div>
```

naming the time series to draw (`time_series_chart` in
`datalib/backend/etl/timeseries_render/src/time_series.rs`). The document
view puts a chart in each such element
(`datalib/ui/src/cards/timeSeriesEmbed.ts`). A time series the index does
not hold is left out; with none left, or on a library that runs no
time-series applet, a sentence says so in the chart's place.

## Rebuilding

Both stores are derived. Each records its shape in `_datalib_meta`.
When the shape changes, the step's `--prepare`, which the runner runs
at each start, reports `needs_rerun`
(`datalib/backend/datalib_step/src/prepare.rs`), and the
step's `store::open` drops each table whose shape changed and creates
it empty, in the same file, before the step fills it again. Because the
index has every `render_time_series` step as an input, it runs after
them and records their new commits.
