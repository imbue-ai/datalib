# AirVisual ingest

The ingest step of an `airvisual` group reads IQAir **AirVisual Pro**s'
own history files into one doltlite raw store:

```
<data_root>/<group>/ingest/entities.doltlite_db
  airvisual_devices            one row per device: serial (the id), name, model, firmware, timezone, last sample
  airvisual_samples            one row per logged line: (device_id, wall_ms) plus a REAL column per measurement
  airvisual_clock_changes      one row per clock jump in history.txt: says what a reading's time means
  airvisual_unplaced_samples   lines logged before the clock was set
  ingested_files               which history files have been read, by content hash, per device
```

**Plain SQL, no payload, no bookkeeping sidecar.** `airvisual_samples`
is keyed `PRIMARY KEY (device_id, wall_ms)` and holds typed columns only:
every column of a line is typed (`Temperature(F)` is `temperature_c`
converted), so keeping the line as JSON beside them would only repeat
it, and a sensor sample has no fetch to retry, so the `_bookkeeping`
row the shared upsert writes per entity would double the row count
for nothing — `file_inventory` makes the same call. `schema_raw::upsert_samples`
is the chunked multi-row upsert, and one device's files all go in one
transaction with its device row and its cursor stamps: a full re-read
is a minute, so the per-file durability `contacts` and `google_takeout`
buy with a transaction per file would rewrite the touched pages once per
file here for nothing
([doltlite.md § What a write costs](/docs/dev/doltlite.md#what-a-write-costs);
1,597 dead chunks per cold run against 174). Measured over two real Pros
(384,622 samples from 24 MB of history text) on doltlite 0.50.3: the
store went from 275 MB with payload and sidecar to 80 MB without, 66 MB
after `dolt_gc()`; the same rows as plain SQLite are 44 MB (33 MB of
rows, 11 MB of primary-key index).
`source_file` is a third of each row; an integer reference into
`ingested_files` would take ~13 MB off, at the cost of the column a
person reads.

**Samples are rows, not time-series chunks.** Storing them in the
chunk encoding `render_time_series` uses
([`time_series.md`](/docs/dev/time_series.md)) would shrink the store
to a few MB, but at this size that is not worth what it costs: the
encoding would become a format kept at rest, which must stay readable
for good rather than costing a re-render when it changes; chunks would
have to be cut by month rather than by position, or re-reading an older
file would rewrite every chunk after it; and the shell could no longer
query or diff a sample by its value. Reconsider if a root holds many
Pros' worth of history.

The one method is `export`, with one `devices` entry per Pro: the folder
it serves over Samba (`smb://<ip>/airvisual`, user `airvisual`, password
shown on the device under *Settings › Network › Access Pro data*),
mounted, or a copy of it. Every `*_AirVisual_values.txt` under a path is
read, archive folders included.

## Why the device's own files, and not IQAir's cloud

The Pro keeps every sample it ever took on its own flash — IQAir says
five years — and the share is the only free route to that history. The
cloud alternatives were measured and are recorded in
[`docs/dev/plans/airvisual.md`](../../../../../docs/dev/plans/airvisual.md):
the no-credential device API (`device.iqair.com/v2/<id>`) keeps only
trailing windows and only for *published* devices, and the dashboard's
CSV export is refused for a private device on the free plan. Reading
the share never touches IQAir's servers, so no plan, no retention
window and no endpoint to be turned off.

## What is on the share

Measured on one Pro (firmware `1.1937`, system `KBG66F85`): 31 history
files, 8.5 MB, 125,487 lines from 2025-01-06.

```
202607_AirVisual_values.txt         the current months, at the root
202608_AirVisual_values.txt
202609_AirVisual_values.txt         still being written
archive1/ … archive4/               one per clock change (see below)
  YYYYMM_AirVisual_values.txt
  corrupt_202509_AirVisual_values.txt
  restored_202509_AirVisual_values.txt
  197001_AirVisual_values.txt       lines logged before NTP set the clock
history.txt                         one JSON line per archive: the clock before and after
latest_config_measurements.json     the device's name, serial, settings and current reading
logs/  update/                      empty
```

**The device starts a new `archiveN/` every time its clock jumps** —
each DST change and the move between time zones, on this unit — and
`history.txt` records the before/after. The files inside are the same
shape as the ones at the root; the step reads them all.

## A device's clock

**A device's `Timestamp` is its local clock read as if it were UTC.** Take
the two sides of a line: `2024/11/03;03:46:10;1730605570` decodes to
03:46:10 UTC, when the device was on UTC−8 and it was 11:46:10 UTC. The value
jumps whenever the local clock does, which a real epoch never does. It was
checked against the wall-clock column on every line of two Pros over more
than three years, across each DST change and a move between time zones.

So the raw store's `wall_ms` is what the device wrote, kept as it wrote it, and
it is wrong by the device's offset. **The render is what turns it into real
time** (`ingest/clock.rs`), so reading a raw store directly means converting
too; `airvisual_devices.last_wall_ms` is the same count.

**One offset per stretch between clock jumps, not the zone's rule for each
moment.** `history.txt` logs each jump with the time zone after it, stored in
`airvisual_clock_changes`. A Pro applies a zone's rule late: by hours, or by a
day. Until it does, its clock means the old offset, and the zone's rule for
that moment is an hour wrong. So the offset after a jump comes from the zone at
the moment after it, and the offset before comes from that minus the jump. A
reading's stretch is the folder its file is in: `archive<N>/` holds what came
before jump N, and the top of the folder what came after the last one. That
also decides the offset in the hour the clocks pass through twice when they
go back. A real time that comes out twice, as in a `corrupt_` / `restored_`
pair, keeps one reading.

A device with no jump on record has only the time zone it says it is in, and
that zone's rule for each reading.

What makes this doubtful is one row, `listing:clock <serial>`: a jump no time
zone explains, a jump its neighbours disagree with, an unknown time zone or none
at all, a line of `history.txt` or an `archive<N>/` it has no line for, and a
newest reading more than fifteen minutes in the future. Where it cannot say,
the reading stays as the device wrote it.

## What a line holds

**A line is `;`-separated and ends in a `;`.** Two header variants:

```
Date;Time;Timestamp;PM2_5(ug/m3);AQI(US);AQI(CN);PM10(ug/m3);PM1(ug/m3);Outdoor AQI(US);Outdoor AQI(CN);Temperature(C);Temperature(F);Humidity(%RH);CO2(ppm);
Date;Time;Timestamp;PM2_5(ug/m3);PM10(ug/m3);PM1(ug/m3);Temperature(C);CO2(ppm);          restored_* only
```

`Timestamp` is the only time the parser uses, and it is **not a real epoch**
(§ "A device's clock"). `Date`/`Time` say the same moment and change
format between files (`2026/09/01` at the root, `9/1/2025` in a
`restored_` file). A blank cell is the sensor being off — the
`corrupt_` files are ~95% blank-sensor lines carrying only the followed
outdoor station's index — and `-1` is a sentinel; both become NULL.
`Temperature(F)` is `Temperature(C)` converted and is not stored. A
column the parser does not know is not stored either, and is named in
the file's `problems` row, so a firmware that adds one is noticed rather
than silently dropped (`a_column_we_do_not_store_is_the_files_row`).

**The month being written ends in a block of NULs** the device has
reserved; the parser trims them. A line cut short by a concurrent write
costs that line (`airvisual_bad_line`, counted as `bad_lines`), not the
file, and the file is re-read next run because its hash moved. A file
with bad lines carries one `problems` row saying how many and which was
first, until it is read again (see "When part of a run fails").

**Sampling is uneven by design.** The interval follows the Pro's
sensor-mode schedule: on this unit 10 s, 5 min and 15 min all appear,
in runs. Thirteen timestamps appear in two files (archive boundaries;
`corrupt_`/`restored_` pairs), which the primary key absorbs — files
are read in path order, so the later path wins, and `source_file` on
the row says which.

**Pre-clock lines.** 27 lines in `197001_…` carry timestamps of a few
seconds to a few days since a boot, not since 1970. Every pre-NTP boot
counts from zero again, so they cannot be keyed on their timestamp; they
go whole into `airvisual_unplaced_samples`, keyed
`{device}#{file}#{line}`, which is stable because the device only
appends.

## Incrementality

`file_changes_scan` + `file_checkpoint`, the same pair `contacts`' `.vcf` mode and
`google_takeout` use: the host-wide fingerprint cache decides which
files to re-hash (`(mtime, size, ctime, inode, dev)` unchanged → reuse the
hash), and `ingested_files` decides which to re-parse (hash unchanged →
skip). Measured over the SMB mount: **17 s cold for the 31 files, 3.9 s
warm with 30 skipped** — the month being written is re-read whole
every run, which is a few thousand lines. macOS's SMB client
synthesizes inodes; on a filesystem without them the cursor falls back
to `(mtime, size, ctime)`, and the worst case after a remount is a re-hash of
8.5 MB, never a re-ingest.

A reset (`datalib-pipeline reset <data_root> <group>/ingest`) empties the store, the
cursor with it; the next run re-reads everything from the share.

**Where the time goes is the share, not the parse.** Measured over two
mounted Pros (91 files, 384,657 lines): a 1,400-line
file costs read 0 ms, parse 18 ms, upsert 29 ms; the cold run's 3
minutes were the scan hashing 24 MB over Wi-Fi. The same 31-file scan
took 8.2 s, 16.7 s and 1.3 s on three consecutive warm runs, with
nothing hashed — the unit on weaker Wi-Fi (41 ms ping, 20–100 KB/s
reads when it was bad) — and 1.5 s then 0.1 s on the other. The
`airvisual_scan` and `airvisual_file` events carry `scan_ms`,
`read_ms`, `parse_ms` and `upsert_ms` so a slow run says which it was.

## Identity and name

A device's **identity is its serial number** — IQAir issues one per
unit, the device reports it in `latest_config_measurements.json`
(`serial_number`), and it is the `device_id` in every sample's
`(device_id, wall_ms)` key, the name of its file cursor, and the seed of
the device's `datalib_nodes` uuid. Its **name** is what a
person calls it: `settings.node_name` from the same file, the name on
the device's screen and in the app. The two are the id/name split
`AGENTS.md` makes for sources, for the same reason — the name can change
without re-keying anything.

Per `devices` entry, `serial` and `name` in the config override what
the folder says; `serial` is required for a copied folder that lacks
the JSON, and a device with no serial from either place fails alone
while the others ingest. The same file also gives `model`,
`mac_address`, `app_version`, `system_version` and `timezone`, kept on
the device row, which is written only when one of those changes
(`upsert_device`), so an unchanged run writes nothing and re-renders
nothing.

## When part of a run fails

Only the store failing fails the step. Everything else costs the thing
that failed, and is a row in the store's `problems` table:

| what | key | when it clears |
| --- | --- | --- |
| a device folder that is missing or empty, usually a share that is not mounted; one that could not be read at all; one with no serial | `listing:device <name or path>` | the next run that reads it |
| a clock that cannot be trusted (§ "A device's clock") | `listing:clock <serial>` | the next run that finds nothing wrong with it |
| entries the walk of a folder could not read | `listing:files <serial>` | the next run whose walk is clean |
| a history file that would not read, or a `latest_config_measurements.json` that would not read or parse | `airvisual_files:<serial>/<path>` | the next run that reads it |
| a history file that would not parse, or lines in one that could not be used | `ingested_files:airvisual/export/<serial>:<path>` | the file changes and is read again |

A history file that would not read gets no `ingested_files` row, so
every run tries it again, and every run reads every device; the first
three kinds are therefore replaced whole at the end of each run,
except that a device the run could not read keeps the `<table>:<id>` rows it
had (when a device cannot even say which serial it is, every serial the
run did not read keeps them). A file that read but would not parse would not parse next
time either, so its `ingested_files` row is written with its problem
row, and it is read again only once it changes. A run told to stop adds
the rows it found before the stop and clears only the `<table>:<id>` rows of
the devices it read. A description that will not parse leaves the
device row as it was rather than blanking its model, firmware and
timezone.

## The TNG fixture

`tests/fixtures/airvisual_tng/` is two Pros' folders in the share's own
layout — *Ten Forward* (a reception fills the lounge with CO₂) and
*Sickbay* (a plasma-coolant leak spikes the particulates) — carrying
every quirk above: an `archive1/` per device, a `197001_` file, a
`corrupt_`/`restored_` pair sharing a timestamp, a `-1` line, and a
live month ending in NULs. Its clocks behave like a real device's: every
`Timestamp` is the line's local time read as UTC, *Sickbay* moves a time zone,
and *Ten Forward* moves one and then takes a clock change hours late, so its
two stretches overlap in its own count. A test holds it to that shape, so
change the fixture's dates with it in mind. The `fixture_e2e` module of
`:airvisual_tests` ingests and renders it; the central fixture pipeline (`//tests/fixtures:ingested_tng`)
carries it as the `ship-air` source, so it reaches the grid golden.
