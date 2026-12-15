# IQAir AirVisual (`airvisual`)

## IQAir AirVisual (Local)

`type = "airvisual"` — reads each monitor's own history files
(`export`). Mirrors particulates, AQI, CO₂, temperature, humidity and
VOC as time series, rendered as one page of charts.

An AirVisual Pro (IQAir's indoor air-quality monitor) keeps its history
on the unit — no cloud account is involved — and serves it over a Samba
share: `smb://<ip>/airvisual`,
user `airvisual`, with the password shown on the device under
**Settings › Network › Access Pro data**. Mount the share (in the
Finder, **Go › Connect to Server…**) and point one `devices` entry at
the mount, or at a copy of that folder:

```toml fragment
[[steps.params.export.devices]]
path = "/Volumes/airvisual"
```

Every `YYYYMM_AirVisual_values.txt` under the path is read, the
`archive*/` folders the device starts on each clock change too; a
later run re-reads only the month being written. Each device's
identity is its serial and its name is what it calls itself, both read
from the folder's `latest_config_measurements.json`; set `serial` for a
copy without it, and `name` to override what the device says.

### Limitations

- **Only the monitors listed under `devices` are read, and only from
  their own history files; IQAir's cloud is never asked.** Cause:
  Datalib reads the files the AirVisual Pro serves on its Samba share
  (or a copy of them). Changes it: one `devices` entry per monitor,
  each with its folder's `path`.
- **There is no `since`: every history file in the folder is read, as
  far back as the monitor keeps them.** Cause: Datalib's
  implementation. Nothing changes it.
- **A sync can only read what is mounted at that moment.** Cause: the
  export format: the files live on the monitor. If the share is not
  mounted, that device is skipped with a `listing:device …` problem,
  and what is already stored stays. Changes it: mount the share before
  the sync, or point `path` at a copy.
- **The times in the raw store are the monitor's local clock written as
  if it were UTC, not real times.** Cause: the export format: the Pro's
  `Timestamp` column is its local wall clock read as UTC. Datalib keeps
  it as written in `airvisual_samples.wall_ms` and converts to real time
  only in the rendered page and the time series. Nothing changes it;
  read real times from the time series, or convert yourself (see
  Reading the copy).
- **When the monitor's clock jumps in a way no time zone explains, or
  its time zone is unknown, its readings stay at the time it wrote.**
  Cause: Datalib's clock model needs `history.txt` and a known time
  zone. A `listing:clock <serial>` problem says so. Nothing changes it.
- **A reading of exactly `-1` is stored as missing.** Cause: the export
  format uses `-1` as "no reading", and Datalib treats every `-1` (and
  `-1.0`) as that, so a real temperature of −1 °C is lost. Nothing
  changes it.
- **`Temperature(F)` is not kept, and a column Datalib does not know is
  not stored.** Cause: Datalib's implementation; °F is the °C column
  converted, and an unknown column is named in a `file:…` problem so
  it is noticed. Nothing changes it.
- **The outdoor AQI columns are the public station the monitor
  follows, not this monitor's own reading.** Cause: the export format.
- **Lines logged before the monitor set its clock are kept but not
  placed in time and not rendered.** Cause: the export format: their
  `Timestamp` counts from the boot, not from 1970. They are in
  `airvisual_unplaced_samples`. Nothing changes it.
- **Two lines with the same device timestamp keep only one: the one in
  the file whose path sorts later.** Cause: Datalib's implementation:
  a sample is keyed on the device's own timestamp. This merges a
  `corrupt_` / `restored_` pair of the same month; a `restored_` line
  has fewer columns, so the value only the `corrupt_` line had is lost.
  Nothing changes it.
- **A line cut short by the monitor still writing it costs that line;
  the file is read again next sync.** Cause: the export format (the
  month being written is appended to while it is read).
- **A history file or reading removed from the share stays in the
  copy.** Cause: Datalib's implementation: files are only ever added or
  re-read, never forgotten. `when_deleted_upstream` is not offered.
- **A device taken out of the config is still shown with its old
  readings.** Cause: Datalib's implementation: device rows are never
  removed. Nothing changes it.
- **The current month's file is re-read whole on every sync; over a
  slow Wi-Fi share a first sync takes minutes.** Cause: the export
  format (one file per month, appended to) and the share's speed
  (measured: 3 minutes cold for two monitors, mostly hashing 24 MB over
  Wi-Fi). Only changed files are read again.

### Reading the copy

The render writes one page for the whole source: a chart per quantity
(particulates, AQI, CO₂, temperature, humidity, VOC) and a section per
monitor. Grid `kind` values: `Sensor Timeseries` (the page) and
`Sensor Device` (one row per monitor, its text starting with its name).

The `render_time_series` step writes one time series per monitor and
column, named `<serial>/<column>` (for example `<serial>/co2_ppm`),
by instant in **real** Unix milliseconds, into
`<data_root>/<group>/render_time_series/time_series.doltlite_db`. Its
`time_series` table can be read with SQL; the points are compressed in
`time_series_chunks` and are read through the app,
`POST /applet/unified_time_series_index/points` (the app must be
running).

The raw store is `<data_root>/<group>/ingest/entities.doltlite_db`.
Readings are in `airvisual_samples`, one row per monitor and logged
second, a column per measurement; `device_id` is the monitor's serial,
the same as `airvisual_devices.id`. **`wall_ms` is not a real time**: it
is the monitor's local clock written as UTC, so
`datetime(wall_ms / 1000, 'unixepoch')` prints the local time the monitor
showed, and sorting on `wall_ms` is not time order across a clock change.
For real times use the time series, or subtract the monitor's UTC
offset for the stretch the row's `source_file` belongs to (a file under
`archive<N>/` was written before clock change N in
`airvisual_clock_changes`).

