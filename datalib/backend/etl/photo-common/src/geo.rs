//! Where a photo was taken: a fix H3 can place, and the cells its card
//! names.

use datalib_photo_schema::{Geo, H3Cell};

/// The H3 cells a photo's card names: about a region, a town, a
/// neighbourhood and a block. Search does not need them; it reads the
/// row's location (`datalib_nodes.h3`).
pub const H3_RESOLUTIONS: [u8; 4] = [4, 6, 8, 10];

/// A fix H3 can place; `None` for one off the globe, which is how sources
/// write "no location" (Apple Photos' -180).
pub fn geo(latitude: f64, longitude: f64) -> Option<Geo> {
    datalib_h3::locate(latitude, longitude).map(|_| Geo {
        latitude,
        longitude,
    })
}

/// The cells a fix is in, each the parent of its finest cell, so that
/// searching any of them finds the photo (datalib/backend/h3/README.md).
pub fn h3_cells(latitude: f64, longitude: f64) -> Vec<H3Cell> {
    let Some(finest) = datalib_h3::locate(latitude, longitude) else {
        return Vec::new();
    };
    H3_RESOLUTIONS
        .iter()
        .filter_map(|&r| {
            let resolution = datalib_h3::Resolution::try_from(r).ok()?;
            Some(H3Cell {
                resolution: r,
                cell: datalib_h3::ancestor(finest, resolution)?.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each cell the card names holds the photo's location by range, so
    /// following it finds the photo, even where locating the point at that
    /// resolution would name a neighbour.
    #[test]
    fn every_cell_named_holds_the_photos_location() {
        let finest = datalib_h3::locate(37.8275, -122.4819).unwrap();
        let cells = h3_cells(37.8275, -122.4819);
        assert_eq!(
            cells.iter().map(|c| c.resolution).collect::<Vec<_>>(),
            H3_RESOLUTIONS
        );
        for c in &cells {
            let cell = datalib_h3::parse(&c.cell).unwrap();
            assert!(datalib_h3::finest_range(cell).contains(&datalib_h3::stored(finest)));
        }
        assert!(h3_cells(91.0, 0.0).is_empty());
    }

    #[test]
    fn a_fix_off_the_globe_is_no_location() {
        assert_eq!(geo(-180.0, -180.0), None);
        assert!(geo(37.8275, -122.4819).is_some());
    }
}
