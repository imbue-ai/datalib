//! What YoLink's raw rows come to, and that a change to them builds what a
//! run from nothing would.

use datalib_etl_organize_replay::World;
use datalib_etl_timeseries_render::sensors::SensorSource;
use datalib_etl_yolink::ingest::schema_raw::full_ddl;
use datalib_etl_yolink_render::sensors::SENSORS;

const SOURCE: &str = "yolink";
/// 2364-04-13T00:00:00Z.
const DAY_MS: i64 = 12_442_118_400_000;
const SECRET: &str = "0123456789abcdef0123456789abcdef";

fn device(name: &str, kind: &str) -> String {
    format!("INSERT INTO yolink_devices VALUES ('{name}', '{SECRET}', '{kind}', {DAY_MS})")
}

fn reading(device: &str, metric: &str, minute: i64, value: f64) -> String {
    let at = DAY_MS + minute * 60_000;
    format!(
        "INSERT INTO yolink_readings (id, device_name, metric, ts_ms, value) \
         VALUES ('{device}#{at}#{metric}', '{device}', '{metric}', {at}, {value})"
    )
}

/// The time series ids of each chart on the page, in order.
fn charts(md: &str) -> Vec<Vec<&str>> {
    let each = md.split("data-time-series=\"").skip(1);
    each.map(|rest| rest.split('"').next().unwrap().split(' ').collect())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_is_a_part_of_the_page_and_a_metric_a_line_on_a_chart() {
    let source = SensorSource {
        source_id: SOURCE.to_string(),
        sensors: &SENSORS,
    };
    let world = World::new(source, &full_ddl()).await;
    let page = SENSORS.profile.document_uuid(SOURCE);
    let chart = |device: &str, metric: &str| {
        datalib_etl_timeseries_render::time_series::time_series_id(
            &SENSORS.profile,
            SOURCE,
            device,
            metric,
        )
    };

    world
        .after(&[&device("galley_fridge", "temperature_humidity")])
        .await;
    let md = world.page(&page);
    assert!(
        md.contains("### galley_fridge") && md.contains("nothing to plot"),
        "{md}"
    );
    assert!(charts(&md).is_empty(), "no reading, no chart");

    // Readings of one device before its row, and out of order.
    let tree = world
        .after(&[
            &reading("water_valve", "water_meter_gal", 0, 100.0),
            &reading("water_valve", "water_consumption_gal", 0, 2.0),
            &reading("galley_fridge", "temperature_c", 5, 4.5),
            &reading("galley_fridge", "temperature_c", 1, 3.5),
        ])
        .await;
    assert!(
        tree.contains("Sensor Device water_valve < Devices"),
        "{tree:?}"
    );
    let md = world.page(&page);
    assert!(md.contains("no longer in the download's config"), "{md}");
    assert!(md.contains("4 points in 3 series"), "{md}");
    // Latest is the last in time, and a meter that only climbs has a chart
    // of its own.
    assert!(md.contains("| 3.500 | 4.500 | 4.000 | 4.500 |"), "{md}");
    let fridge = chart("galley_fridge", "temperature_c");
    let used = chart("water_valve", "water_consumption_gal");
    let meter = chart("water_valve", "water_meter_gal");
    assert_eq!(charts(&md), [vec![&fridge], vec![&used], vec![&meter]]);

    let tree = world
        .after(&[
            &device("water_valve", "watermeter"),
            &reading("sickbay", "temperature_c", 2, 20.0),
            &device("sickbay", "temperature_humidity"),
        ])
        .await;
    assert_eq!(tree.len(), 5, "{tree:?}");
    let md = world.page(&page);
    assert!(!md.contains("no longer in"), "{md}");
    assert!(!md.contains(SECRET), "a read secret is on the page");
    let sickbay = chart("sickbay", "temperature_c");
    assert_eq!(charts(&md)[0], [&fridge, &sickbay], "by the device's name");

    let all = SENSORS.time_series(world.raw_dir(), SOURCE).await.unwrap();
    let all = all.iter().map(|s| (&*s.name, &*s.unit, s.points.len()));
    let all: Vec<_> = all.collect();
    assert_eq!(
        all,
        [
            ("galley_fridge/temperature_c", "Cel", 2),
            ("sickbay/temperature_c", "Cel", 1),
            ("water_valve/water_consumption_gal", "[gal_us]", 1),
            ("water_valve/water_meter_gal", "[gal_us]", 1),
        ]
    );
    let nowhere = world.raw_dir().join("nowhere");
    assert!(SENSORS.time_series(&nowhere, SOURCE).await.is_err());

    let tree = world
        .after(&[
            "DELETE FROM yolink_devices WHERE id = 'galley_fridge'",
            "DELETE FROM yolink_readings WHERE device_name = 'galley_fridge'",
        ])
        .await;
    assert!(!tree.iter().any(|n| n.contains("galley")), "{tree:?}");
    assert_eq!(charts(&world.page(&page))[0], [&sickbay]);
}

/// A new kind of sensor must not make a page that looks complete and is
/// without its readings.
#[tokio::test(flavor = "multi_thread")]
#[should_panic(expected = "a unit would not build")]
async fn a_metric_no_table_knows_is_a_failure() {
    let source = SensorSource {
        source_id: SOURCE.to_string(),
        sensors: &SENSORS,
    };
    let world = World::new(source, &full_ddl()).await;
    world
        .after(&[&reading("gauge", "pressure_psi", 0, 14.7)])
        .await;
}
