//! The photos applet as the gateway runs it, drawing catalog 03 of
//! lightroom_db_diff: the real binary, a grid index holding three photos
//! that point at the catalog, and the bytes it answers checked against
//! the files Lightroom wrote.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use datalib_photo_schema::{Exposure, MediaKind, NormalizedPhoto, Original, Pictures, Place};
use datalib_sql::test_sql;

const SECRET: &str = "a-test-secret";
/// The Golden Gate photo's file, and the render `previews.db` names
/// current for it.
const FILE_UUID: &str = "90A53874-ACC1-45EE-A843-81BFFE893F0A";
const DIGEST: &str = "3219a2e16918837c891ac13b27c31f04";

fn catalog() -> PathBuf {
    let p = std::path::absolute(std::env::var("LIGHTROOM_CATALOG_03").unwrap()).unwrap();
    assert!(p.exists(), "{}", p.display());
    p
}

fn previews() -> PathBuf {
    catalog().with_file_name("test_catalog_more_face_tags_gps_edit Previews.lrdata")
}

fn photo(uuid: &str, id_local: i64, original: &str) -> NormalizedPhoto {
    NormalizedPhoto {
        uuid: uuid.into(),
        source_id: "lr".into(),
        kind: MediaKind::Photo,
        title: Some(format!("photo {uuid}")),
        headline: None,
        caption: None,
        copyright: None,
        creator: None,
        captured_at: Some("2007-01-01T16:41:39-08:00".into()),
        offset_from: None,
        edited_at_utc: None,
        camera: None,
        lens: None,
        exposure: Exposure::default(),
        rating: None,
        pick: None,
        favorite: false,
        color_label: None,
        keywords: Vec::new(),
        people: Vec::new(),
        albums: Vec::new(),
        place: Place::default(),
        geo: None,
        h3: Vec::new(),
        width: None,
        height: None,
        duration_seconds: None,
        file_name: original.rsplit('/').next().unwrap().into(),
        folder: None,
        original: Original {
            absolute: Some(format!("/nowhere/{original}")),
            relative_to_catalog: Some(format!("../../test_photos/{original}")),
            shown: None,
        },
        pictures: Pictures::Lightroom {
            catalog: Some(catalog().display().to_string()),
            image_id_local: id_local,
            file_uuid: FILE_UUID.into(),
        },
    }
}

/// The grid index, as its step makes it, holding the photos and the
/// order of their rows.
async fn index(root: &Path, photos: &[NormalizedPhoto]) {
    let db = datalib_runtime::layout::grid_index_db(root);
    let pool = datalib_etl_render::grid_index::open_index(&db)
        .await
        .unwrap();
    for (i, p) in photos.iter().enumerate() {
        test_sql!("INSERT INTO source_photos VALUES (?, ?, ?, ?)")
            .query()
            .bind(&p.uuid)
            .bind(&p.uuid)
            .bind(&p.source_id)
            .bind(serde_json::to_string(p).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        test_sql!(
            "INSERT INTO datalib_nodes (uuid, provider, kind, source_label, \
     sort_key, preview, body_hash_blake3, is_document, touched_at_utc) \
     VALUES (?1, 'lightroom', 'Photo', 'Lightroom', ?1, '', '', 0, ?2)"
        )
        .query()
        .bind(&p.uuid)
        .bind(format!("2007-01-0{}T00:00:00+00:00", i + 1))
        .execute(&pool)
        .await
        .unwrap();
    }
    datalib_etl_render::grid_index::close_index(pool)
        .await
        .unwrap();
}

/// Where the applet listens: a directory of its own under `/tmp`, as the
/// gateway places it, since a socket's path is limited to about 100 bytes.
struct Socket(tempfile::TempDir);

impl Socket {
    fn path(&self) -> PathBuf {
        self.0.path().join("s")
    }
}

fn start(root: &Path) -> (Child, Socket) {
    let bin = std::fs::canonicalize(std::env::var("APPLET_BIN").unwrap()).unwrap();
    let secret_file = root.join("system/applet-secret");
    datalib_env::secret_file::write(&secret_file, SECRET).unwrap();
    let socket = Socket(
        tempfile::Builder::new()
            .prefix("datalib-")
            .tempdir_in("/tmp")
            .unwrap(),
    );
    let mut child = Command::new(bin)
        .arg("photos")
        .arg("--socket")
        .arg(socket.path())
        .env(datalib_env::DATALIB_APPLET_SECRET_FILE, &secret_file)
        .env("DATALIB_DAG_DATA_ROOT", root)
        .env("DATALIB_PARENT_PIPE", "0")
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the applet");
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line == "DATALIB_APPLET_READY" {
                let _ = tx.send(());
            }
        }
    });
    rx.recv_timeout(Duration::from_secs(30))
        .expect("the applet never said it was ready");
    (child, socket)
}

