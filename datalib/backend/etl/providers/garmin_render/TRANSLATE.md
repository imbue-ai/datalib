# Garmin render

The render step of a `garmin` group turns the raw store into these
markdown documents. A chart on a page is a `data-time-series` element
naming time series from §"Time series"
(`docs/dev/time_series.md` §"Charts in documents"):

| document | what it shows | nodes |
|---|---|---|
| the overview | **Weight**: the latest weigh-in, a chart of every weigh-in (kilograms, with body fat on a second axis when the scale reports it) and a table of the newest thirty. **Devices**: one section per registered device. **Store**: counts, and a per-metric table of days walked against days with data. | `Garmin Weight` for the page (`author` the account's full name); `Garmin Device` per device, its text the device's name and id |
| one per family | one family of per-day metrics: the latest day, a chart per quantity among its number fields, and a table of the newest 90 days | `Garmin Metrics`, one per page |
| the daily log | one section per day with any value, newest first, every family's values on its own line | `Garmin Daily Log` for the page; `Garmin Day` per day, its preview leading with sleep, resting HR, HRV, steps, stress, Body Battery and readiness |
| one per activity | one activity: when its FIT file is held, a chart of its heart rate and speed; then type, start, distance, time, pace, heart rate, calories, training effect and load, the device, whether its FIT file is held | `Garmin Activity`, its text the activity's name, then its type and figures |
| records | personal records, badges, gear, workouts and goals, a section each | `Garmin Records` for the page; `Garmin Record`, `Garmin Badge`, `Garmin Gear`, `Garmin Workout`, `Garmin Goal` per entry |

A family page is written only when some day has a value for it. The
families, and which payload field each value comes from, are the
`FIELDS` table in `src/render/daily.rs`; heart rate, stress, Body
Battery and movement come from the daily summary, the rest from their
own endpoints. A day with several training-readiness entries shows the
one Garmin computed on waking.

Stamps: an activity's `created_at` is its local start with the offset
taken from Garmin's paired GMT and local stamps; a day's is local
midnight with the offset from that day's summary, and is empty without
one. A personal record whose `typeId` is not in the table in
`src/render/records.rs` is shown as `Record type N` with its raw value
rather than guessed at.

Each document is a node at the top of the source, and every piece of it
is one node's body. A family page and an activity page are one piece,
the document's own. The overview, the daily log and the records page
open with an `Opening`, whose body is the title and what comes before
the first part. On the overview a `Part` "Devices" holds the devices
and a `Part` "Store" is the store's counts; on the records page a
`Part` per kind of entry holds its entries; a day is a child of the
daily log.

The minute-by-minute series (heart rate, stress, Body Battery,
respiration, steps) and the wellness bundles are in the raw store only.

## Time series

The `render_time_series` step writes the same data as time series into
`<data_root>/<group>/render_time_series/time_series.doltlite_db`
(`src/render/time_series.rs`), one per metric of the account
(`docs/dev/time_series.md`):

- **Each daily field in `FIELDS`**, by calendar day (`TimeKind::Day`),
  named by its key. Values keep Garmin's unit, written in UCUM by
  `unit_of`: sleep in `s`, HRV in `ms`, intensity minutes in `min`,
  distance in `m`, heart rate as `{beats}/min`, respiration as
  `{breaths}/min`, steps as `{steps}`, floors as `{floors}`, calories
  in `kcal`, SpO₂ in `%`, VO₂ max in `mL/kg/min`, fitness age in `a`
  (years), the scores (sleep, stress, Body Battery, readiness) as
  `{score}`, and a text field as `1`. A number
  field is a `float` time series. A text field (HRV status, readiness
  level) is a `text` time series; a value of the other kind than its
  field's is left out.
- **Weight, body fat and BMI**, from the weigh-ins, by instant
  (`TimeKind::Instant`, the weigh-in's GMT stamp), in `kg`, `%` and
  `kg/m2`. Two weigh-ins at one instant keep the later.
- **Each activity's FIT file**, one time series per `record` field in
  `fit::RECORD_FIELDS` that the file holds (heart rate, cadence,
  distance, speed, altitude, position, power, running dynamics), by
  instant. `about_uuid` is the activity's page and `about_name` its
  name and date. `src/render/fit.rs` decodes the file as raw integers,
  and a scaled field becomes `(raw - offset * scale) / scale`, which
  keeps its decimals. `speed` and `altitude` are left out when the
  file has `enhanced_speed` and `enhanced_altitude`, which carry the
  same readings. A file that is held but cannot be read costs that
  activity's time series and is a warning, stage `time_series`, in
  the `problems` table of the step's own store.

A time series with no points is not written. Its id is minted from the
source id, the word `account` and the field's key, or for an
activity's, the word `activity`, the activity id and the field's name,
so it is the same on every render.

## Incrementality

Every document is in one render unit, keyed by the overview's uuid, which
declares the eight `garmin_*` tables the render reads as whole-table
inputs (`src/render/parse.rs::inputs`). When none of their rows moved
since the last render, the run is skipped for the cost of one
`dolt_log()` query (`timeseries_render`'s `skip_if_current`). Otherwise
every document is rendered again; an unchanged one writes identical
rows, which the render store records as no change, and a document not
emitted (an activity Garmin deleted) leaves the store. `RENDER_VERSION`
in `src/render/mod.rs` is the number to bump when the layout changes.
