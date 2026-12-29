//! What [`Shown`] means, as arithmetic: where a point of a file's stored
//! pixels lands in the picture of it an app shows, and where a face an
//! app marked on the turned, uncropped picture lands in it.

use crate::{Crop, Rect, Shown};

/// `x' = a·x + c·y + tx`, `y' = b·x + d·y + ty`: CoreGraphics' order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Affine {
    pub const IDENTITY: Affine = Affine::linear(1.0, 0.0, 0.0, 1.0);

    pub const fn linear(a: f64, b: f64, c: f64, d: f64) -> Affine {
        Affine {
            a,
            b,
            c,
            d,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub fn translate(tx: f64, ty: f64) -> Affine {
        Affine {
            tx,
            ty,
            ..Affine::IDENTITY
        }
    }

    pub fn apply(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }

    /// The map back; `None` when it squashes the plane to a line.
    pub fn inverse(&self) -> Option<Affine> {
        let det = self.a * self.d - self.b * self.c;
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let (a, b, c, d) = (self.d / det, -self.b / det, -self.c / det, self.a / det);
        Some(Affine {
            a,
            b,
            c,
            d,
            tx: -(a * self.tx + c * self.ty),
            ty: -(b * self.tx + d * self.ty),
        })
    }

    /// `self`, then `next`.
    pub fn then(self, next: Affine) -> Affine {
        Affine {
            a: next.a * self.a + next.c * self.b,
            b: next.b * self.a + next.d * self.b,
            c: next.a * self.c + next.c * self.d,
            d: next.b * self.c + next.d * self.d,
            tx: next.a * self.tx + next.c * self.ty + next.tx,
            ty: next.b * self.tx + next.d * self.ty + next.ty,
        }
    }
}

/// EXIF's Orientation as a map about the picture's centre, y down.
pub fn turn_about_centre(turn: u16) -> Result<Affine, String> {
    Ok(match turn {
        1 => Affine::IDENTITY,
        2 => Affine::linear(-1.0, 0.0, 0.0, 1.0),
        3 => Affine::linear(-1.0, 0.0, 0.0, -1.0),
        4 => Affine::linear(1.0, 0.0, 0.0, -1.0),
        5 => Affine::linear(0.0, 1.0, 1.0, 0.0),
        6 => Affine::linear(0.0, 1.0, -1.0, 0.0),
        7 => Affine::linear(0.0, -1.0, -1.0, 0.0),
        8 => Affine::linear(0.0, -1.0, 1.0, 0.0),
        _ => return Err(format!("EXIF has no Orientation {turn}")),
    })
}

/// The kept rectangle in stored pixels: its centre, its width and height
/// along its own sides, and the map from stored pixels to coordinates
/// about its centre along those sides.
fn kept(stored: (f64, f64), crop: Option<&Crop>) -> Result<((f64, f64), Affine), String> {
    let (w, h) = stored;
    let Some(crop) = crop else {
        return Ok(((w, h), Affine::translate(-w / 2.0, -h / 2.0)));
    };
    let Crop {
        left,
        top,
        right,
        bottom,
        angle_degrees,
    } = *crop;
    if ![left, top, right, bottom, angle_degrees]
        .iter()
        .all(|v| v.is_finite())
    {
        return Err(format!("the crop {crop:?} is not all numbers"));
    }
    let (x1, y1, x2, y2) = (left * w, top * h, right * w, bottom * h);
    let (sin, cos) = angle_degrees.to_radians().sin_cos();
    let (dx, dy) = (x2 - x1, y2 - y1);
    let size = (cos * dx + sin * dy, -sin * dx + cos * dy);
    if size.0 <= 0.0 || size.1 <= 0.0 {
        return Err(format!("the crop {crop:?} keeps nothing"));
    }
    let centre = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
    let along_sides =
        Affine::translate(-centre.0, -centre.1).then(Affine::linear(cos, -sin, sin, cos));
    Ok((size, along_sides))
}

/// The picture `shown` makes of stored pixels: its size, and where each
/// stored pixel goes in it, in pixels from the top left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub size: (f64, f64),
    pub from_stored: Affine,
}

/// The picture of stored pixels `stored` across (width, height) as
/// `shown` shows them, at their own scale; `None` shows them as they are.
pub fn frame(stored: (f64, f64), shown: Option<&Shown>) -> Result<Frame, String> {
    let (turn, crop) = shown.map_or((1, None), |s| (s.turn, s.crop.as_ref()));
    let ((kw, kh), along_sides) = kept(stored, crop)?;
    let size = if turn >= 5 { (kh, kw) } else { (kw, kh) };
    let from_stored = along_sides
        .then(turn_about_centre(turn)?)
        .then(Affine::translate(size.0 / 2.0, size.1 / 2.0));
    Ok(Frame { size, from_stored })
}

