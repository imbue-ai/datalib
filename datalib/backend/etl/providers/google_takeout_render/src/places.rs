//! Where a Google Maps place is, and which place it is, as far as the
//! export says. A review or a starred place has its coordinates; a saved
//! list's entry has only a link, so it is looked up among those, and put
//! near its place where that fails.

use serde_json::Value;

use crate::s2;

/// How far off [`Spot::near`] can be, in metres: the widest seen of the
/// ids checked against where their places are.
pub const NEAR_WITHIN_METRES: u32 = 5000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub lat: f64,
    pub lon: f64,
    /// Within [`NEAR_WITHIN_METRES`] of the place, and no closer.
    pub approximate: bool,
}

impl Spot {
    /// Coordinates the export gives. Google writes 0, 0 for a place it has
    /// no location for.
    pub fn exact(lat: f64, lon: f64) -> Option<Self> {
        let on_earth = lat.abs() <= 90.0 && lon.abs() <= 180.0;
        (on_earth && (lat, lon) != (0.0, 0.0)).then_some(Spot {
            lat,
            lon,
            approximate: false,
        })
    }

    /// The middle of a place id's cell, to the two decimals (about a
    /// kilometre) it can be right to.
    fn near(cell: u64) -> Option<Self> {
        let (lat, lon) = s2::center(cell)?;
        let to_two = |degrees: f64| (degrees * 100.0).round() / 100.0;
        Some(Spot {
            lat: to_two(lat),
            lon: to_two(lon),
            approximate: true,
        })
    }

    /// A GeoJSON point, longitude first.
    pub fn of_feature(feature: &Value) -> Option<Self> {
        let at = |n: usize| {
            feature
                .pointer(&format!("/geometry/coordinates/{n}"))?
                .as_f64()
        };
        Spot::exact(at(1)?, at(0)?)
    }

    pub fn coordinates(&self) -> (f64, f64) {
        (self.lat, self.lon)
    }
}

/// What a Maps link says of the place it opens.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Linked {
    /// Google's number for the place, the same in every link to it.
    pub cid: Option<u64>,
    cell: Option<u64>,
    /// A pin dropped where no place is links to the coordinates themselves.
    pin: Option<Spot>,
}

impl Linked {
    /// Maps names a place as `?cid=<decimal>`, or as `0x<cell>:0x<cid>` in
    /// `?ftid=` or in the path's `data=`.
    pub fn read(link: &str) -> Self {
        let Ok(url) = url::Url::parse(link) else {
            return Linked::default();
        };
        let asked = |key: &str| {
            url.query_pairs()
                .find_map(|(k, v)| (k == key).then(|| v.into_owned()))
        };
        let (cell, cid) = asked("ftid")
            .as_deref()
            .or(Some(url.path()))
            .and_then(feature_id)
            .unwrap_or_default();
        Linked {
            cid: cid.or_else(|| asked("cid")?.parse().ok()),
            cell,
            pin: url.path().strip_prefix("/maps/search/").and_then(pin),
        }
    }

    pub fn spot(&self) -> Option<Spot> {
        self.pin.or_else(|| Spot::near(self.cell?))
    }
}

/// `51.5,-0.1`, with `%20` or `+` after the comma.
fn pin(path: &str) -> Option<Spot> {
    let (lat, lon) = path.trim_end_matches('/').split_once(',')?;
    let lon = lon.trim_start_matches("%20").trim_start_matches('+');
    Spot::exact(lat.parse().ok()?, lon.parse().ok()?)
}

/// The cell and the number of the first `0x<cell>:0x<cid>` in `s`; either
/// is written `0x0` where Maps leaves it out.
fn feature_id(s: &str) -> Option<(Option<u64>, Option<u64>)> {
    let colon = s.find(":0x")?;
    let hex = |digits: &str| u64::from_str_radix(digits, 16).ok().filter(|n| *n != 0);
    let cell = &s[..colon][s[..colon].rfind("0x")? + 2..];
    let rest = &s[colon + 3..];
    let end = rest
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(rest.len());
    Some((hex(cell), hex(&rest[..end])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_link_names_its_place_in_each_form_maps_writes() {
        for link in [
            "http://maps.google.com/?cid=8675309",
            "https://www.google.com/maps/place/Ten+Forward/data=!4m2!3m1!1s0x0:0x845fed",
            "https://www.google.com/maps/place/Ten+Forward/data=!4m2!3m1!1s0x47a1cbd595522b39:0x845fed!8m2",
            "http://maps.google.com/?q=Ten+Forward&ftid=0x47a1cbd595522b39:0x845fed",
        ] {
            assert_eq!(Linked::read(link).cid, Some(8675309), "{link}");
        }
        for link in [
            "https://www.google.com/maps/place//data=!4m2!3m1!1s0x0:0x0",
            "https://www.google.com/search?q=Holodeck+3",
            "Holodeck 3",
        ] {
            assert_eq!(Linked::read(link), Linked::default(), "{link}");
        }
    }

    #[test]
    fn a_link_puts_its_place_on_the_pin_or_near_the_cell() {
        let near = "https://www.google.com/maps/place/X/data=!4m2!3m1!1s0x47a1cbd595522b39:0x1";
        assert_eq!(
            Linked::read(near).spot(),
            Some(Spot {
                lat: 49.7,
                lon: 11.77,
                approximate: true
            })
        );
        for pin in [
            "https://www.google.com/maps/search/-12.5,130.8",
            "https://www.google.com/maps/search/-12.5,+130.8/",
        ] {
            assert_eq!(Linked::read(pin).spot(), Spot::exact(-12.5, 130.8), "{pin}");
        }
        let searched = "https://www.google.com/maps/search/raktajino,+Deep+Space+Nine";
        assert_eq!(Linked::read(searched).spot(), None);
    }

    #[test]
    fn googles_zero_zero_is_no_location() {
        let at = |lon: f64, lat: f64| {
            Spot::of_feature(&json!({"geometry": {"type": "Point", "coordinates": [lon, lat]}}))
        };
        assert_eq!(at(0.0, 0.0), None);
        assert_eq!(at(-0.1, 51.5), Spot::exact(51.5, -0.1));
        assert_eq!(Spot::of_feature(&json!({})), None);
    }
}