struct Answer {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

fn get(socket: &Socket, path: &str, extra: &str) -> Answer {
    let mut conn = UnixStream::connect(socket.path()).unwrap();
    write!(
        conn,
        "GET {path} HTTP/1.1\r\nHost: applet\r\n{}: {SECRET}\r\n\
         {extra}Connection: close\r\n\r\n",
        datalib_env::APPLET_SECRET_HEADER
    )
    .unwrap();
    let mut raw = Vec::new();
    conn.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(raw[..split].to_vec()).unwrap();
    Answer {
        status: head[9..12].parse().unwrap(),
        head,
        body: raw[split + 4..].to_vec(),
    }
}

fn preview_file(long_edge: u32) -> Vec<u8> {
    let dir = previews().join("9").join("90A5");
    std::fs::read(dir.join(format!("{FILE_UUID}-{DIGEST}_{long_edge}"))).unwrap()
}

/// A thumbnail and a full-size picture come from the render Lightroom's
/// `previews.db` names current, never an older one beside it; a photo
/// with no preview falls back to its original, found beside the catalog,
/// and says so; one with neither is a 404 that says why.
#[tokio::test(flavor = "multi_thread")]
async fn pictures_come_from_the_current_preview_else_the_original() {
    assert!(previews().join("previews.db").exists());
    let root = tempfile::tempdir().unwrap();
    index(
        root.path(),
        &[
            photo("gg", 86, "GoldenGateBridge-001.jpg"),
            photo("no-preview", 9999, "Hermann_Hesse_2.jpg"),
            photo("nothing", 9998, "not-there.jpg"),
        ],
    )
    .await;
    let (mut child, socket) = start(root.path());

    let thumb = get(&socket, "/photo/gg/image?size=thumb", "");
    assert_eq!(
        thumb.status,
        200,
        "{}",
        String::from_utf8_lossy(&thumb.body)
    );
    assert_eq!(thumb.header("x-datalib-image-from"), Some("preview"));
    assert_eq!(thumb.header("content-type"), Some("image/jpeg"));
    assert_eq!(thumb.body, preview_file(320));

    let full = get(&socket, "/photo/gg/image?size=full", "");
    assert_eq!(full.body, preview_file(3024));
    let etag = full.header("etag").unwrap().to_string();
    let again = get(
        &socket,
        "/photo/gg/image?size=full",
        &format!("If-None-Match: {etag}\r\n"),
    );
    assert_eq!(again.status, 304);

    let fallback = get(&socket, "/photo/no-preview/image?size=full", "");
    assert_eq!(fallback.status, 200);
    assert_eq!(fallback.header("x-datalib-image-from"), Some("original"));
    let original = catalog()
        .parent()
        .unwrap()
        .join("../../test_photos/Hermann_Hesse_2.jpg");
    assert_eq!(fallback.body, std::fs::read(&original).unwrap());

    let range = get(
        &socket,
        "/photo/no-preview/original",
        "Range: bytes=0-9\r\n",
    );
    assert_eq!(range.status, 206);
    assert_eq!(range.body.len(), 10);
    assert!(range
        .header("content-range")
        .unwrap()
        .starts_with("bytes 0-9/"));

    let missing = get(&socket, "/photo/nothing/image?size=thumb", "");
    assert_eq!(missing.status, 404);
    let why = if cfg!(target_os = "macos") {
        "Lightroom has drawn no preview of it, and its original is not on this computer"
    } else {
        "Lightroom has drawn no preview of it"
    };
    assert_eq!(missing.json()["error"].as_str(), Some(why));

    let details = get(&socket, "/photo/gg", "").json();
    assert_eq!(details["full_from"], "preview");
    assert_eq!(details["photo"]["uuid"], "gg");
    assert_eq!(
        details["previews"]["long_edges"],
        serde_json::json!([320, 756, 1512, 3024])
    );

    let listed = get(&socket, "/photos", "").json();
    let order: Vec<&str> = listed["photos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["uuid"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["nothing", "no-preview", "gg"], "newest first");
    drop(child.stdin.take());
    let _ = child.wait();
}

/// The width and height a JPEG's frame header says.
#[cfg(target_os = "macos")]
fn jpeg_size(jpeg: &[u8]) -> (u32, u32) {
    assert!(jpeg.starts_with(&[0xFF, 0xD8]), "a JPEG");
    let mut at = 2;
    loop {
        let marker = jpeg[at + 1];
        let len = u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]) as usize;
        if (0xC0..=0xC2).contains(&marker) {
            let h = u16::from_be_bytes([jpeg[at + 5], jpeg[at + 6]]);
            let w = u16::from_be_bytes([jpeg[at + 7], jpeg[at + 8]]);
            return (w.into(), h.into());
        }
        at += 2 + len;
    }
}

