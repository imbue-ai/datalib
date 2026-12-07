use std::sync::{Arc, Mutex};

use datalib_photo_schema::{Exposure, MediaKind, NormalizedPhoto, Original, Place};
use datalib_sql::test_sql;
use sqlx::sqlite::SqlitePoolOptions;

use super::*;

const GROUP: &str = "lr";

/// A stand-in for the embedder: each picture's vector is its length and
/// turn, and a WebP is not decoded. Says what it was handed.
#[derive(Clone, Default)]
struct Fake {
    calls: Arc<Mutex<Vec<Handed>>>,
}

/// A picture's bytes and turn, as the embedder was handed them.
type Handed = (Vec<u8>, u16);

impl EmbedImage for Fake {
    fn embed_image(&mut self, bytes: &[u8], orientation: u16) -> Result<Image> {
        self.calls
            .lock()
            .unwrap()
            .push((bytes.to_vec(), orientation));
        if bytes.starts_with(b"RIFF") {
            return Ok(Image::NotDecoded {
                why: "a WebP".into(),
            });
        }
        Ok(Image::Embedded {
            vector: vec![bytes.len() as f32, f32::from(orientation), 1.0],
            tokens: 285,
        })
    }
}

impl Fake {
    fn taken(&self) -> Vec<Handed> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

fn file_uuid(n: u8) -> String {
    format!("{n:08X}-0000-4000-8000-000000000000")
}

fn digest(n: u8, edit: u8) -> String {
    format!("{n:02x}{edit:02x}{}", "0".repeat(28))
}

/// A catalog's previews as Lightroom lays them out: `previews.db`'s two
/// tables, and a loose JPEG per size, named for the file, the render and
/// its long edge. Lightroom's format is read from a real catalog in
/// `datalib_lightroom_previews`'s `catalog_03` test; this is the least of
/// it the step reads.
struct Catalog {
    lrcat: PathBuf,
    pool: sqlx::SqlitePool,
}

impl Catalog {
    async fn new(dir: &Path) -> Catalog {
        let lrcat = dir.join("Ship Log.lrcat");
        let previews = dir.join("Ship Log Previews.lrdata");
        std::fs::create_dir_all(&previews).unwrap();
        let opts = datalib_sqlite_open::file(&previews.join("previews.db")).create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .unwrap();
        for ddl in [
            "CREATE TABLE ImageCacheEntry (imageId, uuid, digest, orientation)",
            "CREATE TABLE PyramidLevel (uuid, digest, level, longDimension)",
        ] {
            datalib_sql::Sql::dynamic(datalib_sql::test_sql_id!(), ddl)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        Catalog { lrcat, pool }
    }

    /// Image `n`'s current render `edit`, at 320 and 1,512 pixels, each
    /// size's bytes `content` and its edge.
    async fn render(&self, n: u8, edit: u8, orientation: &str, content: &[u8]) {
        let (uuid, digest) = (file_uuid(n), digest(n, edit));
        test_sql!("DELETE FROM ImageCacheEntry WHERE imageId = ?")
            .query()
            .bind(f64::from(n))
            .execute(&self.pool)
            .await
            .unwrap();
        test_sql!("INSERT INTO ImageCacheEntry VALUES (?, ?, ?, ?)")
            .query()
            .bind(f64::from(n))
            .bind(&uuid)
            .bind(&digest)
            .bind(orientation)
            .execute(&self.pool)
            .await
            .unwrap();
        let dir = self
            .lrcat
            .with_file_name("Ship Log Previews.lrdata")
            .join(&uuid[..1])
            .join(&uuid[..4]);
        std::fs::create_dir_all(&dir).unwrap();
        for (level, edge) in [(1, 320), (2, 1512)] {
            test_sql!("INSERT INTO PyramidLevel VALUES (?, ?, ?, ?)")
                .query()
                .bind(&uuid)
                .bind(&digest)
                .bind(f64::from(level))
                .bind(f64::from(edge))
                .execute(&self.pool)
                .await
                .unwrap();
            let mut bytes = content.to_vec();
            bytes.extend(format!("@{edge}").as_bytes());
            std::fs::write(dir.join(format!("{uuid}-{digest}_{edge}")), bytes).unwrap();
        }
    }
}

fn photo(n: u8, catalog: &Path) -> NormalizedPhoto {
    NormalizedPhoto {
        uuid: format!("photo-{n}"),
        source_id: GROUP.into(),
        kind: MediaKind::Photo,
        title: None,
        headline: None,
        caption: None,
        copyright: None,
        creator: None,
        captured_at: None,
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
        file_name: format!("{n}.jpg"),
        folder: None,
        original: Original {
            absolute: None,
            relative_to_catalog: None,
        },
        pictures: Pictures::Lightroom {
            catalog: Some(catalog.display().to_string()),
            image_id_local: i64::from(n),
            file_uuid: file_uuid(n),
        },
    }
}

/// The grid index holding `photos`, each its own document.
async fn index(root: &Path, photos: &[NormalizedPhoto]) {
    let pool = datalib_etl_render::grid_index::open_index(&layout::grid_index_db(root))
        .await
        .unwrap();
    test_sql!("DELETE FROM source_photos")
        .query()
        .execute(&pool)
        .await
        .unwrap();
    for p in photos {
        test_sql!("INSERT INTO source_photos VALUES (?, ?, ?, ?)")
            .query()
            .bind(format!("doc-of-{}", p.uuid))
            .bind(&p.uuid)
            .bind(&p.source_id)
            .bind(serde_json::to_string(p).unwrap())
            .execute(&pool)
            .await
            .unwrap();
    }
    datalib_etl_render::grid_index::close_index(pool)
        .await
        .unwrap();
}

async fn run(root: &Path, fake: &Fake) -> Done {
    let fake = fake.clone();
    embed_images_with(
        root,
        GROUP,
        move || Ok(fake),
        &Progress::noop(),
        &StopFlag::new(),
    )
    .await
    .unwrap()
}

async fn filed(root: &Path) -> HashMap<PictureKey, FiledImage> {
    let cache = InferenceCache::open(&layout::inference_cache_db(root))
        .await
        .unwrap();
    let filed = cache
        .images(&datalib_search_index::image_key(), GROUP)
        .await
        .unwrap();
    cache.close().await;
    filed
}

/// One run reads each photo's preview at the size the model reads, turned
/// as Lightroom shows it; files a photo with no preview, and one the model
/// cannot decode, with why; embeds the same picture under two photos once;
/// and leaves a catalog whose previews are not here alone. The next run
/// reads nothing that has not changed, an edit is read again, and a photo
/// the source no longer has loses its filing.
#[tokio::test]
async fn each_photo_is_embedded_once_per_render() {
    let root = tempfile::tempdir().unwrap();
    let here = tempfile::tempdir().unwrap();
    let catalog = Catalog::new(here.path()).await;
    catalog.render(1, 0, "AB", b"\xFF\xD8\xFF upright").await;
    catalog
        .render(2, 0, "BC", b"\xFF\xD8\xFF on its side")
        .await;
    catalog.render(4, 0, "AB", b"RIFF....WEBP").await;
    catalog.render(6, 0, "AB", b"\xFF\xD8\xFF upright").await;
    let gone = here.path().join("on a drive not plugged in.lrcat");
    let mut photos: Vec<NormalizedPhoto> = [1, 2, 3, 4, 6].map(|n| photo(n, &catalog.lrcat)).into();
    photos.push(photo(5, &gone));
    index(root.path(), &photos).await;
    let fake = Fake::default();

    let done = run(root.path(), &fake).await;
    let calls = fake.taken();
    let handed: Vec<(String, u16)> = calls
        .iter()
        .map(|(b, o)| (String::from_utf8_lossy(b).into_owned(), *o))
        .collect();
    assert_eq!(
        handed,
        [
            ("\u{FFFD}\u{FFFD}\u{FFFD} upright@1512".to_string(), 1),
            ("\u{FFFD}\u{FFFD}\u{FFFD} on its side@1512".to_string(), 6),
            ("RIFF....WEBP@1512".to_string(), 1),
        ]
    );
    assert_eq!(
        (
            done.pictures,
            done.embedded,
            done.already_held,
            done.not_embedded
        ),
        (6, 2, 1, 2)
    );
    assert_eq!(done.unreachable, [gone.display().to_string()]);
    let held = filed(root.path()).await;
    assert_eq!(held.len(), 5, "nothing filed for the unreachable catalog");
    assert_eq!(
        held[&own("photo-1")].embedded,
        held[&own("photo-6")].embedded
    );
    assert!(held[&own("photo-2")].embedded.is_ok());
    assert_eq!(held[&own("photo-3")].render, NO_PICTURE);
    assert_eq!(held[&own("photo-4")].embedded, Err("a WebP".into()));

    let reported = problems(&held, &done.unreachable);
    let reasons: Vec<(String, Reason)> = reported
        .iter()
        .map(|p| (p.scope_key.clone(), p.reason))
        .collect();
    assert_eq!(
        reasons,
        [
            ("doc-of-photo-3".to_string(), Reason::NoPicture),
            ("doc-of-photo-4".to_string(), Reason::NotDecoded),
            (
                format!("listing:previews of {}", gone.display()),
                Reason::NoPicture
            ),
        ]
    );

    let again = run(root.path(), &fake).await;
    assert!(fake.taken().is_empty(), "nothing changed, nothing read");
    assert_eq!((again.embedded, again.not_embedded), (0, 0));

    catalog.render(2, 1, "BC", b"\xFF\xD8\xFF edited").await;
    index(
        root.path(),
        &photos
            .into_iter()
            .filter(|p| p.uuid != "photo-1")
            .collect::<Vec<_>>(),
    )
    .await;
    let edited = run(root.path(), &fake).await;
    let calls = fake.taken();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, 6);
    assert_eq!((edited.embedded, edited.gone), (1, 1));
    assert!(!filed(root.path()).await.contains_key(&own("photo-1")));
}

fn own(node: &str) -> PictureKey {
    (node.to_string(), OWN_PICTURE.to_string())
}

/// A JPEG whose EXIF says to turn it by `orientation`, padded to `len`
/// bytes with a comment.
fn turned_jpeg(orientation: u16, len: usize) -> Vec<u8> {
    let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
    tiff.extend([0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01]);
    tiff.extend(orientation.to_be_bytes());
    tiff.extend([0, 0, 0, 0, 0, 0]);
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend(tiff);
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend(u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
    out.extend(app1);
    let comment = len - out.len() - 6;
    out.extend([0xFF, 0xFE]);
    out.extend(u16::try_from(comment + 2).unwrap().to_be_bytes());
    out.extend(vec![b'.'; comment]);
    out.extend([0xFF, 0xD9]);
    out
}

/// The grid index holding `carried`: (document, row, blake3) rows of the
/// images rows carry, kept by `step`'s blob store.
async fn carry(root: &Path, step: &str, carried: &[(&str, &str, &str)]) {
    let pool = datalib_etl_render::grid_index::open_index(&layout::grid_index_db(root))
        .await
        .unwrap();
    test_sql!("DELETE FROM row_images")
        .query()
        .execute(&pool)
        .await
        .unwrap();
    for (document, row, blake3) in carried {
        test_sql!("INSERT INTO row_images VALUES (?, ?, ?, ?, ?)")
            .query()
            .bind(document)
            .bind(row)
            .bind(blake3)
            .bind(GROUP)
            .bind(step)
            .execute(&pool)
            .await
            .unwrap();
    }
    datalib_etl_render::grid_index::close_index(pool)
        .await
        .unwrap();
}

/// An image a message carries is read from its blob store and handed the
/// model turned as its EXIF says; the same bytes in a second message are
/// embedded once; a blob under the minimum size is neither read by the
/// model nor filed; one the store does not hold is filed with why. A
/// message that no longer carries an image loses its filing.
#[tokio::test]
async fn an_image_a_message_carries_is_read_from_its_blob_store() {
    let root = tempfile::tempdir().unwrap();
    let step = "chat/ingest";
    std::fs::create_dir_all(root.path().join(step)).unwrap();
    let cas = datalib_etl::blob_cas::BlobCas::open(
        &root.path().join(step).join(datalib_blob_store::BLOBS_DB),
    )
    .await
    .unwrap();
    let sideways = turned_jpeg(6, MIN_BLOB_BYTES + 100);
    let upright = turned_jpeg(1, MIN_BLOB_BYTES);
    let icon = turned_jpeg(1, MIN_BLOB_BYTES - 1);
    let mut hashes = Vec::new();
    for bytes in [&sideways, &upright, &icon] {
        hashes.push(cas.put(bytes, Some("image/jpeg")).await.unwrap());
    }
    cas.close().await;
    let [sideways_at, upright_at, icon_at] = [&hashes[0], &hashes[1], &hashes[2]];
    let lost = "f".repeat(64);
    carry(
        root.path(),
        step,
        &[
            ("away", "m1", sideways_at),
            ("away", "m1", upright_at),
            ("bridge", "m2", sideways_at),
            ("bridge", "m3", icon_at),
            ("bridge", "m4", &lost),
        ],
    )
    .await;
    let fake = Fake::default();

    let done = run(root.path(), &fake).await;
    let mut handed: Vec<(usize, u16)> = fake.taken().iter().map(|(b, o)| (b.len(), *o)).collect();
    handed.sort();
    assert_eq!(handed, [(MIN_BLOB_BYTES, 1), (MIN_BLOB_BYTES + 100, 6)]);
    assert_eq!(
        (
            done.pictures,
            done.embedded,
            done.already_held,
            done.too_small,
            done.not_embedded
        ),
        (5, 2, 1, 1, 1)
    );
    let held = filed(root.path()).await;
    let key = |row: &str, blake3: &str| (row.to_string(), blake3.to_string());
    assert_eq!(held.len(), 4, "{:?}", held.keys());
    assert_eq!(
        held[&key("m1", sideways_at)].embedded,
        held[&key("m2", sideways_at)].embedded
    );
    assert_eq!(held[&key("m2", sideways_at)].document_uuid, "bridge");
    assert_eq!(held[&key("m4", &lost)].render, NO_PICTURE);
    let reasons: Vec<(String, Reason)> = problems(&held, &[])
        .iter()
        .map(|p| (p.scope_key.clone(), p.reason))
        .collect();
    assert_eq!(reasons, [("bridge".to_string(), Reason::NoPicture)]);

    let again = run(root.path(), &fake).await;
    assert!(fake.taken().is_empty(), "nothing changed, nothing embedded");
    assert_eq!(again.embedded, 0);

    carry(root.path(), step, &[("away", "m1", sideways_at)]).await;
    let fewer = run(root.path(), &fake).await;
    assert_eq!(fewer.gone, 3);
    let left: Vec<PictureKey> = filed(root.path()).await.into_keys().collect();
    assert_eq!(left, [key("m1", sideways_at)]);
}
