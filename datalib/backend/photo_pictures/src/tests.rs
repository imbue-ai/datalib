use super::*;

fn level(level: i64, long_edge: i64) -> Level {
    Level { level, long_edge }
}

fn render(levels: Vec<Level>, orientation: Option<&str>) -> Render {
    Render {
        dir: PathBuf::from("/C/c Previews.lrdata"),
        uuid: "F1".into(),
        digest: "d1".into(),
        levels,
        orientation: orientation.map(str::to_string),
    }
}

fn lightroom(catalog: Option<&str>, image: i64) -> Pictures {
    Pictures::Lightroom {
        catalog: catalog.map(str::to_string),
        image_id_local: image,
        file_uuid: "F1".into(),
    }
}

fn apple(library: Option<&str>, uuid: &str) -> Pictures {
    Pictures::ApplePhotos {
        library: library.map(str::to_string),
        directory: "1".into(),
        uuid: uuid.into(),
    }
}

fn on_disk(path: &str) -> OnDisk {
    OnDisk {
        path: PathBuf::from(path),
        len: 10,
        modified_ns: 7,
    }
}

/// Guards each answer the lookup gives: a photo whose catalog or library
/// is not here is unreachable, not missing, so nothing is said of it; a
/// photo the app drew nothing of says why.
#[test]
fn a_photo_is_what_its_app_drew_or_why_not() {
    let drawn_render = render(vec![level(3, 1512), level(1, 320)], None);
    let shown = Drawn::ApplePhotos {
        file: on_disk("/P/x_1_105_c.jpeg"),
        as_shown: true,
    };
    let found = Found {
        renders: [(
            "/C/c.lrcat".to_string(),
            [(1, drawn_render.clone()), (2, render(Vec::new(), None))].into(),
        )]
        .into(),
        drawn: [(
            "/P".to_string(),
            [
                ("A1".to_string(), vec![shown.clone()]),
                ("A2".to_string(), Vec::new()),
            ]
            .into(),
        )]
        .into(),
        unreachable: Vec::new(),
    };
    let missing = |why: &str| Lookup::Missing(why.into());
    let cases = [
        (
            lightroom(Some("/C/c.lrcat"), 1),
            Lookup::Drawn(vec![
                Drawn::Lightroom {
                    render: drawn_render.clone(),
                    level: level(1, 320),
                },
                Drawn::Lightroom {
                    render: drawn_render.clone(),
                    level: level(3, 1512),
                },
            ]),
        ),
        (
            lightroom(Some("/C/c.lrcat"), 2),
            missing("Lightroom's preview of it lists no size"),
        ),
        (
            lightroom(Some("/C/c.lrcat"), 9),
            missing("Lightroom has drawn no preview of it"),
        ),
        (
            lightroom(None, 1),
            missing("the photo's record names no Lightroom catalog"),
        ),
        (lightroom(Some("/elsewhere.lrcat"), 1), Lookup::Unreachable),
        (apple(Some("/P"), "A1"), Lookup::Drawn(vec![shown])),
        (
            apple(Some("/P"), "A2"),
            missing("Photos has drawn no picture of it in /P/resources/derivatives"),
        ),
        (
            apple(None, "A1"),
            missing("the render step was not told where the Photos library is (`library_path`)"),
        ),
        (apple(Some("/unplugged"), "A1"), Lookup::Unreachable),
    ];
    for (pictures, want) in cases {
        assert_eq!(found.lookup(&pictures), want, "{pictures:?}");
    }
}

/// Guards which picture is read for a size: Lightroom's smallest size big
/// enough, else its largest; Photos' edited picture before its small one
/// at any size.
#[test]
fn the_picture_read_is_the_smallest_big_enough_or_the_one_with_the_edits() {
    let r = render(vec![level(1, 320), level(2, 756), level(3, 1512)], None);
    let sizes: Vec<Drawn> = r
        .levels
        .iter()
        .map(|l| Drawn::Lightroom {
            render: r.clone(),
            level: *l,
        })
        .collect();
    let edge = |d: &[&Drawn]| -> Vec<i64> {
        d.iter()
            .map(|d| match d {
                Drawn::Lightroom { level, .. } => level.long_edge,
                Drawn::ApplePhotos { .. } => 0,
            })
            .collect()
    };
    assert_eq!(edge(&best_first(&sizes, 320)), [320]);
    assert_eq!(edge(&best_first(&sizes, 1024)), [1512]);
    assert_eq!(edge(&best_first(&sizes, i64::MAX)), [1512]);

    let photos = vec![
        Drawn::ApplePhotos {
            file: on_disk("/P/x_1_105_c.jpeg"),
            as_shown: true,
        },
        Drawn::ApplePhotos {
            file: on_disk("/P/masters/x_4_5005_c.jpeg"),
            as_shown: false,
        },
    ];
    for long_edge in [320, i64::MAX] {
        assert_eq!(
            best_first(&photos, long_edge),
            photos.iter().collect::<Vec<_>>()
        );
    }
}