/// A photo Lightroom drew no preview of is drawn from its original,
/// cropped and turned as Lightroom shows it: Hesse's portrait, 2530x3024,
/// its right half kept (1265x3024) and turned a quarter (EXIF 6), is
/// 3024x1265, and a full view is no longer than 2560.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn an_original_is_drawn_cropped_and_turned_as_lightroom_shows_it() {
    let root = tempfile::tempdir().unwrap();
    let mut cropped = photo("cropped", 9997, "Hermann_Hesse_2.jpg");
    cropped.original.shown = Some(datalib_photo_schema::Shown {
        turn: 6,
        crop: Some(datalib_photo_schema::Crop {
            left: 0.5,
            top: 0.0,
            right: 1.0,
            bottom: 1.0,
            angle_degrees: 0.0,
        }),
    });
    index(root.path(), &[cropped]).await;
    let (mut child, socket) = start(root.path());

    let full = get(&socket, "/photo/cropped/image?size=full", "");
    assert_eq!(full.status, 200, "{}", String::from_utf8_lossy(&full.body));
    assert_eq!(full.header("x-datalib-image-from"), Some("original"));
    assert_eq!(full.header("content-type"), Some("image/jpeg"));
    assert_eq!(jpeg_size(&full.body), (2560, 1071));
    let etag = full.header("etag").unwrap().to_string();
    let again = get(
        &socket,
        "/photo/cropped/image?size=full",
        &format!("If-None-Match: {etag}\r\n"),
    );
    assert_eq!(again.status, 304, "not drawn again");

    let thumb = get(&socket, "/photo/cropped/image?size=thumb", "");
    assert_eq!(jpeg_size(&thumb.body), (320, 134));

    let details = get(&socket, "/photo/cropped", "").json();
    assert_eq!(details["full_from"], "original_as_shown");
    assert_eq!(details["previews"], serde_json::Value::Null);

    assert_eq!(get(&socket, "/photo/unknown", "").status, 404);
    drop(child.stdin.take());
    let _ = child.wait();
}
