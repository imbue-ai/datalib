//! What AirVisual's raw rows come to, and that a change to them builds what
//! a run from nothing would.

use datalib_etl_airvisual::ingest::schema_raw::full_ddl;
use datalib_etl_airvisual_render::sensors::SENSORS;
use datalib_etl_organize_replay::World;
use datalib_etl_timeseries_render::sensors::SensorSource;

const SOURCE: &str = "air";
const DEVICE: &str = "INSERT INTO airvisual_devices (id, name, model, timezone) \
     VALUES ('TENFWD10X', 'Ten Forward', '30', 'Europe/Paris')";
/// The clocks go back an hour in Paris, from the device's 06:22 on the
/// morning of the change: UTC+2 before it, UTC+1 after.
const PREVIOUS_S: i64 = 1_730_010_171;
const AFTER_S: i64 = 1_730_006_568;

fn sample(wall_s: i64, file: &str, co2: &str, pm25: &str) -> String {
    format!(
        "INSERT INTO airvisual_samples (device_id, wall_ms, source_file, co2_ppm, pm25_ugm3) \
         VALUES ('TENFWD10X', {wall_s}000, '{file}', {co2}, {pm25})"
    )
}

/// Guards charts an hour in the future: a device's `Timestamp` is its local
/// clock read as UTC, and its count runs backwards when the clocks go back.
#[tokio::test(flavor = "multi_thread")]
async fn a_sample_is_at_its_real_time_and_a_blank_cell_is_none() {
    let source = SensorSource {
        source_id: SOURCE.to_string(),
        sensors: &SENSORS,
    };
    let world = World::new(source, &full_ddl()).await;
    let page = SENSORS.profile.document_uuid(SOURCE);
    let before = sample(
        PREVIOUS_S - 60,
        "archive1/202410_AirVisual_values.txt",
        "425.0",
        "NULL",
    );
    world.after(&[&before]).await;
    let after = sample(AFTER_S + 60, "202410_AirVisual_values.txt", "610.0", "NULL");
    let tree = world.after(&[DEVICE, &after]).await;
    assert!(
        tree.contains("Sensor Device TENFWD10X < Devices"),
        "{tree:?}"
    );

    let change = format!(
        "INSERT INTO airvisual_clock_changes VALUES \
         ('TENFWD10X', 1, {PREVIOUS_S}, {AFTER_S}, 'Europe/Paris')"
    );
    world.after(&[&change]).await;
    let md = world.page(&page);
    assert!(md.contains("### Ten Forward"), "{md}");
    assert!(md.contains("model 30 · clock in Europe/Paris"), "{md}");
    assert!(
        md.contains("| `co2_ppm` | ppm | 2 | 425.0 | 610.0 | 517.5 | 610.0 |"),
        "{md}"
    );
    assert!(
        !md.contains("pm25_ugm3"),
        "a blank cell is no reading: {md}"
    );
    // Real time runs straight through the change: two minutes less three
    // seconds apart, not an hour.
    assert!(
        md.contains("created_at: \"2024-10-27T04:21:51+00:00\""),
        "{md}"
    );
    assert!(
        md.contains("modified_at: \"2024-10-27T04:23:48+00:00\""),
        "{md}"
    );
}
