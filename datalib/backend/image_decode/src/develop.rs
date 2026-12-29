//! The picture of an original an app shows, scaled to a long edge and
//! placed for CoreGraphics to draw. Values only; `image_io.rs` draws with
//! what this computes, and `datalib_photo_schema::shown` says where each
//! stored pixel goes.

use datalib_photo_schema::shown::{frame, Affine, Frame};
use datalib_photo_schema::Shown;

/// The picture to draw: its size, and where each stored pixel goes in
/// it, both in pixels from the top left.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub width: usize,
    pub height: usize,
    pub transform: Affine,
    /// How many times larger the stored pixels would have to be for the
    /// picture to reach the long edge asked; at most 1 when they are
    /// large enough, and the picture is then never drawn larger than they
    /// allow.
    pub short_by: f64,
}

/// The picture of stored pixels `stored` across (width, height) as
/// `shown` shows them, no longer than `long_edge`; `None` shows them as
/// they are, already turned.
pub fn plan(stored: (f64, f64), shown: Option<&Shown>, long_edge: u32) -> Result<Plan, String> {
    let Frame { size, from_stored } = frame(stored, shown)?;
    if size.0 < 1.0 || size.1 < 1.0 {
        return Err(format!("{shown:?} keeps no pixel of {stored:?}"));
    }
    let wanted = f64::from(long_edge.max(1)) / size.0.max(size.1);
    let scale = wanted.min(1.0);
    let width = ((size.0 * scale).round() as usize).max(1);
    let height = ((size.1 * scale).round() as usize).max(1);
    let transform = from_stored.then(Affine::linear(
        width as f64 / size.0,
        0.0,
        0.0,
        height as f64 / size.1,
    ));
    Ok(Plan {
        width,
        height,
        transform,
        short_by: wanted,
    })
}

/// Whether a picture a file holds beside its image, `held` across, can
/// stand for the image `stored` across drawn `long_edge` long: as long,
/// and of its shape to the pixel, so a crop's corners fall where they
/// would on the image. A file's own drawing of another shape (a camera's
/// 4:3 preview of a 3:2 sensor) or of the image turned is not.
pub fn held_is_enough(stored: (f64, f64), held: (usize, usize), long_edge: i32) -> bool {
    let (w, h) = (held.0 as f64, held.1 as f64);
    let long_enough = held.0.max(held.1) as f64 >= f64::from(long_edge);
    let same_shape = h >= 1.0 && (w / h - stored.0 / stored.1).abs() * h <= 1.0;
    long_enough && same_shape
}

