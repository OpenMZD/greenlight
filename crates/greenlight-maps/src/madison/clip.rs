//! Tile-local projection and geometric clipping (Sutherland-Hodgman & Liang-Barsky) for `[0, TILE_EXTENT]`.

use crate::geo::{GeoCoord, TILE_EXTENT, TileId, geo_to_fractional_tile};

/// Project a WGS84 coordinate into unclamped tile-local floating-point space (`[0.0, TILE_EXTENT]`
/// is inside `tile`, values `< 0.0` or `> TILE_EXTENT` lie outside and must be clipped geometrically).
pub(super) fn geo_to_tile_local_f64(coord: GeoCoord, tile: TileId) -> (f64, f64) {
    let (fx, fy) = geo_to_fractional_tile(coord, tile.z);
    (
        (fx - f64::from(tile.x)) * f64::from(TILE_EXTENT),
        (fy - f64::from(tile.y)) * f64::from(TILE_EXTENT),
    )
}

#[inline]
pub(super) fn quantize_tile_local(p: (f64, f64)) -> (u16, u16) {
    let ext = f64::from(TILE_EXTENT);
    (
        p.0.round().clamp(0.0, ext) as u16,
        p.1.round().clamp(0.0, ext) as u16,
    )
}

/// Sutherland-Hodgman clip of an arbitrary polygon against `[0, TILE_EXTENT] × [0, TILE_EXTENT]`.
/// Eliminates folded tile-corner wedges / triangulation starbursts when large lakes or parks span
/// multiple slippy tiles (`#24` real-glass z=16 fix).
pub(super) fn clip_polygon_to_tile(pts: &[(f64, f64)]) -> Option<Vec<(u16, u16)>> {
    if pts.len() < 3 {
        return None;
    }
    let ext = f64::from(TILE_EXTENT);
    let mut ring: Vec<(f64, f64)> = pts.to_vec();

    // Clip against the 4 half-planes: x >= 0, x <= ext, y >= 0, y <= ext.
    for edge in 0..4u8 {
        if ring.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(ring.len() + 2);
        let inside = |p: (f64, f64)| -> bool {
            match edge {
                0 => p.0 >= 0.0,
                1 => p.0 <= ext,
                2 => p.1 >= 0.0,
                _ => p.1 <= ext,
            }
        };
        let intersect = |a: (f64, f64), b: (f64, f64)| -> (f64, f64) {
            match edge {
                0 => {
                    let denom = b.0 - a.0;
                    let t = if denom.abs() > 1e-12 {
                        (0.0 - a.0) / denom
                    } else {
                        0.0
                    };
                    (0.0, a.1 + t * (b.1 - a.1))
                }
                1 => {
                    let denom = b.0 - a.0;
                    let t = if denom.abs() > 1e-12 {
                        (ext - a.0) / denom
                    } else {
                        0.0
                    };
                    (ext, a.1 + t * (b.1 - a.1))
                }
                2 => {
                    let denom = b.1 - a.1;
                    let t = if denom.abs() > 1e-12 {
                        (0.0 - a.1) / denom
                    } else {
                        0.0
                    };
                    (a.0 + t * (b.0 - a.0), 0.0)
                }
                _ => {
                    let denom = b.1 - a.1;
                    let t = if denom.abs() > 1e-12 {
                        (ext - a.1) / denom
                    } else {
                        0.0
                    };
                    (a.0 + t * (b.0 - a.0), ext)
                }
            }
        };

        let mut prev = *ring.last().unwrap();
        let mut prev_in = inside(prev);
        for &curr in &ring {
            let curr_in = inside(curr);
            if curr_in {
                if !prev_in {
                    out.push(intersect(prev, curr));
                }
                out.push(curr);
            } else if prev_in {
                out.push(intersect(prev, curr));
            }
            prev = curr;
            prev_in = curr_in;
        }
        ring = out;
    }

    if ring.len() < 3 {
        return None;
    }
    let mut quantized: Vec<(u16, u16)> = Vec::with_capacity(ring.len());
    for p in ring {
        let q = quantize_tile_local(p);
        if quantized.last().copied() != Some(q) {
            quantized.push(q);
        }
    }
    while quantized.len() >= 2 && quantized.first() == quantized.last() {
        quantized.pop();
    }
    if quantized.len() < 3 {
        return None;
    }
    // Reject zero-area degenerate slivers clipped right onto a tile boundary
    let mut area2: i64 = 0;
    for i in 0..quantized.len() {
        let a = quantized[i];
        let b = quantized[(i + 1) % quantized.len()];
        area2 += i64::from(a.0) * i64::from(b.1) - i64::from(b.0) * i64::from(a.1);
    }
    if area2.abs() < 4 {
        return None;
    }
    Some(quantized)
}

/// Liang-Barsky clip of a single line segment against `[0, TILE_EXTENT] × [0, TILE_EXTENT]`.
fn clip_segment_to_tile(a: (f64, f64), b: (f64, f64)) -> Option<((u16, u16), (u16, u16))> {
    let ext = f64::from(TILE_EXTENT);
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;

    for (p, q) in [(-dx, a.0), (dx, ext - a.0), (-dy, a.1), (dy, ext - a.1)] {
        if p.abs() <= 1e-12 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    if t0 > t1 {
        return None;
    }
    let qa = quantize_tile_local((a.0 + t0 * dx, a.1 + t0 * dy));
    let qb = quantize_tile_local((a.0 + t1 * dx, a.1 + t1 * dy));
    if qa == qb {
        return None;
    }
    Some((qa, qb))
}

/// Clip a multi-segment polyline against `[0, TILE_EXTENT] × [0, TILE_EXTENT]`, returning one or
/// more contiguous in-tile runs with exact tile-edge entry/exit intersections (zero bent spikes!).
pub(super) fn clip_polyline_to_tile(pts: &[(f64, f64)]) -> Vec<Vec<(u16, u16)>> {
    let mut runs: Vec<Vec<(u16, u16)>> = Vec::new();
    let mut cur: Vec<(u16, u16)> = Vec::new();
    for pair in pts.windows(2) {
        if let Some((qa, qb)) = clip_segment_to_tile(pair[0], pair[1]) {
            if cur.last().copied() == Some(qa) {
                cur.push(qb);
            } else {
                if cur.len() >= 2 {
                    runs.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
                cur.push(qa);
                cur.push(qb);
            }
        } else if cur.len() >= 2 {
            runs.push(std::mem::take(&mut cur));
        } else {
            cur.clear();
        }
    }
    if cur.len() >= 2 {
        runs.push(cur);
    }
    runs
}
