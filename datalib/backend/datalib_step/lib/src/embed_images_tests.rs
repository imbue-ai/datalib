use std::sync::{Arc, Mutex};

use datalib_photo_schema::{Exposure, MediaKind, NormalizedPhoto, Original, Place, Shown};
use datalib_sql::test_sql;
use sqlx::sqlite::SqlitePoolOptions;

use datalib_lightroom_previews::{Level, Render};
use datalib_photo_pictures::OnDisk;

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
            shown: None,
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
    assert_eq!(
        done.unreachable,
        [Unreachable::Catalog(gone.display().to_string())]
    );
    let held = filed(root.path()).await;
    assert_eq!(held.len(), 5, "nothing filed for the unreachable catalog");
    assert_eq!(
        held[&own("photo-1")].embedded,
        held[&own("photo-6")].embedded
    );
    assert!(held[&own("photo-2")].embedded.is_ok());
    assert_eq!(held[&own("photo-3")].render, NO_PICTURE);
    assert_eq!(held[&own("photo-4")].embedded, Err("a WebP".into()));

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
fn turned_jpeg(orientation: u16, side: u16) -> Vec<u8> {
    jpeg(orientation, side, side)
}

/// The header of a JPEG `width` by `height`, turned by `orientation`.
fn jpeg(orientation: u16, width: u16, height: u16) -> Vec<u8> {
    let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
    tiff.extend([0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01]);
    tiff.extend(orientation.to_be_bytes());
    tiff.extend([0, 0, 0, 0, 0, 0]);
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend(tiff);
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend(u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
    out.extend(app1);
    out.extend([0xFF, 0xC0, 0x00, 0x11, 0x08]);
    out.extend(height.to_be_bytes());
    out.extend(width.to_be_bytes());
    out.extend([3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    out.extend([0xFF, 0xD9]);
    out
}

/// The grid index holding `carried`: (document, row, blake3) rows of the
/// images rows carry, kept by `step`'s blob store.
async fn carry(root: &Path, step: &str, carried: &[(&str, &str, &str)]) {
    let rows: Vec<Carried> = carried.iter().map(|&(d, r, b)| (d, r, b, None)).collect();
    carry_parts(root, step, &rows).await;
}

/// A row of `row_images`: document, row, blake3, and the key of the
/// message the image is a part of, if it is one.
type Carried<'a> = (&'a str, &'a str, &'a str, Option<(&'a str, &'a str)>);

async fn carry_parts(root: &Path, step: &str, carried: &[Carried<'_>]) {
    let pool = datalib_etl_render::grid_index::open_index(&layout::grid_index_db(root))
        .await
        .unwrap();
    test_sql!("DELETE FROM row_images")
        .query()
        .execute(&pool)
        .await
        .unwrap();
    for (document, row, blake3, part_of) in carried {
        test_sql!("INSERT INTO row_images VALUES (?, ?, ?, ?, ?, ?, ?)")
            .query()
            .bind(document)
            .bind(row)
            .bind(blake3)
            .bind(GROUP)
            .bind(step)
            .bind(part_of.map(|(edge, _)| edge))
            .bind(part_of.map(|(_, message)| message))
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
    let sideways = turned_jpeg(6, 480);
    let upright = turned_jpeg(1, ICON_SIDE as u16 + 1);
    let icon = turned_jpeg(1, ICON_SIDE as u16);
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
    let mut handed = fake.taken();
    handed.sort();
    let mut want = vec![(sideways.clone(), 6), (upright.clone(), 1)];
    want.sort();
    assert_eq!(handed, want);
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

    let again = run(root.path(), &fake).await;
    assert!(fake.taken().is_empty(), "nothing changed, nothing embedded");
    assert_eq!(again.embedded, 0);

    carry(root.path(), step, &[("away", "m1", sideways_at)]).await;
    let fewer = run(root.path(), &fake).await;
    assert_eq!(fewer.gone, 3);
    let left: Vec<PictureKey> = filed(root.path()).await.into_keys().collect();
    assert_eq!(left, [key("m1", sideways_at)]);
}

/// `bytes` in base64, as a MIME part carries a binary one.
fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ABC[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// An email with `image` as an attached JPEG.
fn email_with(image: &[u8]) -> Vec<u8> {
    format!(
        "From: Riker <riker@enterprise.test>\r\n\
         Subject: Away team\r\n\
         Content-Type: multipart/mixed; boundary=\"B\"\r\n\
         \r\n\
         --B\r\n\
         Content-Type: text/plain\r\n\
         \r\n\
         From the surface.\r\n\
         --B\r\n\
         Content-Type: image/jpeg; name=\"surface.jpg\"\r\n\
         Content-Disposition: attachment; filename=\"surface.jpg\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         \r\n\
         {}\r\n\
         --B--\r\n",
        base64(image)
    )
    .into_bytes()
}

/// An image an email carries is read out of the stored message, by the
/// message's key, and handed the model turned as its EXIF says; a part
/// of a message the store does not hold is filed with why.
#[tokio::test]
async fn an_image_an_email_carries_is_read_from_its_message() {
    let root = tempfile::tempdir().unwrap();
    let step = "mail/ingest";
    std::fs::create_dir_all(root.path().join(step)).unwrap();
    let cas = datalib_etl::blob_cas::BlobCas::open(
        &root.path().join(step).join(datalib_blob_store::BLOBS_DB),
    )
    .await
    .unwrap();
    let jpeg = turned_jpeg(6, 480);
    let eml = cas
        .put(&email_with(&jpeg), Some("message/rfc822"))
        .await
        .unwrap();
    test_sql!("INSERT INTO refs (edge, ref, blake3) VALUES ('email_blobs', 'M1', ?)")
        .query()
        .bind(&eml)
        .execute(cas.pool())
        .await
        .unwrap();
    cas.close().await;
    let part = blake3::hash(&jpeg).to_hex().to_string();
    carry_parts(
        root.path(),
        step,
        &[
            ("thread", "e1", &part, Some(("email_blobs", "M1"))),
            ("thread", "e2", &part, Some(("email_blobs", "M2"))),
        ],
    )
    .await;
    let fake = Fake::default();

    let done = run(root.path(), &fake).await;
    assert_eq!(fake.taken(), [(jpeg, 6)]);
    assert_eq!((done.embedded, done.not_embedded), (1, 1));
    let held = filed(root.path()).await;
    let key = |row: &str| (row.to_string(), part.clone());
    assert!(held[&key("e1")].embedded.is_ok());
    assert_eq!(
        held[&key("e2")].embedded,
        Err(format!(
            "{step}'s blob store holds no message email_blobs/M2"
        ))
    );
}

/// A JMAP download stored Fastmail's `.eml`s typed `text/plain`, so no
/// picture in one was read, and each was filed saying so. Once the raw
/// store's ladder types the message as one (`BlobCas::retype`), the next
/// run reads the picture: an unread one is filed as `NO_PICTURE`, and
/// looked for again.
#[tokio::test]
async fn an_image_in_a_message_stored_as_text_is_read_once_it_is_typed_as_one() {
    let root = tempfile::tempdir().unwrap();
    let step = "mail/ingest";
    std::fs::create_dir_all(root.path().join(step)).unwrap();
    let cas_path = root.path().join(step).join(datalib_blob_store::BLOBS_DB);
    let cas = datalib_etl::blob_cas::BlobCas::open(&cas_path)
        .await
        .unwrap();
    let jpeg = turned_jpeg(6, 480);
    let eml = cas
        .put(&email_with(&jpeg), Some("text/plain; charset=utf-8"))
        .await
        .unwrap();
    test_sql!("INSERT INTO refs (edge, ref, blake3) VALUES ('email_blobs', 'M1', ?)")
        .query()
        .bind(&eml)
        .execute(cas.pool())
        .await
        .unwrap();
    cas.close().await;
    let part = blake3::hash(&jpeg).to_hex().to_string();
    carry_parts(
        root.path(),
        step,
        &[("thread", "e1", &part, Some(("email_blobs", "M1")))],
    )
    .await;
    let fake = Fake::default();
    let key = ("e1".to_string(), part.clone());

    let done = run(root.path(), &fake).await;
    assert!(fake.taken().is_empty());
    assert_eq!((done.embedded, done.not_embedded), (0, 1));
    let held = filed(root.path()).await;
    assert_eq!(held[&key].render, NO_PICTURE);
    assert_eq!(
        held[&key].embedded,
        Err(format!(
            "{step}'s blob store holds email_blobs/M1 as text/plain; charset=utf-8, \
             not message/rfc822, so no part of it is read"
        ))
    );

    let cas = datalib_etl::blob_cas::BlobCas::open(&cas_path)
        .await
        .unwrap();
    assert_eq!(cas.retype(&[eml], "message/rfc822").await.unwrap(), 1);
    cas.close().await;
    let again = run(root.path(), &fake).await;
    assert_eq!(fake.taken(), [(jpeg, 6)]);
    assert_eq!((again.embedded, again.not_embedded), (1, 0));
    assert!(filed(root.path()).await[&key].embedded.is_ok());
}

// The decisions, each over values.

fn carried(node: &str, blake3: &str) -> Listed {
    Listed {
        node_uuid: node.into(),
        picture: blake3.into(),
        document_uuid: format!("doc-of-{node}"),
        at: Where::Blob(Kept {
            step: "chat/ingest".into(),
            blake3: blake3.into(),
            part_of: None,
        }),
    }
}

fn photo_at(node: &str, original: Original, pictures: Pictures) -> Listed {
    Listed {
        node_uuid: node.into(),
        picture: OWN_PICTURE.into(),
        document_uuid: format!("doc-of-{node}"),
        at: Where::Photo(Box::new(Photographed {
            kind: MediaKind::Photo,
            original,
            pictures,
        })),
    }
}

fn lightroom_pictures(catalog: Option<&str>, image: i64) -> Pictures {
    Pictures::Lightroom {
        catalog: catalog.map(str::to_string),
        image_id_local: image,
        file_uuid: file_uuid(1),
    }
}

fn lightroom(node: &str, catalog: Option<&str>, image: i64) -> Listed {
    photo_at(
        node,
        Original::default(),
        lightroom_pictures(catalog, image),
    )
}

fn render_of(edges: &[i64], orientation: Option<&str>) -> Render {
    Render {
        dir: PathBuf::from("/Ship Log Previews.lrdata"),
        uuid: file_uuid(1),
        digest: digest(1, 0),
        levels: edges
            .iter()
            .enumerate()
            .map(|(i, e)| Level {
                level: i as i64 + 1,
                long_edge: *e,
            })
            .collect(),
        orientation: orientation.map(str::to_string),
    }
}

fn apple(node: &str, library: Option<&str>, uuid: &str) -> Listed {
    photo_at(
        node,
        Original::default(),
        Pictures::ApplePhotos {
            library: library.map(str::to_string),
            directory: "1".into(),
            uuid: uuid.into(),
        },
    )
}

/// A picture as `picture_of` says it is: its words, or why there is none.
fn said(picture: Option<Picture>) -> Option<Result<String, String>> {
    picture.map(|p| match p {
        Picture::Missing(why) => Err(why),
        p => Ok(p.words()),
    })
}

/// Guards the size read (the smallest preview the model loses nothing
/// to), Lightroom's turn, what says a picture Photos drew changed, the
/// original drawn where Lightroom drew no preview, and each reason a photo
/// has no picture.
#[test]
fn a_listed_picture_is_what_its_reader_finds_now() {
    let shown = PathBuf::from("/P/Tng.photoslibrary/resources/derivatives/1/A1_1_105_c.jpeg");
    let drawn = HashMap::from([(
        "/P/Tng.photoslibrary".to_string(),
        HashMap::from([(
            "A1".to_string(),
            vec![Drawn::ApplePhotos {
                file: OnDisk {
                    path: shown,
                    len: 5000,
                    modified_ns: 7,
                },
                as_shown: true,
            }],
        )]),
    )]);
    let renders = HashMap::from([(
        "/Ship Log.lrcat".to_string(),
        HashMap::from([
            (1, render_of(&[320, 1512, 2048], Some("BC"))),
            (2, render_of(&[320], None)),
            (3, render_of(&[], None)),
            (4, render_of(&[1512], Some("ZZ"))),
        ]),
    )]);
    let found = Found {
        renders,
        drawn,
        originals: HashMap::from([(
            vec![PathBuf::from("/O/IMG_5.jpg")],
            Some(OnDisk {
                path: PathBuf::from("/O/IMG_5.jpg"),
                len: 10,
                modified_ns: 7,
            }),
        )]),
        unreachable: Vec::new(),
    };
    let turned = Original {
        absolute: Some("/O/IMG_5.jpg".into()),
        relative_to_catalog: None,
        shown: Some(Shown {
            turn: 6,
            crop: None,
        }),
    };
    let here = Some("/Ship Log.lrcat");
    let library = Some("/P/Tng.photoslibrary");
    let words = |edge: i64, turn: u16| {
        Ok(format!(
            "lightroom:{}-{}-{edge}-{turn}",
            file_uuid(1),
            digest(1, 0)
        ))
    };
    let cases: [(Listed, Option<Result<String, String>>); 13] = [
        (
            photo_at("n", turned, lightroom_pictures(here, 5)),
            Some(if datalib_image_decode::DRAWS_ORIGINALS {
                Ok("original:IMG_5.jpg-10-7-turn6-1".into())
            } else {
                Err("Lightroom has drawn no preview of it".into())
            }),
        ),
        (lightroom("a", here, 1), Some(words(1512, 6))),
        (lightroom("b", here, 2), Some(words(320, 1))),
        (
            lightroom("c", here, 3),
            Some(Err("Lightroom's preview of it lists no size".into())),
        ),
        (
            lightroom("d", here, 4),
            Some(Err(
                "Lightroom turns it by \"ZZ\", a code this does not know".into(),
            )),
        ),
        (
            lightroom("e", here, 5),
            Some(Err("Lightroom has drawn no preview of it".into())),
        ),
        (
            lightroom("f", None, 1),
            Some(Err("the photo's record names no Lightroom catalog".into())),
        ),
        (lightroom("g", Some("/not plugged in.lrcat"), 1), None),
        (carried("m", "ab"), Some(Ok("blob:ab".into()))),
        (
            apple("h", library, "A1"),
            Some(Ok("apple_photos:A1_1_105_c.jpeg-5000-7".into())),
        ),
        (
            apple("i", library, "A2"),
            Some(Err(
                "Photos has drawn no picture of it in /P/Tng.photoslibrary/resources/derivatives"
                    .into(),
            )),
        ),
        (
            apple("j", None, "A1"),
            Some(Err(
                "the render step was not told where the Photos library is (`library_path`)".into(),
            )),
        ),
        (
            apple("k", Some("/not plugged in.photoslibrary"), "A1"),
            None,
        ),
    ];
    for (item, want) in cases {
        assert_eq!(said(picture_of(&item, &found)), want, "{}", item.node_uuid);
    }
}

fn filed_under(item: &Listed, render: &str) -> (PictureKey, FiledImage) {
    (item.key(), filing(item, render.into(), Ok("vector".into())))
}

/// Guards the one rule that keeps a run from reading every picture again:
/// a picture filed under the words it has now is not read, and one the
/// model could not decode, only under this build's decoders.
#[test]
fn a_run_reads_only_what_changed_and_drops_what_went() {
    let same = carried("m1", "aa");
    let lost_before = carried("m2", "bb");
    let new = carried("m3", "cc");
    let no_catalog = lightroom("p1", None, 1);
    let no_catalog_filed = lightroom("p2", None, 2);
    let unplugged = lightroom("p3", Some("/not plugged in.lrcat"), 1);
    let not_decoded_here = carried("m4", "dd");
    let not_decoded_before = carried("m5", "ee");
    let listed = vec![
        same.clone(),
        lost_before.clone(),
        new.clone(),
        no_catalog.clone(),
        no_catalog_filed.clone(),
        unplugged.clone(),
        not_decoded_here.clone(),
        not_decoded_before.clone(),
    ];
    let went = carried("m9", "ff");
    let not_decoded = |item: &Listed, render: String| {
        (item.key(), filing(item, render, Err("not decoded".into())))
    };
    let filed: HashMap<PictureKey, FiledImage> = [
        filed_under(&same, "blob:aa"),
        filed_under(&lost_before, NO_PICTURE),
        filed_under(&no_catalog_filed, NO_PICTURE),
        filed_under(&unplugged, "lightroom:old"),
        filed_under(&went, "blob:ff"),
        not_decoded(&not_decoded_here, format!("blob:dd decoders:{DECODES}")),
        not_decoded(&not_decoded_before, "blob:ee decoders:jpeg".into()),
    ]
    .into();

    let plan = plan(&listed, &filed, &Found::default());
    assert_eq!(plan.gone, [went.key()]);
    let unreadable: Vec<(PictureKey, String)> = plan
        .unreadable
        .iter()
        .map(|f| (f.key(), f.render.clone()))
        .collect();
    assert_eq!(unreadable, [(no_catalog.key(), NO_PICTURE.to_string())]);
    let owed: Vec<PictureKey> = plan.owed.iter().map(|(i, _)| i.key()).collect();
    assert_eq!(
        owed,
        [lost_before.key(), new.key(), not_decoded_before.key()],
        "a picture a build that decoded less could not take is read again"
    );
}

/// Guards the size floor and the EXIF turn: a blob's bytes are handed
/// the model turned as they say, and the same bytes turned another way
/// are another picture.
#[test]
fn a_blob_is_read_by_its_size_and_turn() {
    let row = Kept {
        step: "chat/ingest".into(),
        blake3: "ab".into(),
        part_of: None,
    };
    let read = |bytes: Vec<u8>| blob_read("blob:ab".into(), &row, InStore::Bytes(bytes));
    assert_eq!(
        blob_read("blob:ab".into(), &row, InStore::Nothing),
        Read::Unread {
            why: "chat/ingest's blob store holds no bytes under ab".into(),
            render: NO_PICTURE.into(),
        }
    );
    let part = Kept {
        part_of: Some(PartOf {
            edge: "email_blobs".into(),
            message: "M1".into(),
        }),
        ..row.clone()
    };
    let why = |found| match blob_read("blob:ab".into(), &part, found) {
        Read::Unread { why, render } if render == NO_PICTURE => why,
        other => panic!("{other:?} is not filed as no picture"),
    };
    assert_eq!(
        why(InStore::Nothing),
        "chat/ingest's blob store holds no message email_blobs/M1"
    );
    assert_eq!(
        why(InStore::NoPart(datalib_blob_store::NoPart::NoSuchPart)),
        "chat/ingest's message email_blobs/M1 has no part ab"
    );
    assert_eq!(
        why(InStore::NoPart(datalib_blob_store::NoPart::NotAMessage {
            content_type: Some("text/plain; charset=utf-8".into())
        })),
        "chat/ingest's blob store holds email_blobs/M1 as text/plain; charset=utf-8, \
         not message/rfc822, so no part of it is read"
    );
    assert_eq!(read(turned_jpeg(1, ICON_SIDE as u16)), Read::TooSmall);
    for not_an_icon in [
        jpeg(1, ICON_SIDE as u16 + 1, 1),
        jpeg(1, 1, ICON_SIDE as u16 + 1),
        b"no header says its size".to_vec(),
    ] {
        assert!(matches!(read(not_an_icon), Read::Bytes(_)));
    }
    let at_floor = turned_jpeg(1, ICON_SIDE as u16 + 1);
    let Read::Bytes(upright) = read(at_floor.clone()) else {
        panic!("a blob at the floor is read");
    };
    assert_eq!(
        (upright.render.as_str(), upright.orientation, upright.bytes),
        ("blob:ab", 1, at_floor)
    );
    let Read::Bytes(sideways) = read(turned_jpeg(6, ICON_SIDE as u16 + 1)) else {
        panic!("a turned blob is read");
    };
    assert_eq!(sideways.orientation, 6);
    assert_ne!(
        picture_hash(&sideways.bytes, 6),
        picture_hash(&sideways.bytes, 1)
    );
    assert_eq!(sideways.hash, picture_hash(&sideways.bytes, 6));
}

/// A preview Lightroom names that is not on disk is filed under its
/// render, so it is not looked for again until Lightroom draws another.
#[test]
fn a_preview_not_on_disk_is_filed_under_its_render() {
    let preview = Drawn::Lightroom {
        render: render_of(&[1512], Some("BC")),
        level: Level {
            level: 1,
            long_edge: 1512,
        },
    };
    assert_eq!(
        drawn_read("lightroom:x".into(), &preview, Ok(None)),
        Read::Unread {
            why: "the preview Lightroom names, 1512 px across, is not on disk".into(),
            render: "lightroom:x".into(),
        }
    );
}

/// A picture is turned as Lightroom says, else as its EXIF says; one that
/// cannot be read is filed as no picture, so the next run reads it again.
#[test]
fn a_drawn_picture_is_read_turned_or_looked_for_again() {
    let jpeg = turned_jpeg(6, 600);
    let photos = Drawn::ApplePhotos {
        file: OnDisk {
            path: PathBuf::from("/P/1/A1_1_105_c.jpeg"),
            len: 1,
            modified_ns: 1,
        },
        as_shown: true,
    };
    assert_eq!(
        drawn_read("apple_photos:x".into(), &photos, Ok(Some(jpeg.clone()))),
        Read::Bytes(Bytes::new("apple_photos:x".into(), jpeg.clone(), 6))
    );
    let preview = Drawn::Lightroom {
        render: render_of(&[1512], Some("DA")),
        level: Level {
            level: 1,
            long_edge: 1512,
        },
    };
    assert_eq!(
        drawn_read("lightroom:x".into(), &preview, Ok(Some(jpeg.clone()))),
        Read::Bytes(Bytes::new("lightroom:x".into(), jpeg, 8)),
        "Lightroom's turn, not the bytes' own"
    );
    let unreadable = Err(anyhow::anyhow!("read /P/1/A1_1_105_c.jpeg: denied"));
    let Read::Unread { why, render } = drawn_read("apple_photos:x".into(), &photos, unreadable)
    else {
        panic!("a file that cannot be read is not read");
    };
    assert_eq!(
        (why.as_str(), render.as_str()),
        ("read /P/1/A1_1_105_c.jpeg: denied", NO_PICTURE)
    );
}

/// Guards the EXIF read against a tag outside 1..=8, which the model
/// cannot turn by.
#[test]
fn exif_says_the_turn_or_the_picture_is_upright() {
    let cases: [(Vec<u8>, u16); 4] = [
        (turned_jpeg(6, 200), 6),
        (turned_jpeg(8, 200), 8),
        (turned_jpeg(9, 200), 1),
        (b"\xFF\xD8\xFF no EXIF".to_vec(), 1),
    ];
    for (bytes, want) in cases {
        assert_eq!(exif_orientation(&bytes), want);
    }
}

fn bytes(render: &str, hash: &str) -> Read {
    Read::Bytes(Bytes {
        render: render.into(),
        bytes: hash.as_bytes().to_vec(),
        orientation: 1,
        hash: hash.into(),
    })
}

/// Guards handing the model each picture once: the same bytes in two
/// messages of one batch are handed it once, and a vector the cache
/// holds is not handed it at all.
#[test]
fn a_batch_hands_the_model_each_missing_picture_once() {
    let [m1, m2, m3, m4, m5, m6] =
        ["m1", "m2", "m3", "m4", "m5", "m6"].map(|m| carried(m, &format!("of-{m}")));
    let read = vec![
        (&m1, Read::TooSmall),
        (
            &m2,
            Read::Unread {
                why: "gone".into(),
                render: NO_PICTURE.into(),
            },
        ),
        (&m3, bytes("blob:held", "held")),
        (&m4, bytes("blob:new", "new")),
        (&m5, bytes("blob:new", "new")),
        (&m6, bytes("blob:other", "other")),
    ];
    let missing: HashSet<String> = ["new", "other"].map(String::from).into();

    let sorted = sort_batch(read, &missing);
    let filed: Vec<(String, Result<String, String>)> = sorted
        .filed
        .iter()
        .map(|f| (f.node_uuid.clone(), f.embedded.clone()))
        .collect();
    assert_eq!(
        filed,
        [
            ("m2".to_string(), Err("gone".to_string())),
            ("m3".to_string(), Ok("held".to_string())),
        ]
    );
    let handed: Vec<&str> = sorted.to_embed.iter().map(|b| b.hash.as_str()).collect();
    assert_eq!(handed, ["new", "other"]);
    let awaiting: Vec<(&str, &str)> = sorted
        .awaiting
        .iter()
        .map(|(i, _, h)| (i.node_uuid.as_str(), h.as_str()))
        .collect();
    assert_eq!(awaiting, [("m4", "new"), ("m5", "new"), ("m6", "other")]);
    assert_eq!(
        sorted.tally,
        Tally {
            embedded: 0,
            already_held: 1,
            not_embedded: 1,
            too_small: 1,
        }
    );
}

/// Guards the count a run reports and the filing of a picture the model
/// could not decode, and leaves one it was never handed owed.
#[test]
fn what_the_model_made_files_each_picture_under_its_hash() {
    let [m1, m2, m3, m4] = ["m1", "m2", "m3", "m4"].map(|m| carried(m, &format!("of-{m}")));
    let awaiting = [
        (&m1, "blob:a".to_string(), "a".to_string()),
        (&m2, "blob:a".to_string(), "a".to_string()),
        (&m3, "blob:webp".to_string(), "webp".to_string()),
        (&m4, "blob:never".to_string(), "never".to_string()),
    ];
    let made: HashMap<String, Result<Vec<f32>, String>> = [
        ("a".to_string(), Ok(vec![1.0])),
        ("webp".to_string(), Err("a WebP".to_string())),
    ]
    .into();

    let (filings, tally) = settle(&awaiting, &made);
    let filed: Vec<(&str, &str, Result<String, String>)> = filings
        .iter()
        .map(|f| (f.node_uuid.as_str(), f.render.as_str(), f.embedded.clone()))
        .collect();
    assert_eq!(
        filed,
        [
            ("m1", "blob:a", Ok("a".to_string())),
            ("m2", "blob:a", Ok("a".to_string())),
            (
                "m3",
                &*format!("blob:webp decoders:{DECODES}"),
                Err("a WebP".to_string())
            ),
        ]
    );
    assert_eq!(
        tally,
        Tally {
            embedded: 1,
            already_held: 1,
            not_embedded: 1,
            too_small: 0,
        }
    );
}

/// Guards a document's problems' identity: the runner keys a problem by
/// its scope, item, field and reason, so two pictures of one message
/// that fail alike must differ in one of them, or one hides the other.
#[test]
fn each_picture_not_embedded_is_its_own_problem() {
    let failed = |item: &Listed, render: &str| FiledImage {
        embedded: Err("could not".into()),
        ..filing(item, render.into(), Ok(String::new()))
    };
    let mut in_one_message = [carried("m1", "aa"), carried("m1", "bb")];
    for item in &mut in_one_message {
        item.document_uuid = "bridge".into();
    }
    let photo = lightroom("p1", None, 1);
    let filed: HashMap<PictureKey, FiledImage> = [
        failed(&in_one_message[0], NO_PICTURE),
        failed(&in_one_message[1], NO_PICTURE),
        failed(&photo, "lightroom:x"),
        filing(&carried("m2", "cc"), "blob:cc".into(), Ok("cc".into())),
    ]
    .into_iter()
    .map(|f| (f.key(), f))
    .collect();

    let identity: Vec<(String, Option<String>, Option<String>, Reason)> = problems(
        &filed,
        &[
            Unreachable::Catalog("/not plugged in.lrcat".into()),
            Unreachable::Library("/not plugged in.photoslibrary".into()),
        ],
    )
    .into_iter()
    .map(|p| (p.scope_key, p.item_uuid, p.field, p.reason))
    .collect();
    let some = |s: &str| Some(s.to_string());
    assert_eq!(
        identity,
        [
            ("bridge".into(), some("m1"), some("aa"), Reason::NoPicture),
            ("bridge".into(), some("m1"), some("bb"), Reason::NoPicture),
            ("doc-of-p1".into(), None, None, Reason::NotDecoded),
            (
                "listing:previews of /not plugged in.lrcat".into(),
                None,
                None,
                Reason::NoPicture
            ),
            (
                "listing:pictures of /not plugged in.photoslibrary".into(),
                None,
                None,
                Reason::NoPicture
            ),
        ]
    );
}
