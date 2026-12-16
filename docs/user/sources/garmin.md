# Garmin Connect (`garmin`)

## Garmin

`type = "garmin"` — Garmin Connect's API through latchkey (`api`). Mirrors per-day health metrics (sleep, heart
rate, stress, body battery, HRV, SpO₂, …), weigh-ins, activities with
their original FIT files, devices, records, gear, badges, workouts and
goals. The weigh-ins, each family of daily metrics (sleep, heart rate
and HRV, stress and Body Battery, steps, respiration and SpO₂,
training) and the daily log render as pages with charts; each
activity's page charts its heart rate and speed from its FIT file;
each activity, day, personal record and badge is a node.

latchkey reaches Garmin through its Garmin plugin, which the Add a
source dialog installs into `~/.latchkey/plugins/garmin` the first time
you sign in there. Sign in on Garmin's own page in the browser:

```sh
latchkey auth browser garmin
```

Or import a token folder the `garth` Python tool wrote:

```sh
latchkey auth set-nocurl garmin ~/.garth
```

The sign-in lasts about a year; when it runs out, a sync fails and asks
you to sign in again.

The `api` table's options:

- `since`: the first day to mirror, as a day (`"2024-01-01"`), an RFC
  3339 instant (its date), or an offset from the day of the sync
  (`"-90d"`). Default: a year before the first sync.
- `until`: the last day to mirror, in the same forms. Default: the day
  of the sync. A day in the past fixes the window, so the copy stops
  growing.
- `refresh_days`: how many days after a day ends each sync reads it
  again. Default 7.
- `metrics`: which of the twenty per-day metrics to mirror. Default:
  all of them; a name not among them is refused with the list.
- `activity_files`: fetch each activity's original FIT file. Default
  true.
- `wellness_files`: fetch each day's wellness FIT bundle (all-day
  heart rate, stress, steps, Body Battery and sleep at sensor
  resolution). Default false.

### Limitations

- **With nothing set, the copy starts a year before the first sync and
  never moves later on its own.** Cause: Datalib's implementation; the
  first run records that start in the store
  (`default_since` in `garmin_kept_values`) and every later run
  starts there. Changes it: `since`; moving it earlier backfills once,
  moving it later keeps what is already stored.
- **By default every one of the twenty per-day metrics is mirrored,
  activity FIT files are fetched, and the per-day wellness FIT bundles
  are not.** Cause: Datalib's defaults. Changes it: `metrics`,
  `activity_files`, `wellness_files`.
- **The first sync is slow: one request per metric per day, about
  7,300 requests for a year of history.** Cause: Garmin Connect's API
  answers one day of one metric per request, and Datalib sends one
  request at a time. Changes it: a nearer `since`, or fewer `metrics`;
  `since` can be moved earlier later on.
- **A day's numbers are re-read only until 7 days after the day; a
  change Garmin makes after that is never seen.** Cause: Garmin has no
  "what changed since" API, so Datalib re-reads a trailing window and
  then treats a day as final. A watch that syncs more than a week late
  leaves those days stored as they were (often empty) for good.
  Changes it: `refresh_days`; a larger value re-reads
  every settled day once more, then keeps re-reading that many days.
- **An activity is only seen if its start date is within the last 7
  days when a sync runs, once the window has been listed once.** Cause:
  Datalib's implementation: after the first full listing, each run asks
  the activity listing only from `refresh_days` before today. So an
  activity uploaded late with an older start (a watch that synced after
  two weeks offline, a hand-entered activity dated in the past) is never
  mirrored, and a rename, type change or deletion of an activity older
  than that is never seen. Changes it: a larger `refresh_days`; or
  moving `since` earlier, which makes the next run list everything
  from the new start.
- **A deleted activity disappears from the copy only if it started
  within the last week; older deletions are never noticed.** Cause:
  Datalib's implementation, as above. `when_deleted_upstream` is not
  offered.
- **A deleted weigh-in is noticed on the next sync, anywhere inside
  the window; one older than `since` is kept.** Cause: Datalib re-reads
  the whole window of weigh-ins every run. Devices, personal records,
  gear, badges, workouts and goals are re-read whole every run, so a
  deletion there is noticed on the next sync. Nothing changes it.
