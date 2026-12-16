# YoLink (`yolink`)

## YoLink

`type = "yolink"` — YoLink's API (`api`). Mirrors per-device sensor
history — temperature, humidity, water — rendered as one page of
charts.

Each device is one `[[steps.params.api.devices]]` entry:

- `name`: a label of your choosing, which keys the device's readings.
- `kind`: `temperature_humidity` or `watermeter`.
- `start`: the first day to mirror, `YYYY-MM-DD`. Moving it earlier
  fetches the added stretch on the next sync, as far back as YoLink
  still serves; moving it later keeps what is already stored.
- `family_device_id` and `device_udid`: the device's two ids, 32
  lowercase hex characters each.

`docs/user/config_examples/all_sources.toml` shows the shape. The `api`
table also takes `window_days`, how many days each request covers
(default 7), and `overlap_minutes`, how many minutes before its
stretch each request starts, so the newest minutes of the last sync
are asked for again (default 5).

### Limitations

- **Only the devices listed in the config are mirrored, and only
  temperature-and-humidity sensors and water meters.** Cause: Datalib's
  implementation; there is no device discovery, and the history
  download is read for two device kinds only. Changes it: add a
  `devices` entry per device; another kind of device cannot be added.
- **Nothing older than about 66 days before a sync can be fetched,
  whatever `start` says.** Cause: YoLink's history download serves only
  a trailing window, and answers an older request with an empty,
  successful response (measured on one account at about 66 days).
  Datalib does not ask for anything older than 66 days. Nothing changes
  it: history is kept only if Datalib synced while YoLink still served
  it.
- **A stretch with no sync for more than about 66 days is lost for
  good.** Cause: YoLink's retention, as above. Changes it: sync at
  least every few weeks; the mirror keeps everything it already holds.
- **A reading that reaches YoLink more than 5 minutes after it was
  taken, for a stretch Datalib has already fetched, is never fetched.**
  Cause: Datalib's implementation: each stretch is fetched once, and
  only the 5 minutes before it are asked for again. Changes it:
  `overlap_minutes`.
- **A sensor that has stopped reporting looks like a quiet sensor.**
  Cause: YoLink answers an empty body for a stretch with no readings,
  whether the device was quiet or dead. Datalib adds a warning when a
  device's newest reading is more than a day old (`silent:<device>` in
  `problems`). Nothing else changes it.
- **Temperatures are fetched in °C and water in US gallons; any other
  unit makes that stretch fail to read.** Cause: Datalib asks YoLink for
  those units and refuses a reply in another. Nothing changes it.
- **A reading row with one value missing keeps the other value; a row
  that cannot be read makes the whole stretch (`window_days`) fail and
  be asked for again.** Cause: Datalib's implementation.
  Changes it: nothing, except that a smaller `window_days` makes the
  stretch smaller.
- **Renaming a device in the config starts a new history; the old
  readings stay under the old name.** Cause: Datalib's implementation:
  the config `name` keys every reading. Nothing changes it.
- **A device taken out of the config is still shown, with its old
  readings, but is no longer fetched or checked for silence.** Cause:
  Datalib's implementation: device rows are never removed. Nothing
  changes it.
- **Edits and deletions do not apply.** A reading is never changed or
  removed once stored; `when_deleted_upstream` is not offered.
- **Only YoLink's US server (`us.yosmart.com`) is asked.** Cause:
  Datalib's implementation. Whether devices on other YoLink regions can
  be mirrored has not been established.
- **A device's two ids are effectively a password that cannot be
  changed, and `family_device_id` is also kept in the raw store.**
  Cause: YoLink's signed history download needs only those two ids.
  Anyone holding the config, or `family_device_id` with `device_udid`,
  can read that device's history. Nothing changes it; keep the config
  and the raw store private.

### Reading the copy

The render writes one page for the whole source: a chart per quantity
(temperature, relative humidity, liquid volume, with the water meter's
lifetime total on a second chart), and a section per device. The
nodes' `kind` values: `Sensor Timeseries` (the page), `Sensor Device` (one
row per device, its text starting with its name), and the page's
`Opening` and its `Part`s "Devices", which holds the devices, and
"Store". Plots convert to SI (°C,
litres); the raw store and the time series keep the unit YoLink sent.

The `render_time_series` step writes one time series per device and
metric, named `<device>/<metric>`, by instant (Unix milliseconds), into
`<data_root>/<group>/render_time_series/time_series.doltlite_db`. Its
`time_series` table can be read with SQL; the points are compressed in
`time_series_chunks` and are read through the app,
`POST /applet/unified_time_series_index/points` (the app must be
running). For plain numbers, the raw store is simpler: every reading is
one row with its value in a column.

## The raw store

The raw store is `<data_root>/<group>/ingest/entities.doltlite_db`.
The readings come from YoLink's per-device history download
(`https://us.yosmart.com/download/<family_device_id>/<signature>`), a
CSV of one line per sample. Each CSV line becomes one row per metric in
`yolink_readings`, and `payload` is that whole line as a JSON object of
strings, `{header: value}` (`"Time"`, `"Temperature(℃)"`,
`"Humidity(%RH)"`, …), so a temperature-and-humidity line is stored
twice, once per metric. See the `coverage` table for what has been
fetched.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a device's `name` in the config | `yolink_devices.id`, `yolink_readings.device_name`, `coverage.scope` = `device:<name>` |
| a device's `family_device_id` | `yolink_devices.family_device_id` (half of the device's read credential; do not show it) |
| a device's `device_udid` | not stored; it is only in the config |
| one sample of one metric | `yolink_readings.id` = `<device name>#<ts_ms>#<metric>` |

