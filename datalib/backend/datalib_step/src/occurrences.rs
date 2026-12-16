//! `render_occurrences`: a calendar source's occurrences up to some days
//! past the run's now, one row each
//! (`datalib_etl_calendar_render::occurrences`). This is the step
//! around them: the params, the window, the store and its seal.

use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw;
use datalib_etl_calendar_common::occurrences::Window;
use datalib_etl_calendar_config::CalendarOccurrencesConfig;
use datalib_etl_calendar_render::occurrences::{self, store};
use datalib_schema::problems::{metric_label, Severity, METRIC};
use datalib_time::IsoOffsetTimestamp;
use jiff::civil::Time;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::events::{Emitter, OutputClaim};
use crate::source::StepEnv;
use crate::source_type::SourceType;

/// The step's params, or why a sync would refuse them.
pub fn params(
    env_type: Option<&str>,
    params: serde_json::Value,
) -> Result<CalendarOccurrencesConfig> {
    let source_type = env_type.and_then(SourceType::parse);
    anyhow::ensure!(
        source_type.is_some_and(SourceType::renders_occurrences),
        "`render_occurrences` lists a calendar's occurrences, but this group's type is {}; \
         take the step out of the config",
        env_type.map_or("unset".to_string(), |t| format!("`{t}`"))
    );
    serde_json::from_value(params).context("render_occurrences params")
}

/// From midnight UTC `days_back` days before `now`'s date, or with no
/// `days_back` from the first occurrence there is, to the end of the day
/// `days_ahead` after it. Whole days, so every run on one day lists the
/// same occurrences.
pub fn window(now: Timestamp, cfg: &CalendarOccurrencesConfig) -> Window {
    let midnight = Offset::UTC
        .to_datetime(now)
        .date()
        .to_datetime(Time::midnight());
    let today = Offset::UTC
        .to_timestamp(midnight)
        .expect("the midnight before a run's now is in range");
    let days = |n: i64| SignedDuration::from_hours(24 * n);
    Window {
        from: cfg.days_back.map(|n| {
            today
                .checked_sub(days(i64::from(n)))
                .unwrap_or(Timestamp::MIN)
        }),
        until: today
            .checked_add(days(i64::from(cfg.days_ahead) + 1))
            .unwrap_or(Timestamp::MAX),
    }
}

pub async fn run(
    env: &StepEnv,
    data_root: &Path,
    now: &str,
    params_json: serde_json::Value,
    emitter: &Emitter,
) -> Result<Vec<OutputClaim>> {
    let cfg = params(env.group_type.as_deref(), params_json)?;
    let stamp = datalib_time::split_stamp(now);
    let now = datalib_time::parse_strict(now)
        .with_context(|| format!("the run's now, {now:?}"))?
        .timestamp();
    let window = window(now, &cfg);
    let raw = data_root.join(env.raw_store_rel()?);
    let Some(listed) = occurrences::read(&raw, &window)? else {
        tracing::info!(raw = %raw.display(), "no raw store yet; nothing to list");
        return Ok(Vec::new());
    };
    // An event whose occurrences could not be listed is a warning row in
    // this step's own store, where the Manage row counts it
    // (`datalib_step_problems::of_step`).
    let problems = listed.problems(&env.group);
    let progress = emitter.progress();
    for (severity, n) in [(Severity::Error, 0), (Severity::Warning, problems.len())] {
        progress.metric(METRIC, &[metric_label(severity)], n as i64);
    }

    let db = datalib_etl::layout::render_occurrences_db(data_root, &env.group);
    let pool = store::open(&db).await?;
    let sealed = async {
        store::replace(&pool, &listed, &window).await?;
        datalib_step_problems::replace(&pool, problems, &stamp).await?;
        doltlite_raw::commit_run(
            &pool,
            &format!(
                "render_occurrences: {} occurrences from {} to {}, {} events unlisted",
                listed.rows.len(),
                window.from.map_or("the first".into(), |from| {
                    IsoOffsetTimestamp::utc(from).to_rfc3339()
                }),
                IsoOffsetTimestamp::utc(window.until).to_rfc3339(),
                listed.unlisted.len()
            ),
        )
        .await?;
        doltlite_raw::head_commit(&pool).await
    }
    .await;
    pool.close().await;
    let head = sealed?.context("the occurrences store has no commit after its seal")?;
    progress.metric("last_pass_occurrences", &[], listed.rows.len() as i64);
    tracing::info!(
        occurrences = listed.rows.len(),
        unlisted = listed.unlisted.len(),
        "the occurrences are current"
    );
    Ok(vec![OutputClaim {
        path: env.step.clone(),
        version: head,
        rows: None,
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_is_whole_utc_days_around_now() {
        let now = datalib_time::parse_strict("2026-10-26T15:09:00-07:00")
            .unwrap()
            .timestamp();
        let given = |days_back| {
            let w = window(
                now,
                &CalendarOccurrencesConfig {
                    days_back,
                    days_ahead: 400,
                },
            );
            assert_eq!(
                IsoOffsetTimestamp::utc(w.until).to_rfc3339(),
                "2027-12-01T00:00:00+00:00"
            );
            w.from
                .map(|from| IsoOffsetTimestamp::utc(from).to_rfc3339())
        };
        assert_eq!(given(Some(30)).unwrap(), "2026-09-26T00:00:00+00:00");
        assert_eq!(given(None), None, "the entire past");
    }

    #[test]
    fn params_default_and_refuse_what_they_do_not_know() {
        let cfg = params(Some("calendar"), serde_json::json!({})).unwrap();
        assert_eq!((cfg.days_back, cfg.days_ahead), (None, 400));
        assert!(params(Some("calendar"), serde_json::json!({"horizon": 9})).is_err());
        let err = params(Some("slack"), serde_json::json!({})).unwrap_err();
        assert!(format!("{err:#}").contains("`slack`"), "{err:#}");
    }
}