- **An activity's FIT file is fetched once and never again, even if
  the activity is edited.** Cause: Datalib's implementation (the
  original upload is taken not to change). An activity with no FIT
  (entered by hand) is asked for again only when its listing entry
  changes.
- **A FIT file larger than 256 MiB is not stored.** Cause: Datalib's
  own size limit. The activity is kept without its file, and a warning
  is in `problems`. Nothing changes it.
- **Menstrual cycle, pregnancy, nutrition, lifestyle logging and golf
  are not mirrored, nor per-activity splits, weather or zone breakdowns
  beyond what the activity detail carries.** Cause: Datalib does not
  ask for those endpoints. Nothing changes it.
- **Only active goals are mirrored.** Cause: Datalib asks the goal
  listing for `status=active`. Nothing changes it.
- **Many mirrored metrics are not rendered: minute-by-minute heart
  rate, stress and Body Battery, steps chart, floors, hydration,
  intensity minutes, training status, endurance and hill scores, daily
  events, and the wellness FIT bundles.** Cause: Datalib's render reads
  only the fields in its table (`daily.rs` `FIELDS`); the rest are in
  the raw store only. Nothing changes it.
- **Only `garmin.com` accounts work; a `garmin.cn` account cannot be
  mirrored.** Cause: Datalib's implementation; every request goes to
  `connectapi.garmin.com`, and the Garmin plugin refuses a token for
  another domain.
- **A metric that fails ten days in a row is dropped for the rest of
  that sync.** Cause: Datalib's implementation, to avoid one failing
  request per day of history. The days it skipped are asked for on the
  next sync. Nothing changes it.
- **The account can only be read; nothing is written to Garmin.**

### Reading the copy

The render writes one overview page (weigh-ins with a chart, one
section per device, store counts), one page per family of daily metrics
that has any value (sleep; heart rate and HRV; stress and Body Battery;
steps and activity; respiration and SpO₂; training and fitness), one
daily log with a section per day, one page per activity, and one page
of records. Grid `kind` values: `Garmin Weight` (the overview),
`Garmin Device`, `Garmin Metrics`, `Garmin Daily Log`, `Garmin Day`,
`Garmin Activity` (its type on its text's second line), `Garmin Records`,
`Garmin Record`, `Garmin Badge`, `Garmin Gear`, `Garmin Workout`,
`Garmin Goal`. The overview, the daily log and the records page also
hold an `Opening` (the title and what comes before the first part).
The overview holds a `Part` "Devices", holding the devices, and a
`Part` "Store"; the records page a `Part` per kind of entry, holding
its entries.

The `render_time_series` step also writes the numbers as time series,
in `<data_root>/<group>/render_time_series/time_series.doltlite_db`:
one per daily field (by calendar day), weight, body fat and BMI (by
instant), and one per field of each activity's FIT file (heart rate,
speed, position, cadence, power and others, by instant, about that
activity's page). The table `time_series` lists them and can be read
with SQL. The points themselves are compressed blobs in
`time_series_chunks` that SQL cannot decode: read them through the app,
`POST /applet/unified_time_series_index/points` with
`{"ids": [...], "from": t, "to": t, "budget": n}` (the app must be
running; above `budget` points, at most 20,000, the answer is buckets
of min, max and mean). A `day` time series counts `t` in days since
1970-01-01 (`date(t * 86400, 'unixepoch')`); an `instant` one counts
milliseconds.

## The raw store

The raw store is `<data_root>/<group>/ingest/entities.doltlite_db`,
with the FIT files and bundles in `blobs.sqlite` beside it. Garmin's
records are kept as Garmin Connect's API (the one the phone app uses,
`connectapi.garmin.com`) returned them. `payload` is the JSON of one
answer, or of one entry of a listing:

- `garmin_daily`: the whole answer of one metric's endpoint for one
  day (`/usersummary-service/usersummary/daily/…`,
  `/wellness-service/wellness/dailySleepData/…`, `/hrv-service/hrv/…`,
  and so on), or JSON `null` when Garmin answered with nothing.
- `garmin_activities`: one entry of
  `/activitylist-service/activities/search/activities`.
- `garmin_activity_details`: `/activity-service/activity/<id>`, or
  JSON `null` when Garmin had no detail.
