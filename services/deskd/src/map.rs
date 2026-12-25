//! The desk's maps as data (spec 022): the fleet, and one station.
//!
//! The outline is the bundled Natural Earth one ([`crate::europe`]), so a map
//! costs no tile server and no third party (SR-153). It is projected
//! equirectangularly with the longitude scaled by the cosine of the view's
//! middle latitude, which is true enough at the scale of a country and needs no
//! float: every coordinate is a whole hundredth of a degree, every cosine a
//! whole thousandth. The desk draws what is sent and projects nothing.

use core::fmt::Write as _;

use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::Serialize;

use crate::europe::RINGS;

/// The view's width in units; its height follows the projection.
const WIDTH: i64 = 1000;

/// `cos(φ)` in thousandths for whole degrees 0–90.
const COS: [i64; 91] = [
    1000, 1000, 999, 999, 998, 996, 995, 993, 990, 988, 985, 982, 978, 974, 970, 966, 961, 956,
    951, 946, 940, 934, 927, 921, 914, 906, 899, 891, 883, 875, 866, 857, 848, 839, 829, 819, 809,
    799, 788, 777, 766, 755, 743, 731, 719, 707, 695, 682, 669, 656, 643, 629, 616, 602, 588, 574,
    559, 545, 530, 515, 500, 485, 469, 454, 438, 423, 407, 391, 375, 358, 342, 326, 309, 292, 276,
    259, 242, 225, 208, 191, 174, 156, 139, 122, 105, 87, 70, 52, 35, 17, 0,
];

/// Decimal degrees as whole hundredths, rounded down; `None` for text that is
/// not a number.
#[must_use]
pub fn hundredths(text: &str) -> Option<i64> {
    use rust_decimal::prelude::ToPrimitive as _;
    let degrees: Decimal = text.trim().parse().ok()?;
    (degrees * Decimal::ONE_HUNDRED).floor().to_i64()
}

/// A rectangle of the earth in hundredths of a degree, and how it is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    west: i64,
    south: i64,
    east: i64,
    north: i64,
    height: i64,
}

impl View {
    /// The smallest view holding `points`, widened by a margin and to an
    /// aspect a page can hold, and at least `span` hundredths tall.
    fn fit(points: &[(i64, i64)], span: i64) -> Option<Self> {
        let (mut west, mut east) = extent(points.iter().map(|p| p.0))?;
        let (mut south, mut north) = extent(points.iter().map(|p| p.1))?;
        let grow = |lo: &mut i64, hi: &mut i64, to: i64| {
            let more = (to - (*hi - *lo)).max(0);
            *lo -= more / 2;
            *hi += more - more / 2;
        };
        grow(&mut south, &mut north, span);
        let margin = (north - south) / 8;
        south -= margin;
        north += margin;
        let k = cos(i64::midpoint(south, north));
        let margin = (east - west) / 8;
        west -= margin;
        east += margin;
        // Always 2:1, as wide as the column and half as tall, so the page
        // never letterboxes it: whichever side is short grows.
        let tall = (north - south) * 1000;
        let wide = (east - west) * k;
        if wide < tall * 2 {
            grow(&mut west, &mut east, tall * 2 / k + 1);
        } else {
            grow(&mut south, &mut north, wide / 2000 + 1);
        }
        let k = cos(i64::midpoint(south, north));
        let height = (north - south) * 1000 * WIDTH / ((east - west) * k).max(1);
        Some(Self {
            west,
            south,
            east,
            north,
            height: height.max(1),
        })
    }

    fn x(&self, lon: i64) -> i64 {
        (lon - self.west) * WIDTH / (self.east - self.west).max(1)
    }

    fn y(&self, lat: i64) -> i64 {
        (self.north - lat) * self.height / (self.north - self.south).max(1)
    }

    /// The outline inside this view: rings that miss it are left out, and
    /// every other ring is clipped to it — so the fill is exact at the edges,
    /// nothing is drawn past the frame, and Russia's coast costs nothing on a
    /// map of Bavaria.
    fn land(&self) -> String {
        let mut path = String::new();
        for (_, ring) in RINGS {
            let points: Vec<(i64, i64)> = ring
                .iter()
                .map(|&(lon, lat)| (i64::from(lon), i64::from(lat)))
                .collect();
            let clipped = clip(&points, (self.west, self.south, self.east, self.north));
            let mut last: Option<(i64, i64)> = None;
            let mut drawn = 0;
            for (lon, lat) in clipped {
                let at = (self.x(lon), self.y(lat));
                match last {
                    None => {
                        let _ = write!(path, "M{} {}", at.0, at.1);
                    }
                    Some(prev) if prev == at => continue,
                    Some(prev) => {
                        let _ = write!(path, "l{} {}", at.0 - prev.0, at.1 - prev.1);
                    }
                }
                last = Some(at);
                drawn += 1;
            }
            if drawn > 2 {
                path.push('z');
            }
        }
        path
    }