/// Where `face`, a rectangle on the picture turned as `shown` says but
/// not cropped (how Lightroom keeps a face it found or a person drew), is
/// in the picture `shown` shows: the box around its corners, cut to the
/// picture, or `None` when none of it is kept. The stored pixels'
/// proportions matter only to a crop with an angle.
pub fn face_as_shown(
    stored: (f64, f64),
    shown: &Shown,
    face: Rect,
) -> Result<Option<Rect>, String> {
    let uncropped = frame(
        stored,
        Some(&Shown {
            turn: shown.turn,
            crop: None,
        }),
    )?;
    let cropped = frame(stored, Some(shown))?;
    let to_stored = uncropped
        .from_stored
        .inverse()
        .ok_or("the turn squashes the picture")?;
    let corners = [
        (face.left, face.top),
        (face.right, face.top),
        (face.right, face.bottom),
        (face.left, face.bottom),
    ]
    .map(|(x, y)| {
        let (sx, sy) = to_stored
            .then(cropped.from_stored)
            .apply((x * uncropped.size.0, y * uncropped.size.1));
        (sx / cropped.size.0, sy / cropped.size.1)
    });
    let (xs, ys) = (corners.map(|c| c.0), corners.map(|c| c.1));
    let lowest = |v: [f64; 4]| v.into_iter().fold(f64::INFINITY, f64::min);
    let highest = |v: [f64; 4]| v.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let bounds = Rect {
        left: lowest(xs).max(0.0),
        top: lowest(ys).max(0.0),
        right: highest(xs).min(1.0),
        bottom: highest(ys).min(1.0),
    };
    Ok((bounds.left < bounds.right && bounds.top < bounds.bottom).then_some(bounds))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: f64, top: f64, right: f64, bottom: f64) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn near(a: Option<Rect>, b: Rect) -> bool {
        let a = a.expect("a face in the picture");
        [
            a.left - b.left,
            a.top - b.top,
            a.right - b.right,
            a.bottom - b.bottom,
        ]
        .iter()
        .all(|d| d.abs() < 1e-9)
    }

    fn crop(left: f64, top: f64, right: f64, bottom: f64) -> Option<Crop> {
        Some(Crop {
            left,
            top,
            right,
            bottom,
            angle_degrees: 0.0,
        })
    }

    /// With no crop a face is already where the picture shows it, turned
    /// or not.
    #[test]
    fn an_uncropped_face_stays_put() {
        let face = rect(0.25, 0.1, 0.5, 0.3);
        for turn in 1..=8 {
            let shown = Shown { turn, crop: None };
            assert!(near(
                face_as_shown((400.0, 300.0), &shown, face).unwrap(),
                face
            ));
        }
    }

    /// Keeping the right half moves a face left and doubles its width.
    #[test]
    fn a_straight_crop_moves_a_face_into_what_is_kept() {
        let shown = Shown {
            turn: 1,
            crop: crop(0.5, 0.0, 1.0, 1.0),
        };
        let placed = face_as_shown((400.0, 300.0), &shown, rect(0.6, 0.2, 0.8, 0.4)).unwrap();
        assert!(near(placed, rect(0.2, 0.2, 0.6, 0.4)));
    }

    /// The crop is of the stored pixels, the face of the turned picture:
    /// on a photo turned a quarter (EXIF 6) the stored left half is the
    /// shown top half.
    #[test]
    fn a_crop_of_a_turned_photo_is_turned_before_the_face_is_placed() {
        let shown = Shown {
            turn: 6,
            crop: crop(0.0, 0.0, 0.5, 1.0),
        };
        let placed = face_as_shown((400.0, 300.0), &shown, rect(0.25, 0.1, 0.5, 0.3)).unwrap();
        assert!(near(placed, rect(0.25, 0.2, 0.5, 0.6)));
    }

    /// A face partly cropped away is cut to the picture; one wholly
    /// cropped away is in no place at all.
    #[test]
    fn a_face_the_crop_cuts_is_cut_and_one_it_drops_is_gone() {
        let shown = Shown {
            turn: 1,
            crop: crop(0.5, 0.0, 1.0, 1.0),
        };
        let cut = face_as_shown((400.0, 300.0), &shown, rect(0.4, 0.2, 0.6, 0.4)).unwrap();
        assert!(near(cut, rect(0.0, 0.2, 0.2, 0.4)));
        let gone = face_as_shown((400.0, 300.0), &shown, rect(0.1, 0.2, 0.3, 0.4)).unwrap();
        assert_eq!(gone, None);
    }

    /// A straightened crop turns a face's box, so it is placed as the box
    /// around its turned corners. The crop's corners (48, 48) and (192,
    /// 192) of a 240 px square, at 2°, keep 144·(cos + sin) across by
    /// 144·(cos − sin) down; a 24 px square face in the middle stays in the
    /// middle, the box around it 24·(cos + sin) on a side.
    #[test]
    fn an_angled_crop_places_the_box_around_the_turned_face() {
        let shown = Shown {
            turn: 1,
            crop: Some(Crop {
                left: 0.2,
                top: 0.2,
                right: 0.8,
                bottom: 0.8,
                angle_degrees: 2.0,
            }),
        };
        let placed = face_as_shown((240.0, 240.0), &shown, rect(0.45, 0.45, 0.55, 0.55))
            .unwrap()
            .unwrap();
        let centre = (
            (placed.left + placed.right) / 2.0,
            (placed.top + placed.bottom) / 2.0,
        );
        assert!((centre.0 - 0.5).abs() < 1e-9 && (centre.1 - 0.5).abs() < 1e-9);
        let (sin, cos) = 2f64.to_radians().sin_cos();
        let side = 24.0 * (cos + sin);
        assert!((placed.right - placed.left - side / (144.0 * (cos + sin))).abs() < 1e-9);
        assert!((placed.bottom - placed.top - side / (144.0 * (cos - sin))).abs() < 1e-9);
    }
}