## The raw store

The store is read from the AirVisual Pro's own files: the monthly
history files `YYYYMM_AirVisual_values.txt` (one `;`-separated line per
sample, in the folder and in each `archive<N>/`), `history.txt` (one
JSON line per clock change) and `latest_config_measurements.json` (the
monitor's name, serial and settings). There is no `payload` on the
sample rows: every measurement is a typed column, in the unit the
monitor logs it. A blank cell and `-1` are both NULL. There is no
`_bookkeeping` sidecar.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a monitor's serial number | `airvisual_devices.id`, `airvisual_samples.device_id`, `airvisual_clock_changes.device_id`, `ingested_files.scope` = `airvisual/export/<serial>` |
| a monitor's name | `airvisual_devices.name` (the config's `name`, else the monitor's own) |
| a history file | `airvisual_samples.source_file` and `ingested_files.rel_path`, relative to the monitor's folder |
| a line logged before the clock was set | `airvisual_unplaced_samples.id` = `<serial>#<file>#<line>` |

There is no "me": every monitor is the owner's.

**Times.** `wall_ms` (and `airvisual_devices.last_wall_ms`) is the
monitor's local wall clock written as if it were UTC. So this prints
the time the monitor's screen showed:

```sql
SELECT device_id, datetime(wall_ms / 1000, 'unixepoch') AS local_time, co2_ppm, pm25_ugm3
  FROM airvisual_samples WHERE device_id = :serial
 ORDER BY wall_ms DESC LIMIT 20;
```

The real time is `wall_ms` minus the monitor's UTC offset at the time.
For a monitor that has stayed in one time zone with no clock change
recorded, that is the zone's offset (`airvisual_devices.timezone`).
Otherwise it has to be worked out per stretch between clock changes, as
the source's time series already are.

**Daily means, by the monitor's local day:**

```sql
SELECT date(wall_ms / 1000, 'unixepoch') AS local_day,
       avg(pm25_ugm3) AS pm25, avg(co2_ppm) AS co2, max(co2_ppm) AS co2_max,
       count(*) AS samples
  FROM airvisual_samples WHERE device_id = :serial
 GROUP BY local_day ORDER BY local_day;
```

Samples are unevenly spaced by design (the monitor's sensor schedule:
10 seconds, 5 minutes and 15 minutes all occur), so weight by time, not
by row, when an average matters.

### Is the copy complete?

The newest `sync_runs` row says when the last sync ran and how it
ended; the newest commit of the branch `datalib_content` says when
something last changed.

**1. What failed:**

```sql
SELECT severity, scope_key, sample FROM problems ORDER BY scope_key;
```

- `listing:device <name or path>`: a monitor's folder was missing or
  empty (most often the share is not mounted), could not be read, or
  gave no serial. Nothing new was read from that monitor.
- `listing:clock <serial>`: its clock cannot be trusted (a jump no time
  zone explains, an unknown time zone, an `archive<N>/` with no line in
  `history.txt`, a newest reading more than 15 minutes in the future).
  Its readings may be at the wrong real time.
- `listing:files <serial>`: some entries of the folder could not be
  read.
- `airvisual_files:<serial>/<path>`: a history file, or
  `latest_config_measurements.json`, that could not be read. It is
  tried again every sync.
- `ingested_files:airvisual/export/<serial>:<path>`: a history file that would
  not parse, or lines in it that could not be used, or columns in it
  that are not stored. It stays until the file changes.

**2. What is still owed.** The store keeps no owed records: each sync
reads every file whose content changed. What it holds is listed in
`ingested_files`; compare it with the files on the share to see one
that was never read:

```sql
SELECT scope, rel_path, size_bytes, last_finished_at_utc
  FROM ingested_files WHERE scope LIKE 'airvisual/export/%' ORDER BY scope, rel_path;
```

How recent each monitor is, on its own clock:

```sql
SELECT id, name, datetime(last_wall_ms / 1000, 'unixepoch') AS newest_local_time
  FROM airvisual_devices;
```

### `airvisual_devices`

One row per monitor ever read.

| column | what it holds |
|---|---|
| `id` | the serial number, which keys every sample |
| `name` | the config's `name`, else the monitor's own `node_name`, else the serial |
| `model` | `status.model` from `latest_config_measurements.json` |
| `mac_address` | `status.mac_address` |
| `app_version` | `status.app_version`, the firmware |
| `system_version` | `status.system_version` |
| `timezone` | `settings.timezone`, an IANA name such as `Europe/Zurich` |
| `last_wall_ms` | the newest sample's `wall_ms`, on the monitor's own clock (not real time) |

### `airvisual_samples`

One row per monitor and logged second.

| column | what it holds |
|---|---|
| `device_id` | the serial, `airvisual_devices.id` |
| `wall_ms` | the line's `Timestamp` times 1,000: the monitor's local clock written as UTC |
| `pm25_ugm3` | PM2.5, µg/m³ |
| `pm10_ugm3` | PM10, µg/m³ |
| `pm1_ugm3` | PM1, µg/m³ |
| `aqi_us` | the monitor's AQI on the US scale |
| `aqi_cn` | the monitor's AQI on the Chinese scale |
| `outdoor_aqi_us` | the AQI (US) of the public station the monitor follows, not this monitor's |
| `outdoor_aqi_cn` | the same station's AQI on the Chinese scale |
| `temperature_c` | temperature, °C |
| `humidity_pct` | relative humidity, % |
| `co2_ppm` | CO₂, ppm |
| `voc_ppb` | VOC, ppb, on the models that log it |
| `source_file` | the history file the row was last read from, relative to the monitor's folder |

### `airvisual_clock_changes`

One row per line of a monitor's `history.txt`: its clock jumped, and
the files from before the jump went into `archive<archive>/`. Replaced
whole each run.

| column | what it holds |
|---|---|
| `device_id` | the serial |
| `archive` | N of the `archive<N>/` folder this change started |
| `previous_wall_s` | the clock just before the jump, seconds, on the monitor's own count |
| `after_wall_s` | the clock just after it, the same way |
| `after_timezone` | the time zone the monitor said it was in after the jump |

### `airvisual_unplaced_samples`

One row per line logged before the monitor's clock was set (a
`Timestamp` before 2000), which cannot be placed in time.

| column | what it holds |
|---|---|
| `id` | `<serial>#<source_file>#<line_no>` |
| `payload` | the whole line as a JSON object of strings, `{header: value}`, JSONB |
| `device_id` | the serial |
| `source_file` | the file, relative to the monitor's folder |
| `line_no` | the line's number in the file, the header being line 1 |
| `since_boot_s` | the `Timestamp` as logged: seconds since that boot |