    fn map(&self, points: Vec<MapPoint>, cells: Vec<MapCell>) -> Map {
        Map {
            width: WIDTH,
            height: self.height,
            land: self.land(),
            points,
            cells,
        }
    }
}

/// A ring clipped to a box `(west, south, east, north)`, one edge of the box
/// at a time (Sutherland–Hodgman), in whole hundredths: a ring outside the box
/// comes back empty, one inside comes back as it was.
fn clip(ring: &[(i64, i64)], (west, south, east, north): (i64, i64, i64, i64)) -> Vec<(i64, i64)> {
    // Each edge: whether a point is inside it, and where a segment crosses it.
    type Inside = fn((i64, i64), i64) -> bool;
    type Cross = fn((i64, i64), (i64, i64), i64) -> (i64, i64);
    let at_x: Cross = |a, b, x| (x, a.1 + (b.1 - a.1) * (x - a.0) / (b.0 - a.0));
    let at_y: Cross = |a, b, y| (a.0 + (b.0 - a.0) * (y - a.1) / (b.1 - a.1), y);
    let edges: [(Inside, Cross, i64); 4] = [
        (|p, x| p.0 >= x, at_x, west),
        (|p, x| p.0 <= x, at_x, east),
        (|p, y| p.1 >= y, at_y, south),
        (|p, y| p.1 <= y, at_y, north),
    ];
    let mut points = ring.to_vec();
    for (inside, cross, line) in edges {
        let Some(&last) = points.last() else {
            break;
        };
        let mut out = Vec::with_capacity(points.len());
        let mut prev = last;
        for &point in &points {
            match (inside(prev, line), inside(point, line)) {
                (true, true) => out.push(point),
                (true, false) => out.push(cross(prev, point, line)),
                (false, true) => {
                    out.push(cross(prev, point, line));
                    out.push(point);
                }
                (false, false) => {}
            }
            prev = point;
        }
        points = out;
    }
    points
}

fn cos(lat: i64) -> i64 {
    let degrees = (lat.abs() / 100).min(90);
    COS[usize::try_from(degrees).unwrap_or(90)]
}

fn extent(values: impl Iterator<Item = i64>) -> Option<(i64, i64)> {
    values.fold(None, |range, v| {
        Some(range.map_or((v, v), |(lo, hi): (i64, i64)| (lo.min(v), hi.max(v))))
    })
}

/// A map of the desk: the outline and what lies on it, in one plane of
/// 1000 by `height` units.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Map {
    /// Its width.
    pub width: i64,
    /// Its height.
    pub height: i64,
    /// The outline, as an SVG path.
    pub land: String,
    /// A dot per station; a silent one last, so it is never hidden.
    pub points: Vec<MapPoint>,
    /// Or a grid of the occupied cells.
    pub cells: Vec<MapCell>,
}

/// One station.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct MapPoint {
    /// Its identity.
    pub identity: String,
    /// `online`, `offline`, `unknown`.
    pub presence: String,
    /// Where.
    pub x: i64,
    /// Where.
    pub y: i64,
}

/// One cell.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct MapCell {
    /// `west,south,east,north`, as the search takes it.
    pub area: String,
    /// Its middle.
    pub x: i64,
    /// Its middle.
    pub y: i64,
    /// Stations inside.
    pub stations: u64,
    /// Of them, silent.
    pub silent: u64,
}

