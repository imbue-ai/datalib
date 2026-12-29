use datalib_photo_schema::Crop;

use super::*;

fn no_original() -> Original {
    Original::default()
}

fn original_at(path: &str, shown: Option<Shown>) -> Original {
    Original {
        absolute: Some(path.into()),
        relative_to_catalog: None,
        shown,
    }
}

fn photo<'a>(original: &'a Original, pictures: &'a Pictures) -> Photo<'a> {
    Photo {
        kind: MediaKind::Photo,
        original,
        pictures,
    }
}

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
        originals: HashMap::new(),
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
        assert_eq!(
            found.lookup(photo(&no_original(), &pictures)),
            want,
            "{pictures:?}"
        );
    }
}

/// Guards when the original is drawn: where the app drew nothing, or
/// nothing [`ENOUGH_LONG_EDGE`] long, and only for a photo; and why there
/// is no picture when the original is not here either.
#[test]
fn the_original_is_drawn_where_the_app_drew_nothing_large_enough() {
    let small = render(vec![level(1, 160), level(2, 360)], None);
    let large = render(vec![level(1, 320), level(3, 1512)], None);
    let shown = Some(Shown {
        turn: 6,
        crop: None,
    });
    let here = original_at("/O/here.jpg", shown);
    let gone = original_at("/O/gone.jpg", None);
    let found = Found {
        renders: [(
            "/C/c.lrcat".to_string(),
            [(1, small.clone()), (2, large.clone())].into(),
        )]
        .into(),
        originals: [
            (
                vec![PathBuf::from("/O/here.jpg")],
                Some(on_disk("/O/here.jpg")),
            ),
            (vec![PathBuf::from("/O/gone.jpg")], None),
        ]
        .into(),
        ..Found::default()
    };
    let original = Drawn::Original {
        file: on_disk("/O/here.jpg"),
        shown,
    };
    let lookup = |original: &Original, image: i64, kind: MediaKind| {
        found.lookup(Photo {
            kind,
            original,
            pictures: &lightroom(Some("/C/c.lrcat"), image),
        })
    };
    if !datalib_image_decode::DRAWS_ORIGINALS {
        assert_eq!(
            lookup(&here, 9, MediaKind::Photo),
            Lookup::Missing("Lightroom has drawn no preview of it".into()),
            "an original is drawn on macOS alone"
        );
        return;
    }
    let Lookup::Drawn(drawn) = lookup(&here, 1, MediaKind::Photo) else {
        panic!("small previews and the original");
    };
    assert_eq!(drawn.last(), Some(&original));
    assert_eq!(drawn.len(), 3);
    let Lookup::Drawn(drawn) = lookup(&here, 2, MediaKind::Photo) else {
        panic!("a large preview");
    };
    assert!(!drawn.contains(&original), "a preview 1512 long is enough");
    assert_eq!(
        lookup(&here, 9, MediaKind::Photo),
        Lookup::Drawn(vec![original.clone()])
    );
    assert_eq!(
        lookup(&gone, 9, MediaKind::Photo),
        Lookup::Missing(
            "Lightroom has drawn no preview of it, and its original is not on this computer".into()
        )
    );
    assert_eq!(
        lookup(&here, 9, MediaKind::Video),
        Lookup::Missing("Lightroom has drawn no preview of it".into()),
        "a video's original is not drawn"
    );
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
                Drawn::Original { .. } => -1,
            })
            .collect()
    };
    assert_eq!(edge(&best_first(&sizes, 320)), [320]);
    assert_eq!(edge(&best_first(&sizes, 1024)), [1512]);
    assert_eq!(edge(&best_first(&sizes, i64::MAX)), [1512]);

    let mut small: Vec<Drawn> = sizes[..2].to_vec();
    small.push(Drawn::Original {
        file: on_disk("/O/a.jpg"),
        shown: None,
    });
    assert_eq!(edge(&best_first(&small, 320)), [320]);
    assert_eq!(
        edge(&best_first(&small, 1024)),
        [-1, 756],
        "the original, then the largest preview should it fail"
    );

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
    let original = Drawn::Original {
        file: on_disk("/O/IMG_1.dng"),
        shown: Some(Shown {
            turn: 6,
            crop: Some(Crop {
                left: 0.25,
                top: 0.0,
                right: 1.0,
                bottom: 0.5,
                angle_degrees: -1.5,
            }),
        }),
    };
    assert_eq!(
        (original.words(), original.orientation()),
        (
            "original:IMG_1.dng-10-7-turn6-crop0.25,0,1,0.5,-1.5-1".to_string(),
            Ok(Some(1))
        ),
        "drawn turned, so handed on as it is"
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

    let none = no_original();
    let pictures = [
        apple(Some(lib), "A1"),
        apple(Some(lib), "A2"),
        apple(gone.to_str(), "A1"),
        lightroom(no_previews.to_str(), 1),
    ];
    let photos: Vec<Photo<'_>> = pictures.iter().map(|p| photo(&none, p)).collect();
    let found = Found::of_many(&photos).await.unwrap();

    let a1 = apple(Some(lib), "A1");
    let Lookup::Drawn(drawn) = found.lookup(photo(&none, &a1)) else {
        panic!("{:?}", found.lookup(photo(&none, &a1)));
    };
    let read: Vec<(bool, Option<Vec<u8>>)> = {
        let mut out = Vec::new();
        for d in &drawn {
            out.push((d.as_shown(), d.bytes(ENOUGH_LONG_EDGE).await.unwrap()));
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
        found.lookup(photo(&none, &apple(Some(lib), "A2"))),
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
        drawn[0].bytes(ENOUGH_LONG_EDGE).await.unwrap(),
        None,
        "gone since it was found"
    );
    let one = Found::of_one(photo(&none, &a1)).await.unwrap();
    assert!(matches!(
        one.lookup(photo(&none, &a1)),
        Lookup::Drawn(d) if d.len() == 1 && !d[0].as_shown()
    ));
}

/// Guards the read of an original: found where the photo's record says,
/// else beside the catalog, and looked for only where the app drew
/// nothing large enough.
#[tokio::test]
async fn an_original_is_found_where_its_record_says_or_beside_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("Tng.photoslibrary");
    std::fs::create_dir_all(library.join("resources/derivatives/1")).unwrap();
    std::fs::create_dir_all(dir.path().join("photos")).unwrap();
    std::fs::write(dir.path().join("photos/a.jpg"), b"original").unwrap();
    let lib = library.to_str().unwrap();
    let moved = Original {
        absolute: Some("/old/disk/a.jpg".into()),
        relative_to_catalog: Some("photos/a.jpg".into()),
        shown: None,
    };
    let catalog = dir.path().join("c.lrcat");
    let lightroom_photo = lightroom(catalog.to_str(), 1);
    assert_eq!(
        original_candidates(&moved, &lightroom_photo),
        [
            PathBuf::from("/old/disk/a.jpg"),
            dir.path().join("photos/a.jpg")
        ]
    );

    let at_absolute = original_at(dir.path().join("photos/a.jpg").to_str().unwrap(), None);
    let nothing_drawn = apple(Some(lib), "A2");
    let found = Found::of_one(photo(&at_absolute, &nothing_drawn))
        .await
        .unwrap();
    let looked_up = found.lookup(photo(&at_absolute, &nothing_drawn));
    if !datalib_image_decode::DRAWS_ORIGINALS {
        assert!(matches!(looked_up, Lookup::Missing(_)), "{looked_up:?}");
        return;
    }
    let Lookup::Drawn(drawn) = looked_up else {
        panic!("{looked_up:?}");
    };
    assert!(
        matches!(&drawn[..], [Drawn::Original { file, .. }] if file.len == 8),
        "{drawn:?}"
    );
}