/// `plan`'s transform as CoreGraphics draws it: y up, an image drawn
/// into `(0, 0, stored)` with its first row at the top, and a bitmap's
/// first row the top of the picture.
pub fn for_core_graphics(plan: &Plan, stored_height: f64) -> Affine {
    let image_rows = Affine {
        d: -1.0,
        ty: stored_height,
        ..Affine::IDENTITY
    };
    let bitmap_rows = Affine {
        d: -1.0,
        ty: plan.height as f64,
        ..Affine::IDENTITY
    };
    image_rows.then(plan.transform).then(bitmap_rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_photo_schema::Crop;

    fn near(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6
    }

    fn shown(turn: u16, crop: Option<Crop>) -> Shown {
        Shown { turn, crop }
    }

    /// A real DNG's 1024x683 preview of its 5472x3648 image, the 683
    /// rounded from 682.7.
    #[test]
    fn a_held_picture_stands_for_the_image_when_as_long_and_of_its_shape() {
        let stored = (5472.0, 3648.0);
        assert!(held_is_enough(stored, (1024, 683), 1024));
        assert!(held_is_enough(stored, (1024, 683), 800));
        assert!(
            !held_is_enough(stored, (1024, 683), 1025),
            "shorter than asked"
        );
        assert!(!held_is_enough(stored, (683, 1024), 1024), "turned");
        assert!(
            !held_is_enough(stored, (1024, 768), 1024),
            "4:3 of a 3:2 image"
        );
        assert!(!held_is_enough(stored, (0, 0), 1), "no pixels");
    }

    /// EXIF 6 is a camera held upright: the stored top left is shown top
    /// right, the stored top right bottom right. 8 is the other way.
    #[test]
    fn each_turn_takes_the_stored_corners_where_exif_says() {
        let stored = (400.0, 300.0);
        let corners = [(0.0, 0.0), (400.0, 0.0), (400.0, 300.0), (0.0, 300.0)];
        for (turn, size, tl, tr) in [
            (1, (400, 300), (0.0, 0.0), (400.0, 0.0)),
            (2, (400, 300), (400.0, 0.0), (0.0, 0.0)),
            (3, (400, 300), (400.0, 300.0), (0.0, 300.0)),
            (4, (400, 300), (0.0, 300.0), (400.0, 300.0)),
            (5, (300, 400), (0.0, 0.0), (0.0, 400.0)),
            (6, (300, 400), (300.0, 0.0), (300.0, 400.0)),
            (7, (300, 400), (300.0, 400.0), (300.0, 0.0)),
            (8, (300, 400), (0.0, 400.0), (0.0, 0.0)),
        ] {
            let p = plan(stored, Some(&shown(turn, None)), 10_000).unwrap();
            assert_eq!((p.width, p.height), size, "turn {turn}");
            assert!(
                near(p.transform.apply(corners[0]), tl),
                "turn {turn}: top left"
            );
            assert!(
                near(p.transform.apply(corners[1]), tr),
                "turn {turn}: top right"
            );
        }
        assert!(plan(stored, Some(&shown(9, None)), 100).is_err());
    }

    /// A Lightroom crop with no angle keeps the box between its corners.
    #[test]
    fn a_straight_crop_keeps_the_box_between_its_corners() {
        let crop = Crop {
            left: 0.25,
            top: 0.5,
            right: 0.75,
            bottom: 1.0,
            angle_degrees: 0.0,
        };
        let p = plan((400.0, 300.0), Some(&shown(1, Some(crop))), 10_000).unwrap();
        assert_eq!((p.width, p.height), (200, 150));
        assert!(near(p.transform.apply((100.0, 150.0)), (0.0, 0.0)));
        assert!(near(p.transform.apply((300.0, 300.0)), (200.0, 150.0)));
    }

    /// A real catalog's straightened crop: CropLeft 0.305156, CropTop
    /// 0.33489, CropRight 0.804776, CropBottom 0.892111, CropAngle
    /// 1.28972 on a 5184x3456 photo, which Lightroom's own `previews.db`
    /// says is 2633x1867 once cropped. The crop's corners are the kept
    /// rectangle's top left and bottom right.
    #[test]
    fn an_angled_crop_is_the_size_lightroom_says() {
        let crop = Crop {
            left: 0.305156,
            top: 0.33489,
            right: 0.804776,
            bottom: 0.892111,
            angle_degrees: 1.28972,
        };
        let stored = (5184.0, 3456.0);
        let p = plan(stored, Some(&shown(1, Some(crop))), 10_000).unwrap();
        assert_eq!((p.width, p.height), (2633, 1867));
        let corner = |x: f64, y: f64| (x * stored.0, y * stored.1);
        assert!(near(
            p.transform.apply(corner(0.305156, 0.33489)),
            (0.0, 0.0)
        ));
        let far = p.transform.apply(corner(0.804776, 0.892111));
        assert!(
            (far.0 - 2633.0).abs() < 1.0 && (far.1 - 1867.0).abs() < 1.0,
            "{far:?}"
        );
    }

    #[test]
    fn the_long_edge_scales_down_never_up() {
        let p = plan((4000.0, 3000.0), None, 1000).unwrap();
        assert_eq!((p.width, p.height), (1000, 750));
        assert!((p.short_by - 0.25).abs() < 1e-9);
        let p = plan((400.0, 300.0), None, 1000).unwrap();
        assert_eq!((p.width, p.height), (400, 300));
        assert!((p.short_by - 2.5).abs() < 1e-9);
    }

    #[test]
    fn a_crop_that_keeps_nothing_is_refused() {
        let crop = Crop {
            left: 0.5,
            top: 0.5,
            right: 0.5,
            bottom: 0.9,
            angle_degrees: 0.0,
        };
        assert!(plan((400.0, 300.0), Some(&shown(1, Some(crop))), 100).is_err());
    }

    #[test]
    fn core_graphics_draws_the_stored_top_left_where_the_plan_says() {
        let p = plan((400.0, 300.0), Some(&shown(6, None)), 10_000).unwrap();
        let cg = for_core_graphics(&p, 300.0);
        // CoreGraphics puts the image's first row at y = 300, and the
        // bitmap's first row is y = 400, its top.
        assert!(near(cg.apply((0.0, 300.0)), (300.0, 400.0)));
        assert!(near(cg.apply((400.0, 300.0)), (300.0, 0.0)));
    }
}