/// The fleet map: a dot per station, or a grid. `None` when nothing has
/// coordinates to draw.
#[must_use]
pub fn fleet(drawn: &crate::stations::Drawn) -> Option<Map> {
    let dots: Vec<_> = drawn
        .points
        .iter()
        .filter_map(|dot| Some((dot, hundredths(&dot.longitude)?, hundredths(&dot.latitude)?)))
        .collect();
    let cells: Vec<_> = drawn
        .cells
        .iter()
        .filter_map(|cell| {
            let [west, south, east, north] =
                [&cell.west, &cell.south, &cell.east, &cell.north].map(|edge| hundredths(edge));
            Some((cell, (west?, south?), (east?, north?)))
        })
        .collect();
    let corners: Vec<_> = dots
        .iter()
        .map(|(_, lon, lat)| (*lon, *lat))
        .chain(cells.iter().flat_map(|(_, low, high)| [*low, *high]))
        .collect();
    let view = View::fit(&corners, 500)?;
    let mut points: Vec<_> = dots
        .into_iter()
        .map(|(dot, lon, lat)| MapPoint {
            identity: dot.identity.clone(),
            presence: dot.presence.clone(),
            x: view.x(lon),
            y: view.y(lat),
        })
        .collect();
    points.sort_by_key(|point| point.presence == "offline");
    let cells = cells
        .into_iter()
        .map(|(cell, low, high)| MapCell {
            area: format!("{},{},{},{}", cell.west, cell.south, cell.east, cell.north),
            x: view.x(i64::midpoint(low.0, high.0)),
            y: view.y(i64::midpoint(low.1, high.1)),
            stations: cell.stations,
            silent: cell.silent,
        })
        .collect();
    Some(view.map(points, cells))
}

/// One station's locator: the outline around it, and where it is.
#[must_use]
pub fn locator(identity: &str, presence: &str, lon: i64, lat: i64) -> Option<Map> {
    let view = View::fit(&[(lon, lat)], 300)?;
    let point = MapPoint {
        identity: identity.to_owned(),
        presence: presence.to_owned(),
        x: view.x(lon),
        y: view.y(lat),
    };
    Some(view.map(vec![point], Vec::new()))
}

/// Where a station's coordinates lie, against the country it is registered in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lies {
    /// Inside, or within [`TOLERANCE`] of, the country's outline.
    Inside,
    /// Farther than that — and whether the swapped pair would be inside.
    Outside {
        /// Latitude and longitude, exchanged, land in the country.
        swapped: bool,
    },
    /// The outline does not hold that country, so nothing is said.
    Unknown,
}

/// How far outside its country's simplified outline a point may lie before
/// the card says so: a degree. The outline leaves out small islands and is
/// simplified by 0.08°; the defects worth a warning — latitude and longitude
/// swapped, a sign lost, a decimal point moved — are hundreds of kilometres
/// off, and a warning that is wrong once is ignored after (spec 022).
pub const TOLERANCE: i64 = 100;

/// Where `(lon, lat)` lies against `country`'s outline.
#[must_use]
pub fn lies(country: &str, lon: i64, lat: i64) -> Lies {
    let rings: Vec<&[(i16, i16)]> = RINGS
        .iter()
        .filter(|(code, _)| code.eq_ignore_ascii_case(country))
        .map(|(_, ring)| *ring)
        .collect();
    if rings.is_empty() {
        return Lies::Unknown;
    }
    let near = |lon: i64, lat: i64| {
        rings
            .iter()
            .any(|ring| inside(ring, lon, lat) || within(ring, lon, lat, TOLERANCE))
    };
    if near(lon, lat) {
        Lies::Inside
    } else {
        Lies::Outside {
            swapped: near(lat, lon),
        }
    }
}

/// Even-odd ray casting, in whole hundredths.
fn inside(ring: &[(i16, i16)], x: i64, y: i64) -> bool {
    let mut odd = false;
    let mut j = ring.len() - 1;
    for i in 0..ring.len() {
        let (xi, yi) = (i64::from(ring[i].0), i64::from(ring[i].1));
        let (xj, yj) = (i64::from(ring[j].0), i64::from(ring[j].1));
        if (yi > y) != (yj > y)
            && (x - xi) * (yj - yi) * (yj - yi).signum() < (xj - xi) * (y - yi) * (yj - yi).signum()
        {
            odd = !odd;
        }
        j = i;
    }
    odd
}