/// Guards the words `embed_images` files a picture under: a change to
/// them re-embeds every photo of every library.
#[test]
fn a_picture_is_named_by_what_drew_it_and_its_turn() {
    let preview = Drawn::Lightroom {
        render: render(vec![level(3, 1512)], Some("DA")),
        level: level(3, 1512),
    };
    assert_eq!(
        (preview.words(), preview.orientation()),
        ("lightroom:F1-d1-1512-8".to_string(), Ok(Some(8)))
    );
    let photo = Drawn::ApplePhotos {
        file: on_disk("/P/resources/derivatives/1/A1_1_105_c.jpeg"),
        as_shown: true,
    };
    assert_eq!(
        (photo.words(), photo.orientation()),
        ("apple_photos:A1_1_105_c.jpeg-10-7".to_string(), Ok(None))
    );
    let unknown = Drawn::Lightroom {
        render: render(vec![level(3, 1512)], Some("ZZ")),
        level: level(3, 1512),
    };
    assert_eq!(
        unknown.orientation(),
        Err("Lightroom turns it by \"ZZ\", a code this does not know".into())
    );
}

/// Guards the read of a library: each picture Photos drew that is a
/// file, in its order, a library not here unreachable, and a catalog with
/// no previews beside it too.
#[tokio::test]
async fn a_library_is_read_for_the_files_photos_drew() {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("Tng.photoslibrary");
    let derivatives = library.join("resources/derivatives");
    std::fs::create_dir_all(derivatives.join("1")).unwrap();
    std::fs::create_dir_all(derivatives.join("masters/1")).unwrap();
    std::fs::write(derivatives.join("1/A1_1_102_o.jpeg"), b"shown").unwrap();
    std::fs::write(derivatives.join("masters/1/A1_4_5005_c.jpeg"), b"small").unwrap();
    let lib = library.to_str().unwrap();
    let gone = dir.path().join("gone.photoslibrary");
    let no_previews = dir.path().join("c.lrcat");

    let found = Found::of_many(&[
        apple(Some(lib), "A1"),
        apple(Some(lib), "A2"),
        apple(gone.to_str(), "A1"),
        lightroom(no_previews.to_str(), 1),
    ])
    .await
    .unwrap();

    let Lookup::Drawn(drawn) = found.lookup(&apple(Some(lib), "A1")) else {
        panic!("{:?}", found.lookup(&apple(Some(lib), "A1")));
    };
    let read: Vec<(bool, Option<Vec<u8>>)> = {
        let mut out = Vec::new();
        for d in &drawn {
            out.push((d.as_shown(), d.bytes().await.unwrap()));
        }
        out
    };
    assert_eq!(
        read,
        [
            (true, Some(b"shown".to_vec())),
            (false, Some(b"small".to_vec()))
        ]
    );
    assert!(matches!(
        found.lookup(&apple(Some(lib), "A2")),
        Lookup::Missing(_)
    ));
    assert_eq!(
        found.unreachable,
        [
            Unreachable::Catalog(no_previews.display().to_string()),
            Unreachable::Library(gone.display().to_string()),
        ]
    );

    std::fs::remove_file(derivatives.join("1/A1_1_102_o.jpeg")).unwrap();
    assert_eq!(
        drawn[0].bytes().await.unwrap(),
        None,
        "gone since it was found"
    );
    let one = Found::of_one(&apple(Some(lib), "A1")).await.unwrap();
    assert!(matches!(
        one.lookup(&apple(Some(lib), "A1")),
        Lookup::Drawn(d) if d.len() == 1 && !d[0].as_shown()
    ));
}
