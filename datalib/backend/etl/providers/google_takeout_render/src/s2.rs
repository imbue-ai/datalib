//! Where a cell of Google's S2 grid is on the globe. A Maps place id is
//! `0x<cell>:0x<cid>`, and its first half is such a cell, near the place
//! rather than on it.
//!
//! An id is a cube's face in three bits, two bits for each level of a
//! Hilbert curve over that face, then a 1 and zeros (<https://s2geometry.io>).

/// Which quarter of a cell each step along the curve is in, as `(i, j)`
/// bits, for the four ways the curve can be turned.
const QUARTER: [[u64; 4]; 4] = [[0, 1, 3, 2], [0, 2, 3, 1], [3, 2, 0, 1], [3, 1, 0, 2]];
/// How each step turns the curve inside that quarter.
const TURN: [usize; 4] = [1, 0, 0, 3];
const MAX_LEVEL: u32 = 30;

/// The middle of a cell, as latitude and longitude in degrees. `None` for
/// a number that names no cell.
pub fn center(cell: u64) -> Option<(f64, f64)> {
    let face = cell >> 61;
    let trailing = cell.trailing_zeros();
    if face > 5 || trailing > 2 * MAX_LEVEL || trailing % 2 == 1 {
        return None;
    }
    let level = MAX_LEVEL - trailing / 2;
    let mut turned = (face & 1) as usize;
    let (mut i, mut j) = (0u64, 0u64);
    for step in 0..level {
        let along = (cell >> (59 - 2 * step)) as usize & 3;
        let quarter = QUARTER[turned][along];
        i = i << 1 | quarter >> 1;
        j = j << 1 | quarter & 1;
        turned ^= TURN[along];
    }
    let across = (1u64 << level) as f64;
    let u = flattened((i as f64 + 0.5) / across);
    let v = flattened((j as f64 + 0.5) / across);
    let (x, y, z) = match face {
        0 => (1.0, u, v),
        1 => (-u, 1.0, v),
        2 => (-u, -v, 1.0),
        3 => (-1.0, -v, -u),
        4 => (v, -1.0, -u),
        _ => (v, u, -1.0),
    };
    let lat = z.atan2(x.hypot(y)).to_degrees();
    Some((lat, y.atan2(x).to_degrees()))
}

/// S2's quadratic projection, undone: a position along a face to one on
/// the plane touching the sphere there.
fn flattened(s: f64) -> f64 {
    match s >= 0.5 {
        true => (4.0 * s * s - 1.0) / 3.0,
        false => (1.0 - 4.0 * (1.0 - s) * (1.0 - s)) / 3.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cells and their middles from the S2 library's own test data
    /// (golang/geo, `s2/cellid_test.go`, Apache-2.0), one on each face.
    #[test]
    fn a_cell_is_where_the_s2_library_says() {
        for (cell, lat, lon) in [
            (0x47a1cbd595522b39, 49.703498679, 11.770681595),
            (0x52b30b71698e729d, 45.486546517, -93.449700022),
            (0x3663f18a24cbe857, 34.364439040, 108.330699969),
            (0x10a06c0a948cf5d, -30.694551352, -30.048758753),
            (0x2b2bfd076787c5df, -25.285264027, 133.823116966),
            (0xb09dff882a7809e1, -75.000000031, 0.000000133),
            (0x94daa3d000000001, -24.694439215, -47.537363213),
            (0x4fc76d5000000001, 81.647200334, -55.631712940),
        ] {
            let (got_lat, got_lon) = center(cell).expect("a cell");
            assert!((got_lat - lat).abs() < 1e-8, "{cell:x}: {got_lat}");
            assert!((got_lon - lon).abs() < 1e-8, "{cell:x}: {got_lon}");
        }
    }

    /// Maps writes `0x0` for a place whose cell it does not give.
    #[test]
    fn a_number_that_names_no_cell_is_nowhere() {
        for not_a_cell in [0, 0xe000000000000001, 0x2] {
            assert_eq!(center(not_a_cell), None, "{not_a_cell:x}");
        }
    }
}