/// Whether a point lies within `limit` of a ring's edge.
fn within(ring: &[(i16, i16)], x: i64, y: i64, limit: i64) -> bool {
    let limit2 = i128::from(limit * limit);
    ring.windows(2).any(|pair| {
        let (ax, ay) = (i128::from(pair[0].0), i128::from(pair[0].1));
        let (bx, by) = (i128::from(pair[1].0), i128::from(pair[1].1));
        let (px, py) = (i128::from(x), i128::from(y));
        let (abx, aby) = (bx - ax, by - ay);
        let (apx, apy) = (px - ax, py - ay);
        let length2 = abx * abx + aby * aby;
        let dot = apx * abx + apy * aby;
        if dot <= 0 || length2 == 0 {
            apx * apx + apy * apy <= limit2
        } else if dot >= length2 {
            let (bpx, bpy) = (px - bx, py - by);
            bpx * bpx + bpy * bpy <= limit2
        } else {
            let cross = apx * aby - apy * abx;
            cross * cross <= limit2 * length2
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_become_whole_hundredths() {
        assert_eq!(hundredths("50.775346"), Some(5077));
        assert_eq!(
            hundredths("-8.611"),
            Some(-862),
            "rounded down, not toward zero"
        );
        assert_eq!(hundredths("north"), None);
    }

    #[test]
    fn a_station_in_its_country_is_inside() {
        // Aachen, Berlin, Munich, Hamburg.
        for (lon, lat) in [(608, 5077), (1338, 5253), (1157, 4813), (999, 5355)] {
            assert_eq!(lies("DE", lon, lat), Lies::Inside, "{lon},{lat}");
        }
        assert_eq!(lies("de", 1338, 5253), Lies::Inside, "case does not matter");
    }

    #[test]
    fn swapped_coordinates_are_named_as_swapped() {
        // Frankfurt is 8.68° E 50.11° N; entered the other way round it lies
        // in the Indian Ocean off Somalia.
        assert_eq!(lies("DE", 5011, 868), Lies::Outside { swapped: true });
        // A lost sign puts Lisbon in the sea south of Sardinia: outside, and
        // not a swap.
        assert_eq!(lies("PT", 914, 3872), Lies::Outside { swapped: false });
    }

    #[test]
    fn a_station_near_a_border_or_on_an_island_is_not_warned_about() {
        // Görlitz on the Neisse, Kehl across from Strasbourg, Sylt and
        // Helgoland, which the outline leaves out.
        for (lon, lat) in [(1499, 5115), (781, 4857), (831, 5490), (788, 5418)] {
            assert_eq!(lies("DE", lon, lat), Lies::Inside, "{lon},{lat}");
        }
    }

    #[test]
    fn a_country_the_outline_does_not_hold_is_not_judged() {
        assert_eq!(lies("US", -7400, 4070), Lies::Unknown);
    }

    fn drawn(points: &serde_json::Value, cells: &serde_json::Value) -> crate::stations::Drawn {
        serde_json::from_value(serde_json::json!({ "points": points, "cells": cells })).unwrap()
    }

    #[test]
    fn a_silent_station_is_drawn_last_and_one_without_a_place_is_left_out() {
        let dot = |identity: &str, presence: &str, latitude: &str| {
            serde_json::json!({"identity": identity, "latitude": latitude, "longitude": "6.08",
                "presence": presence})
        };
        let map = fleet(&drawn(
            &serde_json::json!([
                dot("quiet", "offline", "50.77"),
                dot("nowhere", "online", "north"),
                dot("well", "online", "51.20")
            ]),
            &serde_json::json!([]),
        ))
        .unwrap();
        let order: Vec<_> = map.points.iter().map(|p| p.identity.as_str()).collect();
        assert_eq!(order, ["well", "quiet"]);
        assert!(map.points[0].y < map.points[1].y, "north is up");
        assert!(fleet(&drawn(&serde_json::json!([]), &serde_json::json!([]))).is_none());
    }

    #[test]
    fn a_cell_keeps_the_area_the_search_takes() {
        let map = fleet(&drawn(
            &serde_json::json!([]),
            &serde_json::json!([{"west": "6", "south": "48", "east": "7", "north": "49",
                "stations": 120, "silent": 3}]),
        ))
        .unwrap();
        assert_eq!(map.cells[0].area, "6,48,7,49");
        assert!((0..=map.width).contains(&map.cells[0].x));
    }

    #[test]
    fn a_ring_is_clipped_to_the_box_and_nothing_crosses_it() {
        let square = [(0, 0), (100, 0), (100, 100), (0, 100)];
        assert_eq!(
            clip(&square, (-10, -10, 200, 200)),
            square,
            "inside, unchanged"
        );
        assert!(
            clip(&square, (200, 200, 300, 300)).is_empty(),
            "outside, gone"
        );
        let half = clip(&square, (50, -10, 200, 200));
        assert!(half.iter().all(|p| p.0 >= 50), "{half:?}");
        assert!(
            half.contains(&(50, 0)) && half.contains(&(50, 100)),
            "{half:?}"
        );
    }

    #[test]
    fn a_map_of_germany_draws_germany_and_little_else() {
        let map = locator("CP-1", "online", 1000, 5100).unwrap();
        assert!(map.land.starts_with('M') && map.land.len() < 20_000);
        assert!(
            (495..=505).contains(&map.height),
            "two to one: {}",
            map.height
        );
    }
}
