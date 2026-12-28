//! Built-in Madison, WI Isthmus Offline Vector Map Fixture & Sample Route.
//!
//! Seeds `greenlight-maps` with real WGS84 Madison, WI geography around the Wisconsin State
//! Capitol Isthmus (`43.0747° N, 89.3841° W`):
//! - **Water:** Lake Mendota (north) & Lake Monona (south)
//! - **Parks:** Capitol Square, James Madison Park, Tenney Park, Law Park
//! - **Arterials:** East Washington Ave (`US-151`), John Nolen Dr causeway, University Ave,
//!   W Gorham St, E Johnson St, S Blair St, S Park St
//! - **Roads:** State St, Capitol Loop (Pinckney / Main / Carroll / Mifflin), Williamson St
//! - **Labels:** Named landmarks and arterial street labels
//!
//! Encodes cleanly into a compact multi-zoom (z14 + z15) CRC32-verified `.glmap` pack.

mod clip;
mod data;

pub use data::{MADISON_CAPITOL_COORD, madison_isthmus_sample_route};

use crate::format::{GeometryKind, MapError, MapPack, VectorFeature, VectorTile, encode_pack};
use crate::geo::{GeoCoord, TILE_EXTENT, TileId, geo_to_tile};
use crate::store::{DEFAULT_MAX_CACHED_TILES, TileStore};
use clip::{
    clip_polygon_to_tile, clip_polyline_to_tile, geo_to_tile_local_f64, quantize_tile_local,
};
use data::{GeoFeatureSpec, MADISON_FEATURES};
use std::collections::BTreeMap;

/// Build the built-in Madison, WI Isthmus multi-zoom (z14 & z15) offline [`MapPack`].
pub fn build_madison_isthmus_pack(pack_version: u64) -> MapPack {
    let mut tiles: BTreeMap<TileId, VectorTile> = BTreeMap::new();

    for zoom in [14u8, 15u8] {
        // Compute tile bounding grid covering the entire Madison Isthmus fixture.
        let sw = GeoCoord {
            lat_deg: 43.0560,
            lon_deg: -89.4120,
        };
        let ne = GeoCoord {
            lat_deg: 43.1020,
            lon_deg: -89.3540,
        };
        let t_sw = geo_to_tile(sw, zoom);
        let t_ne = geo_to_tile(ne, zoom);

        let min_x = t_sw.x.min(t_ne.x);
        let max_x = t_sw.x.max(t_ne.x);
        let min_y = t_sw.y.min(t_ne.y);
        let max_y = t_sw.y.max(t_ne.y);

        for ty in min_y..=max_y {
            for tx in min_x..=max_x {
                let tile_id = TileId {
                    z: zoom,
                    x: tx,
                    y: ty,
                };
                let features = build_tile_features(tile_id);
                if !features.is_empty() {
                    tiles.insert(
                        tile_id,
                        VectorTile {
                            id: tile_id,
                            features,
                        },
                    );
                }
            }
        }
    }

    MapPack {
        region_name: "Madison WI Isthmus".into(),
        pack_version,
        created_epoch_s: 1_765_000_000,
        tiles,
    }
}

fn spec_overlaps_tile(spec: &GeoFeatureSpec, tile_id: TileId) -> bool {
    let mut f_min_tx = u32::MAX;
    let mut f_max_tx = 0u32;
    let mut f_min_ty = u32::MAX;
    let mut f_max_ty = 0u32;

    for &(lat, lon) in spec.coords {
        let ct = geo_to_tile(
            GeoCoord {
                lat_deg: lat,
                lon_deg: lon,
            },
            tile_id.z,
        );
        f_min_tx = f_min_tx.min(ct.x);
        f_max_tx = f_max_tx.max(ct.x);
        f_min_ty = f_min_ty.min(ct.y);
        f_max_ty = f_max_ty.max(ct.y);
    }
    tile_id.x >= f_min_tx && tile_id.x <= f_max_tx && tile_id.y >= f_min_ty && tile_id.y <= f_max_ty
}

fn build_tile_features(tile_id: TileId) -> Vec<VectorFeature> {
    let ext = f64::from(TILE_EXTENT);
    let mut features = Vec::new();

    for spec in MADISON_FEATURES {
        if !spec_overlaps_tile(spec, tile_id) {
            continue;
        }

        let raw_local: Vec<(f64, f64)> = spec
            .coords
            .iter()
            .map(|&(lat, lon)| {
                geo_to_tile_local_f64(
                    GeoCoord {
                        lat_deg: lat,
                        lon_deg: lon,
                    },
                    tile_id,
                )
            })
            .collect();

        // Attach label only on the tile owning the middle vertex so multi-tile
        // features don't duplicate labels unnecessarily.
        let mid = spec.coords[spec.coords.len() / 2];
        let mid_tile = geo_to_tile(
            GeoCoord {
                lat_deg: mid.0,
                lon_deg: mid.1,
            },
            tile_id.z,
        );
        let mut label = if mid_tile == tile_id {
            spec.label
        } else {
            None
        };

        match spec.kind {
            GeometryKind::Polygon => {
                if let Some(clipped) = clip_polygon_to_tile(&raw_local)
                    && let Ok(feat) = VectorFeature::new(
                        spec.layer,
                        spec.kind,
                        spec.min_zoom,
                        spec.width_hint_px,
                        clipped,
                        label,
                    )
                {
                    features.push(feat);
                }
            }
            GeometryKind::Polyline => {
                for run in clip_polyline_to_tile(&raw_local) {
                    if let Ok(feat) = VectorFeature::new(
                        spec.layer,
                        spec.kind,
                        spec.min_zoom,
                        spec.width_hint_px,
                        run,
                        label.take(),
                    ) {
                        features.push(feat);
                    }
                }
            }
            GeometryKind::Point => {
                let pts: Vec<(u16, u16)> = raw_local
                    .iter()
                    .copied()
                    .filter(|&(x, y)| (0.0..=ext).contains(&x) && (0.0..=ext).contains(&y))
                    .map(quantize_tile_local)
                    .collect();
                if !pts.is_empty()
                    && let Ok(feat) = VectorFeature::new(
                        spec.layer,
                        spec.kind,
                        spec.min_zoom,
                        spec.width_hint_px,
                        pts,
                        label,
                    )
                {
                    features.push(feat);
                }
            }
        }
    }

    features
}

/// Encode the built-in Madison, WI Isthmus pack and load it into a verified [`TileStore`].
pub fn build_madison_isthmus_store(pack_version: u64) -> Result<TileStore, MapError> {
    let pack = build_madison_isthmus_pack(pack_version);
    let bytes = encode_pack(&pack)?;
    TileStore::from_pack_bytes(bytes, DEFAULT_MAX_CACHED_TILES)
}
