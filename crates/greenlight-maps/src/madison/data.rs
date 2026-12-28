//! Static WGS84 Madison, WI Isthmus geographic features and demo route fixture.

use crate::format::{FeatureLayer, GeometryKind};
use crate::geo::GeoCoord;
use crate::guidance::{RoutePlan, RouteStep};
use crate::hud::HudManeuver;

/// Wisconsin State Capitol dome center coordinate (Madison, WI).
pub const MADISON_CAPITOL_COORD: GeoCoord = GeoCoord {
    lat_deg: 43.0747,
    lon_deg: -89.3841,
};

pub(super) struct GeoFeatureSpec {
    pub(super) layer: FeatureLayer,
    pub(super) kind: GeometryKind,
    pub(super) min_zoom: u8,
    pub(super) width_hint_px: u8,
    pub(super) coords: &'static [(f64, f64)],
    pub(super) label: Option<&'static str>,
}

pub(super) const MADISON_FEATURES: &[GeoFeatureSpec] = &[
    // ── Water: Lake Mendota (North) & Lake Monona (South) ────────────────────
    GeoFeatureSpec {
        layer: FeatureLayer::Water,
        kind: GeometryKind::Polygon,
        min_zoom: 10,
        width_hint_px: 1,
        coords: &[
            (43.0788, -89.4120),
            (43.0784, -89.3985),
            (43.0796, -89.3875),
            (43.0835, -89.3785),
            (43.0908, -89.3705),
            (43.0970, -89.3620),
            (43.1050, -89.3620),
            (43.1050, -89.4120),
        ],
        label: Some("Lake Mendota"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Water,
        kind: GeometryKind::Polygon,
        min_zoom: 10,
        width_hint_px: 1,
        coords: &[
            (43.0698, -89.3920),
            (43.0706, -89.3818),
            (43.0736, -89.3748),
            (43.0785, -89.3640),
            (43.0812, -89.3540),
            (43.0540, -89.3540),
            (43.0540, -89.3920),
        ],
        label: Some("Lake Monona"),
    },
    // ── Parks ────────────────────────────────────────────────────────────────
    GeoFeatureSpec {
        layer: FeatureLayer::Park,
        kind: GeometryKind::Polygon,
        min_zoom: 12,
        width_hint_px: 1,
        coords: &[
            (43.0758, -89.3841),
            (43.0747, -89.3826),
            (43.0736, -89.3841),
            (43.0747, -89.3856),
        ],
        label: Some("Capitol Square"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Park,
        kind: GeometryKind::Polygon,
        min_zoom: 13,
        width_hint_px: 1,
        coords: &[
            (43.0815, -89.3832),
            (43.0825, -89.3806),
            (43.0806, -89.3796),
            (43.0799, -89.3819),
        ],
        label: Some("James Madison Park"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Park,
        kind: GeometryKind::Polygon,
        min_zoom: 13,
        width_hint_px: 1,
        coords: &[
            (43.0925, -89.3712),
            (43.0938, -89.3665),
            (43.0905, -89.3652),
            (43.0894, -89.3698),
        ],
        label: Some("Tenney Park"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Park,
        kind: GeometryKind::Polygon,
        min_zoom: 13,
        width_hint_px: 1,
        coords: &[
            (43.0715, -89.3815),
            (43.0732, -89.3774),
            (43.0722, -89.3765),
            (43.0706, -89.3808),
        ],
        label: Some("Law Park"),
    },
    // ── Major Arterials ──────────────────────────────────────────────────────
    GeoFeatureSpec {
        layer: FeatureLayer::Arterial,
        kind: GeometryKind::Polyline,
        min_zoom: 11,
        width_hint_px: 5,
        coords: &[
            (43.0757, -89.3828),
            (43.0764, -89.3798),
            (43.0792, -89.3755),
            (43.0826, -89.3704),
            (43.0875, -89.3630),
            (43.0920, -89.3560),
        ],
        label: Some("E Washington Ave"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Arterial,
        kind: GeometryKind::Polyline,
        min_zoom: 11,
        width_hint_px: 5,
        coords: &[
            (43.0588, -89.3762),
            (43.0638, -89.3778),
            (43.0686, -89.3794),
            (43.0714, -89.3795),
            (43.0731, -89.3775),
        ],
        label: Some("John Nolen Dr"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Arterial,
        kind: GeometryKind::Polyline,
        min_zoom: 11,
        width_hint_px: 4,
        coords: &[
            (43.0748, -89.3872),
            (43.0740, -89.3945),
            (43.0735, -89.4015),
            (43.0736, -89.4105),
        ],
        label: Some("University Ave"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Arterial,
        kind: GeometryKind::Polyline,
        min_zoom: 12,
        width_hint_px: 4,
        coords: &[
            (43.0753, -89.3935),
            (43.0772, -89.3878),
            (43.0796, -89.3825),
            (43.0836, -89.3758),
            (43.0882, -89.3688),
        ],
        label: Some("E Gorham St"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Arterial,
        kind: GeometryKind::Polyline,
        min_zoom: 12,
        width_hint_px: 4,
        coords: &[
            (43.0742, -89.3935),
            (43.0762, -89.3872),
            (43.0785, -89.3818),
            (43.0825, -89.3748),
            (43.0870, -89.3676),
        ],
        label: Some("E Johnson St"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Arterial,
        kind: GeometryKind::Polyline,
        min_zoom: 12,
        width_hint_px: 4,
        coords: &[
            (43.0731, -89.3775),
            (43.0748, -89.3787),
            (43.0764, -89.3798),
            (43.0788, -89.3815),
        ],
        label: Some("S Blair St"),
    },
    // ── Local Isthmus Streets ────────────────────────────────────────────────
    GeoFeatureSpec {
        layer: FeatureLayer::Road,
        kind: GeometryKind::Polyline,
        min_zoom: 13,
        width_hint_px: 3,
        coords: &[
            (43.0747, -89.3858),
            (43.0748, -89.3905),
            (43.0749, -89.3955),
            (43.0749, -89.3992),
        ],
        label: Some("State St"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Road,
        kind: GeometryKind::Polyline,
        min_zoom: 13,
        width_hint_px: 3,
        coords: &[
            (43.0761, -89.3841),
            (43.0747, -89.3822),
            (43.0733, -89.3841),
            (43.0747, -89.3860),
            (43.0761, -89.3841),
        ],
        label: Some("N Pinckney St"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Road,
        kind: GeometryKind::Polyline,
        min_zoom: 13,
        width_hint_px: 3,
        coords: &[
            (43.0734, -89.3772),
            (43.0755, -89.3730),
            (43.0785, -89.3672),
            (43.0812, -89.3618),
        ],
        label: Some("Williamson St"),
    },
    // ── Point Landmark Labels ────────────────────────────────────────────────
    GeoFeatureSpec {
        layer: FeatureLayer::Label,
        kind: GeometryKind::Point,
        min_zoom: 12,
        width_hint_px: 1,
        coords: &[(43.0754, -89.4038)],
        label: Some("UW-Madison"),
    },
    GeoFeatureSpec {
        layer: FeatureLayer::Label,
        kind: GeometryKind::Point,
        min_zoom: 13,
        width_hint_px: 1,
        coords: &[(43.0717, -89.3802)],
        label: Some("Monona Terrace"),
    },
];

/// Realistic multi-maneuver Madison Isthmus route:
/// John Nolen Dr -> S Blair St -> E Washington Ave -> N Pinckney St -> Wisconsin State Capitol.
pub fn madison_isthmus_sample_route() -> RoutePlan {
    let coords = [
        (43.0610, -89.3769), // 0: John Nolen Dr south causeway
        (43.0650, -89.3782), // 1: John Nolen Dr mid-Monona
        (43.0695, -89.3794), // 2: John Nolen Dr approach to Law Park
        (43.0731, -89.3775), // 3: Turn Left onto S Blair St (~1,350 m)
        (43.0748, -89.3787), // 4: S Blair St mid-block
        (43.0764, -89.3798), // 5: Turn Left onto E Washington Ave (~415 m)
        (43.0757, -89.3828), // 6: Turn Right onto N Pinckney St (~255 m)
        (43.0761, -89.3841), // 7: Arrive at Wisconsin State Capitol (~115 m)
    ];

    let polyline: Vec<GeoCoord> = coords
        .iter()
        .map(|&(lat, lon)| GeoCoord {
            lat_deg: lat,
            lon_deg: lon,
        })
        .collect();

    let steps = vec![
        RouteStep {
            maneuver: HudManeuver::Left,
            road_name: "S Blair St".into(),
            target_coord: polyline[3],
            polyline_end_idx: 3,
            speed_limit_kph: Some(70),
        },
        RouteStep {
            maneuver: HudManeuver::Left,
            road_name: "E Washington Ave".into(),
            target_coord: polyline[5],
            polyline_end_idx: 5,
            speed_limit_kph: Some(40),
        },
        RouteStep {
            maneuver: HudManeuver::Right,
            road_name: "N Pinckney St".into(),
            target_coord: polyline[6],
            polyline_end_idx: 6,
            speed_limit_kph: Some(40),
        },
        RouteStep {
            maneuver: HudManeuver::Arrive,
            road_name: "Wisconsin State Capitol".into(),
            target_coord: polyline[7],
            polyline_end_idx: 7,
            speed_limit_kph: Some(30),
        },
    ];

    RoutePlan::new(
        "madison-isthmus-demo",
        "Wisconsin State Capitol",
        polyline,
        steps,
    )
    .expect("static Madison Isthmus route fixture is always valid")
}