- `garmin_weigh_ins`: one entry of `allWeightMetrics` inside
  `/weight-service/weight/range/…`.
- `garmin_devices`: one entry of
  `/device-service/deviceregistration/devices`.
- `garmin_items`: one entry of the personal-record, gear, badge,
  workout or goal listing.
- `garmin_account`: `/userprofile-service/socialProfile` and
  `/userprofile-service/userprofile/user-settings`.

No field is set aside as volatile. A device's `lastSyncTimestampGMT`
moves whenever the watch syncs, so a device row changes often.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| an activity id (`activityId`) | `garmin_activities.id`, `garmin_activity_details.id`, `garmin_activity_files.owner_id` (the file row's `id` is `<activity id>#fit`) |
| a device id (`deviceId`) | `garmin_devices.id` |
| a weigh-in (`samplePk`) | `garmin_weigh_ins.id` |
| a metric on a day | `garmin_daily.id` = `<metric>#<YYYY-MM-DD>`, with `metric` and `calendar_date` as columns |
| a day's wellness bundle | `garmin_wellness_files.id` = `<YYYY-MM-DD>#wellness_zip` |
| a personal record, gear, badge, workout or goal | `garmin_items.upstream_id`; the row's `id` is `<kind>#<upstream id>` |
| the account's `displayName` | `garmin_account.display_name` |
| a FIT file or bundle's bytes | `blobs.sqlite` `cas_objects.blake3` = `garmin_activity_files.blake3` or `garmin_wellness_files.blake3` |

**"Me."** The store holds one account, and every row is that person's.
Their name is in the social profile:

```sql
SELECT display_name, json_extract(payload, '$.fullName') AS full_name
  FROM garmin_account WHERE id = 'social_profile';
```

**A metric over days.** The field paths of the usual metrics are in
`garmin_render/src/render/daily.rs` (`FIELDS`); for example the sleep
score and the resting heart rate:

```sql
SELECT calendar_date, json_extract(payload, '$.dailySleepDTO.sleepScores.overall.value') AS sleep_score
  FROM garmin_daily WHERE metric = 'sleep' ORDER BY calendar_date;
SELECT calendar_date, json_extract(payload, '$.restingHeartRate') AS resting_hr
  FROM garmin_daily WHERE metric = 'daily_summary' ORDER BY calendar_date;
```

**How many days each metric holds, and how many had data:**

```sql
SELECT metric, count(*) AS days, sum(json(payload) <> 'null') AS days_with_data,
       min(calendar_date) AS first, max(calendar_date) AS last
  FROM garmin_daily GROUP BY metric;
```

**Weigh-ins in kilograms.** `weight_g` is grams and `timestamp_gmt` is
Unix milliseconds:

```sql
SELECT calendar_date, datetime(timestamp_gmt / 1000, 'unixepoch') AS at_utc,
       weight_g / 1000.0 AS kg, source_type
  FROM garmin_weigh_ins ORDER BY timestamp_gmt DESC;
```

**An activity and its FIT file.** `start_time_gmt` is Garmin's
`startTimeGMT` text. Attach the blob store to get the file's size:

```sql
ATTACH 'file:garmin/ingest/blobs.sqlite?mode=ro' AS cas;
SELECT a.id, a.start_time_gmt, a.activity_type, a.name, c.size_bytes
  FROM garmin_activities a
  LEFT JOIN garmin_activity_files f ON f.id = a.id || '#fit'
  LEFT JOIN cas.cas_objects c ON c.blake3 = f.blake3
 ORDER BY a.start_time_gmt DESC;
```

**What has been listed: `coverage`.** Rows with scope `activities`
are the stretches of start dates the activity listing has walked to its
end; `lo` and `hi` are `YYYY-MM-DD`. Inside a span, every activity
Garmin listed when it was walked is stored.

### Is the copy complete?

The newest `sync_runs` row's `status` says how the last run ended. Its
counts are the message of the store's newest `download` commit:
`errors=`, `listings_failed=` and `phases_failed=`. A run that failed
outright (for example the sign-in expired) leaves neither.

```sql
SELECT date, message FROM dolt_log() WHERE message LIKE 'download %' LIMIT 1;
```

**1. What failed.** Every way a run falls short is a row in `problems`:

```sql
SELECT severity, scope_key, sample, first_seen_at_utc
  FROM problems ORDER BY severity, scope_key;
```

- `garmin_daily:<metric>#<date>`: that day of that metric could not be
  fetched. It goes when a later run fetches it, or `since` moves past
  it.
- `garmin_activity_details:<id>`, `garmin_activity_files:<id>#fit`,
  `garmin_wellness_files:<date>#wellness_zip`: a detail, FIT file or
  bundle that could not be fetched (an error), or a FIT that could not
  be read (a warning; the activity is kept without its file). It goes
  when a later run fetches it, the file answers that there is none, or
  the activity is deleted from the copy.
- `listing:<name>` (`user_settings`, `devices`, `weight`, `activities`,
  `personal_records`, `gear`, `badges`, `workouts`, `goals`): a listing
  that did not answer with a complete list. Nothing was deleted on its
  account, so deletions there are not yet seen. `listing:gear` as a
  warning means the account has no `profileId`, and gear cannot be
  listed at all. It goes on the next run in which the listing answers.
- `phase:<name>` (`devices`, `daily`, `weight`, `activities`,
  `wellness`, `items`): a whole phase failed, or a metric was dropped
  for the run after ten failures in a row. It goes on the next run in
  which the phase runs.
- `skipped:…`: an entry Garmin listed with no id, so it was not stored.

A FIT file that is held but cannot be decoded is a warning row with
stage `time_series` in the `problems` table of
`<group>/render_time_series/time_series.doltlite_db`, not here.

**2. What is still owed.** The download keeps what each record is held
at in `held_version`, so what the next run will fetch can be asked of
the store.

Days of a metric that have settled (more than `refresh_days`, 7 by
default, ago) but are not held at their settle date. `:since` is the
window's start: the config's `since`, else the value of
`default_since` in `garmin_kept_values`. Days within the last week
are re-fetched every run anyway. The boundary day can differ by one
from the run's, which uses the local date:

```sql
WITH RECURSIVE d(day) AS (
  SELECT :since
  UNION ALL SELECT date(day, '+1 day') FROM d WHERE day < date('now', '-7 days'))
SELECT m.metric, count(*) AS days_owed
  FROM d CROSS JOIN (SELECT DISTINCT metric FROM garmin_daily) m
  LEFT JOIN garmin_daily_bookkeeping b ON b.id = m.metric || '#' || d.day
 WHERE b.fetched_at_utc IS NULL OR b.held_version IS NOT date(d.day, '+7 days')
 GROUP BY m.metric;
```

Activities whose detail is not held for the listing entry now stored,
and (with `activity_files` on) FIT files still owed:

```sql
SELECT count(*) AS details_owed FROM garmin_activities a
  LEFT JOIN garmin_activity_details_bookkeeping b ON b.id = a.id
 WHERE a.listing_hash IS NOT NULL
   AND (b.fetched_at_utc IS NULL OR b.held_version IS NOT a.listing_hash);

SELECT count(*) AS files_owed FROM garmin_activities a
  LEFT JOIN garmin_activity_files f ON f.id = a.id || '#fit'
  LEFT JOIN garmin_activity_files_bookkeeping b ON b.id = a.id || '#fit'
 WHERE a.listing_hash IS NOT NULL AND f.blake3 IS NULL
   AND (b.fetched_at_utc IS NULL OR b.held_version IS NOT a.listing_hash);
```

The activity listing is complete back to `since` when one `coverage`
span with scope `activities` reaches from the window's start to the
last run's date; more than one span means a stretch was never listed:

```sql
SELECT lo, hi FROM coverage WHERE scope = 'activities' ORDER BY lo;
```

Weigh-ins keep no such record: the whole window is listed every run,
and a failed chunk is a `listing:weight` row.

### `garmin_account`

One row per account record: `social_profile` and `user_settings`.

| column | what it holds |
|---|---|
| `id` | `social_profile` or `user_settings` |
| `payload` | the endpoint's answer, JSONB |
| `display_name` | the account's `displayName`, which Garmin's per-user paths take |

### `garmin_devices`

One row per device registered to the account. Pruned to the listing
when it is a complete list.

| column | what it holds |
|---|---|
| `id` | Garmin's `deviceId` (else `unitId`) |
| `payload` | the device's entry in the registration listing, JSONB |
| `product_display_name` | `productDisplayName`, the device's model name |

### `garmin_daily`

One row per metric per calendar day asked for. A day with no row was
never fetched, or its fetch failed.

| column | what it holds |
|---|---|
| `id` | `<metric>#<YYYY-MM-DD>` |
| `payload` | the metric's endpoint answer for that day, JSONB; JSON `null` when Garmin had nothing (204, 404, `{}` or `[]`) |
| `metric` | one of the twenty names in `metrics` (`daily_summary`, `sleep`, `hrv`, …) |
| `calendar_date` | the day, `YYYY-MM-DD`, as the account lived it |

### `garmin_weigh_ins`

One row per weigh-in. Rows dated inside the window that Garmin no
longer lists are deleted.

| column | what it holds |
|---|---|
| `id` | Garmin's `samplePk` |
| `payload` | the weigh-in, JSONB (body fat, BMI and the rest are in here) |
| `calendar_date` | `calendarDate`, `YYYY-MM-DD` |
| `timestamp_gmt` | `timestampGMT`, Unix milliseconds |
| `weight_g` | `weight`, in grams |
| `source_type` | `sourceType`, such as `MANUAL` or `INDEX_SCALE` |

### `garmin_activities`

One row per activity, as the activity listing describes it.

| column | what it holds |
|---|---|
| `id` | Garmin's `activityId` |
| `payload` | the activity's listing entry, JSONB |
| `start_time_gmt` | `startTimeGMT`, Garmin's text for the start in UTC |
| `activity_type` | `activityType.typeKey`, such as `running` |
| `name` | `activityName` |
| `listing_hash` | the blake3 of the listing entry; when it changes, the detail is fetched again |

### `garmin_activity_details`

One row per activity whose detail was asked for, keyed like
`garmin_activities`.

| column | what it holds |
|---|---|
| `id` | Garmin's `activityId` |
| `payload` | `/activity-service/activity/<id>`, JSONB; JSON `null` when Garmin had none; SQL NULL when every fetch so far failed |

### `garmin_activity_files`

One row per activity whose FIT file was asked for: the link to its
bytes in `blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<activity id>#fit` |
| `owner_id` | Garmin's `activityId` |
| `name` | `fit` |
| `blake3` | the FIT file's key in `cas_objects`; NULL when Garmin had no file (an activity entered by hand) or the download held no readable FIT |

### `garmin_wellness_files`

One row per day whose wellness bundle was asked for (only with
`wellness_files = true`).

| column | what it holds |
|---|---|
| `id` | `<YYYY-MM-DD>#wellness_zip` |
| `owner_id` | the day |
| `name` | `wellness_zip` |
| `blake3` | the zip's key in `cas_objects`, as Garmin served it; NULL when Garmin had no bundle that day |

### `garmin_items`

One row per entry of the whole-account listings, re-read complete
every run and pruned to them.

| column | what it holds |
|---|---|
| `id` | `<kind>#<upstream id>` |
| `payload` | the entry, JSONB |
| `kind` | `personal_records`, `gear`, `badges`, `workouts` or `goals` (active goals only) |
| `upstream_id` | Garmin's id for it: `id`, `gearPk` or `uuid`, `badgeId` or `badgeUuid`, `workoutId`, `id` or `goalId` |

### `garmin_kept_values`

What the download works out once and keeps for good, one row each.
Unlike `sync_scope_state`, a schema change leaves these alone.

| column | what it holds |
|---|---|
| `name` | `default_since`, or `shared_hash_repair:<table>` |
| `value` | for `default_since`, the window's first day (`YYYY-MM-DD`) when the config sets no `since`: a year before the first run. For `shared_hash_repair:garmin_activity_files` or `…:garmin_wellness_files`, `done`: the file edges an earlier build gave another record's hash have been cleared once, to be fetched again |

### `coverage`

The stretches of start dates the activity listing has walked to its
end (above).

| column | what it holds |
|---|---|
| `scope` | `activities` |
| `lo` | the first start date in the stretch, `YYYY-MM-DD` |
| `hi` | the last, the same way |