There is no "me": every device is the account owner's.

**The newest reading of each device**, to see which have gone quiet:

```sql
SELECT device_name, datetime(max(ts_ms) / 1000, 'unixepoch') AS last_reading_utc
  FROM yolink_readings GROUP BY device_name ORDER BY last_reading_utc;
```

**Daily average temperature of one device:**

```sql
SELECT date(ts_ms / 1000, 'unixepoch') AS day_utc, avg(value) AS mean_c, count(*) AS n
  FROM yolink_readings
 WHERE device_name = :device AND metric = 'temperature_c'
 GROUP BY day_utc ORDER BY day_utc;
```

**Water used per day**, from the per-reading consumption, in US gallons
and litres. Sum `water_consumption_gal`, never `water_meter_gal`, which
is the meter's lifetime total and only climbs:

```sql
SELECT date(ts_ms / 1000, 'unixepoch') AS day_utc, sum(value) AS gallons,
       sum(value) * 3.785411784 AS litres
  FROM yolink_readings
 WHERE device_name = :device AND metric = 'water_consumption_gal'
 GROUP BY day_utc ORDER BY day_utc;
```

### Is the copy complete?

The newest `sync_runs` row's `status` says how the last run ended. Its
counts (`devices=… windows=… windows_failed=… readings=… errors=…`) are
the message of the newest `download` commit:

```sql
SELECT date, message FROM dolt_log() WHERE message LIKE 'download %' LIMIT 1;
```

**1. What failed:**

```sql
SELECT severity, scope_key, sample FROM problems ORDER BY scope_key;
```

- `listing:<device>`: some stretches of that device's history could not
  be fetched or read (the row names how many and the first); or the
  device was given up on after 30 failures in a row; or its `start` is
  not a date; or every stretch was refused and it has no reading yet,
  which most likely means a wrong id. The missing stretches are asked
  for again on the next sync, but only while they are newer than about
  66 days. The row goes after a sync that fetches the device without a
  failure, or, for the refusals, the first that gets it a reading.
- `silent:<device>` (a warning): no reading in the last day. The device
  may be offline or out of battery; nothing is missing from what YoLink
  holds. The row goes when the device reports again.

**2. What is still owed.** The store records what has been fetched in
`coverage`. A device is complete when it has one span reaching from
its start (or 66 days before the last sync, whichever is later) to the
last sync. More than one span means a stretch between them was never
fetched; if it is more than 66 days old, YoLink no longer has it.

```sql
SELECT d.id AS device,
       count(c.lo) AS spans,
       datetime(min(CAST(c.lo AS INTEGER)) / 1000, 'unixepoch') AS from_utc,
       datetime(max(CAST(c.hi AS INTEGER)) / 1000, 'unixepoch') AS fetched_to_utc,
       datetime(d.start_ms / 1000, 'unixepoch') AS configured_start_utc
  FROM yolink_devices d
  LEFT JOIN coverage c ON c.scope = 'device:' || d.id
 GROUP BY d.id;
```

The holes themselves:

```sql
SELECT scope,
       datetime(CAST(hi AS INTEGER) / 1000, 'unixepoch') AS hole_from_utc,
       datetime(CAST(next_lo AS INTEGER) / 1000, 'unixepoch') AS hole_to_utc
  FROM (SELECT scope, hi, lead(lo) OVER (PARTITION BY scope ORDER BY lo) AS next_lo
          FROM coverage WHERE scope LIKE 'device:%')
 WHERE next_lo IS NOT NULL;
```

### `yolink_devices`

One row per device the config has ever listed. A device taken out of
the config keeps its row.

| column | what it holds |
|---|---|
| `id` | the device's `name` in the config, which keys its readings |
| `family_device_id` | the first part of the device's download link, 32 hex characters: half of its read credential |
| `kind` | `temperature_humidity` or `watermeter` |
| `start_ms` | the configured `start`, as Unix milliseconds of that day's midnight in UTC |

### `yolink_readings`

One row per device, time and metric.

| column | what it holds |
|---|---|
| `id` | `<device name>#<ts_ms>#<metric>` |
| `payload` | the CSV line it came from, as a JSON object of strings, JSONB |
| `device_name` | the device's `name`, `yolink_devices.id` |
| `ts_ms` | when the reading was taken, Unix milliseconds |
| `metric` | `temperature_c` (°C), `humidity_pct` (% relative humidity), `water_meter_gal` (the meter's lifetime total, US gallons) or `water_consumption_gal` (US gallons used since the previous reading) |
| `value` | the number, in the unit the metric's name says |

### `coverage`

The stretches of each device's history that have been fetched, a
stretch with no readings included. A stretch is recorded in the same
transaction as its readings.

| column | what it holds |
|---|---|
| `scope` | `device:<device name>` |
| `lo` | the start of the stretch, Unix milliseconds, zero-padded to 16 digits |
| `hi` | its end, the same way; the newest `hi` is when the last sync that reached this device ran |
