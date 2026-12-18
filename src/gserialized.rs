use std::fmt;

use crate::coord::{TransformKind, apply, apply_pair};

pub const FLAG_Z: u8 = 0x01;
pub const FLAG_M: u8 = 0x02;
pub const FLAG_BBOX: u8 = 0x04;
pub const FLAG_GEODETIC: u8 = 0x08;
pub const G2FLAG_EXTENDED: u8 = 0x10;
pub const G2FLAG_VER_0: u8 = 0x40;
pub const G2FLAG_RESERVED2: u8 = 0x80;

const SRID_UNKNOWN: i32 = 0;
const SRID_MAXIMUM: i32 = 999_999;
const SRID_USER_MAXIMUM: i32 = 998_999;

const POINTTYPE: u32 = 1;
const LINETYPE: u32 = 2;
const POLYGONTYPE: u32 = 3;
const MULTIPOINTTYPE: u32 = 4;
const MULTILINETYPE: u32 = 5;
const MULTIPOLYGONTYPE: u32 = 6;
const COLLECTIONTYPE: u32 = 7;
const CIRCSTRINGTYPE: u32 = 8;
const COMPOUNDTYPE: u32 = 9;
const CURVEPOLYTYPE: u32 = 10;
const MULTICURVETYPE: u32 = 11;
const MULTISURFACETYPE: u32 = 12;
const POLYHEDRALSURFACETYPE: u32 = 13;
const TRIANGLETYPE: u32 = 14;
const TINTYPE: u32 = 15;
const NURBSCURVETYPE: u32 = 16;

const EPSILON_SQLMM: f64 = 1e-8;
const MAX_RECURSION_DEPTH: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformOutcome {
    Done,
    RefreshBBoxViaPostgis,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GSerializedError {
    Truncated,
    UnsupportedHeader(u8),
    UnsupportedType(u32),
    RecursionLimitExceeded,
    TrailingData(usize),
}

impl fmt::Display for GSerializedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "truncated GSERIALIZED geometry"),
            Self::UnsupportedHeader(flags) => {
                write!(f, "unsupported GSERIALIZED header flags: 0x{flags:02x}")
            }
            Self::UnsupportedType(gtype) => {
                write!(f, "unsupported GSERIALIZED geometry type: {gtype}")
            }
            Self::RecursionLimitExceeded => {
                write!(f, "GSERIALIZED geometry nesting exceeds limit")
            }
            Self::TrailingData(n) => write!(f, "GSERIALIZED geometry has {n} trailing bytes"),
        }
    }
}

impl std::error::Error for GSerializedError {}

#[inline(always)]
pub fn clamp_srid(srid: i32) -> i32 {
    if srid <= 0 {
        SRID_UNKNOWN
    } else if srid > SRID_MAXIMUM {
        SRID_USER_MAXIMUM + 1 + (srid % (SRID_MAXIMUM - SRID_USER_MAXIMUM - 1))
    } else {
        srid
    }
}

/// Reads the 21-bit signed SRID from the 3-byte SRID field starting at `srid_bytes`
/// (i.e. byte offset 4 of a 4-byte-header GSERIALIZED or offset 0 of a varlena payload).
#[inline(always)]
pub fn read_srid_from_payload(payload: &[u8]) -> Result<i32, GSerializedError> {
    if payload.len() < 4 {
        return Err(GSerializedError::Truncated);
    }
    Ok(read_srid_3bytes(payload[0], payload[1], payload[2]))
}

#[inline(always)]
pub fn read_srid_3bytes(b0: u8, b1: u8, b2: u8) -> i32 {
    let mut srid = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
    srid &= 0x001F_FFFF;
    if (srid & 0x0010_0000) != 0 {
        srid |= 0xFFE0_0000;
    }
    if srid == 0 {
        SRID_UNKNOWN
    } else {
        srid as i32
    }
}

#[inline(always)]
pub fn encode_srid_3bytes(srid: i32) -> [u8; 3] {
    let clamped = clamp_srid(srid) as u32;
    [
        ((clamped & 0x001F_0000) >> 16) as u8,
        ((clamped & 0x0000_FF00) >> 8) as u8,
        (clamped & 0x0000_00FF) as u8,
    ]
}

#[inline(always)]
pub fn write_srid_in_gserialized(buf: &mut [u8], srid: i32) -> Result<(), GSerializedError> {
    if buf.len() < 8 {
        return Err(GSerializedError::Truncated);
    }
    let bytes = encode_srid_3bytes(srid);
    buf[4] = bytes[0];
    buf[5] = bytes[1];
    buf[6] = bytes[2];
    Ok(())
}

#[inline(always)]
pub fn read_srid_in_gserialized(buf: &[u8]) -> Result<i32, GSerializedError> {
    if buf.len() < 8 {
        return Err(GSerializedError::Truncated);
    }
    Ok(read_srid_3bytes(buf[4], buf[5], buf[6]))
}

/// Checks whether a varlena payload (bytes immediately after the 1B or 4B PostgreSQL
/// varlena header, starting at `srid[0..3], gflags, ...`) is a non-bbox, Cartesian,
/// non-extended POINT (empty or 1-point, 2D/Z/M/ZM).
///
/// Returns `Some((flags, npoints, ndims))` when the fast point path applies.
#[inline(always)]
pub fn inspect_fast_point_payload(payload: &[u8]) -> Option<(u8, u32, usize)> {
    if payload.len() < 12 {
        return None;
    }
    let flags = payload[3];
    if (flags & !(FLAG_Z | FLAG_M | G2FLAG_VER_0)) != 0 {
        return None;
    }
    let gtype = u32::from_ne_bytes([payload[4], payload[5], payload[6], payload[7]]);
    if gtype != POINTTYPE {
        return None;
    }
    let npoints = u32::from_ne_bytes([payload[8], payload[9], payload[10], payload[11]]);
    let ndims = 2usize + (flags & FLAG_Z) as usize + ((flags & FLAG_M) >> 1) as usize;
    if npoints == 0 {
        if payload.len() == 12 {
            return Some((flags, 0, ndims));
        }
        return None;
    }
    if npoints == 1 && payload.len() == 12 + ndims * 8 {
        return Some((flags, 1, ndims));
    }
    None
}

/// Writes a transformed fast-path POINT payload into `dst_payload` (starting at byte 4
/// of a freshly allocated 4-byte-header GSERIALIZED buffer).
#[inline(always)]
pub fn transform_fast_point_payload_into(
    src_payload: &[u8],
    dst_payload: &mut [u8],
    flags: u8,
    npoints: u32,
    ndims: usize,
    kind: TransformKind,
    dst_srid: i32,
) {
    debug_assert_eq!(src_payload.len(), dst_payload.len());
    let srid_bytes = encode_srid_3bytes(dst_srid);
    dst_payload[0] = srid_bytes[0];
    dst_payload[1] = srid_bytes[1];
    dst_payload[2] = srid_bytes[2];
    dst_payload[3] = flags;
    dst_payload[4..8].copy_from_slice(&POINTTYPE.to_ne_bytes());
    dst_payload[8..12].copy_from_slice(&npoints.to_ne_bytes());

    if npoints == 1 {
        let x = read_f64_ne(src_payload, 12);
        let y = read_f64_ne(src_payload, 20);
        let (out_lat, out_lng) = apply(kind, y, x);
        write_f64_ne(dst_payload, 12, out_lng);
        write_f64_ne(dst_payload, 20, out_lat);
        if ndims > 2 {
            dst_payload[28..12 + ndims * 8].copy_from_slice(&src_payload[28..12 + ndims * 8]);
        }
    }
}

/// Transforms an already-owned, 4-byte-header fast-path POINT payload in place
/// (`payload` starts at byte 4 of the GSERIALIZED buffer).
#[inline(always)]
pub fn transform_fast_point_payload_in_place(
    payload: &mut [u8],
    npoints: u32,
    kind: TransformKind,
    dst_srid: i32,
) {
    let srid_bytes = encode_srid_3bytes(dst_srid);
    payload[0] = srid_bytes[0];
    payload[1] = srid_bytes[1];
    payload[2] = srid_bytes[2];
    if npoints == 1 {
        let x = read_f64_ne(payload, 12);
        let y = read_f64_ne(payload, 20);
        let (out_lat, out_lng) = apply(kind, y, x);
        write_f64_ne(payload, 12, out_lng);
        write_f64_ne(payload, 20, out_lat);
    }
}

#[inline(always)]
fn read_u32_ne(buf: &[u8], offset: usize) -> Result<u32, GSerializedError> {
    if buf.len().saturating_sub(offset) < 4 {
        return Err(GSerializedError::Truncated);
    }
    Ok(u32::from_ne_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ]))
}

#[inline(always)]
fn read_f64_ne(buf: &[u8], offset: usize) -> f64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&buf[offset..offset + 8]);
    f64::from_ne_bytes(raw)
}

#[inline(always)]
fn write_f64_ne(buf: &mut [u8], offset: usize, val: f64) {
    buf[offset..offset + 8].copy_from_slice(&val.to_ne_bytes());
}

#[inline(always)]
fn write_f32_ne(buf: &mut [u8], offset: usize, val: f32) {
    buf[offset..offset + 4].copy_from_slice(&val.to_ne_bytes());
}

#[inline]
fn next_float_down(d: f64) -> f32 {
    if d > f32::MAX as f64 {
        return f32::MAX;
    }
    if d <= -(f32::MAX as f64) {
        return -f32::MAX;
    }
    let result = d as f32;
    if (result as f64) <= d {
        result
    } else {
        result.next_down()
    }
}

#[inline]
fn next_float_up(d: f64) -> f32 {
    if d >= f32::MAX as f64 {
        return f32::MAX;
    }
    if d < -(f32::MAX as f64) {
        return -f32::MAX;
    }
    let result = d as f32;
    if (result as f64) >= d {
        result
    } else {
        result.next_up()
    }
}

#[derive(Clone, Copy)]
struct BBox2D {
    has_bounds: bool,
    xmin: f64,
    xmax: f64,
    ymin: f64,
    ymax: f64,
}

impl BBox2D {
    #[inline(always)]
    fn empty() -> Self {
        Self {
            has_bounds: false,
            xmin: f64::INFINITY,
            xmax: f64::NEG_INFINITY,
            ymin: f64::INFINITY,
            ymax: f64::NEG_INFINITY,
        }
    }

    #[inline(always)]
    fn expand_point(&mut self, x: f64, y: f64) {
        if !x.is_nan() && !y.is_nan() {
            if !self.has_bounds {
                self.xmin = x;
                self.xmax = x;
                self.ymin = y;
                self.ymax = y;
                self.has_bounds = true;
            } else {
                if x < self.xmin {
                    self.xmin = x;
                }
                if x > self.xmax {
                    self.xmax = x;
                }
                if y < self.ymin {
                    self.ymin = y;
                }
                if y > self.ymax {
                    self.ymax = y;
                }
            }
        }
    }

    #[inline(always)]
    fn expand_rect(&mut self, xmin: f64, xmax: f64, ymin: f64, ymax: f64) {
        self.expand_point(xmin, ymin);
        self.expand_point(xmax, ymax);
    }
}

#[inline]
fn segment_side(p1x: f64, p1y: f64, p2x: f64, p2y: f64, qx: f64, qy: f64) -> i32 {
    let side = (qx - p1x) * (p2y - p1y) - (p2x - p1x) * (qy - p1y);
    if side > 0.0 {
        1
    } else if side < 0.0 {
        -1
    } else {
        0
    }
}

fn arc_center(
    p1x: f64,
    p1y: f64,
    p2x: f64,
    p2y: f64,
    p3x: f64,
    p3y: f64,
) -> Option<(f64, f64, f64)> {
    if (p1x - p3x).abs() < EPSILON_SQLMM && (p1y - p3y).abs() < EPSILON_SQLMM {
        let cx = p1x + (p2x - p1x) * 0.5;
        let cy = p1y + (p2y - p1y) * 0.5;
        let dx = cx - p1x;
        let dy = cy - p1y;
        return Some((cx, cy, (dx * dx + dy * dy).sqrt()));
    }

    let dx21 = p2x - p1x;
    let dy21 = p2y - p1y;
    let dx31 = p3x - p1x;
    let dy31 = p3y - p1y;
    let h21 = dx21 * dx21 + dy21 * dy21;
    let h31 = dx31 * dx31 + dy31 * dy31;
    let denom = 2.0 * (dx21 * dy31 - dx31 * dy21);
    if denom.abs() < EPSILON_SQLMM {
        return None;
    }
    let cx = p1x + (h21 * dy31 - h31 * dy21) / denom;
    let cy = p1y - (h21 * dx31 - h31 * dx21) / denom;
    let dx = cx - p1x;
    let dy = cy - p1y;
    Some((cx, cy, (dx * dx + dy * dy).sqrt()))
}

fn expand_circular_arc_bbox(
    bbox: &mut BBox2D,
    a1x: f64,
    a1y: f64,
    a2x: f64,
    a2y: f64,
    a3x: f64,
    a3y: f64,
) {
    let Some((cx, cy, radius)) = arc_center(a1x, a1y, a2x, a2y, a3x, a3y) else {
        bbox.expand_point(a1x, a1y);
        bbox.expand_point(a2x, a2y);
        bbox.expand_point(a3x, a3y);
        return;
    };

    if (a1x - a3x).abs() < EPSILON_SQLMM && (a1y - a3y).abs() < EPSILON_SQLMM {
        bbox.expand_rect(cx - radius, cx + radius, cy - radius, cy + radius);
        return;
    }

    let mut xmin = a1x.min(a2x).min(a3x);
    let mut ymin = a1y.min(a2y).min(a3y);
    let mut xmax = a1x.max(a2x).max(a3x);
    let mut ymax = a1y.max(a2y).max(a3y);

    let a2_side = segment_side(a1x, a1y, a3x, a3y, a2x, a2y);
    if a2_side == segment_side(a1x, a1y, a3x, a3y, cx - radius, cy) {
        xmin = cx - radius;
    }
    if a2_side == segment_side(a1x, a1y, a3x, a3y, cx, cy - radius) {
        ymin = cy - radius;
    }
    if a2_side == segment_side(a1x, a1y, a3x, a3y, cx + radius, cy) {
        xmax = cx + radius;
    }
    if a2_side == segment_side(a1x, a1y, a3x, a3y, cx, cy + radius) {
        ymax = cy + radius;
    }
    bbox.expand_rect(xmin, xmax, ymin, ymax);
}

fn transform_point_block<const TRACK_BBOX: bool>(
    buf: &mut [u8],
    offset: &mut usize,
    npoints: usize,
    ptsize: usize,
    kind: TransformKind,
    bbox: &mut BBox2D,
) -> Result<(), GSerializedError> {
    let total_bytes = npoints
        .checked_mul(ptsize)
        .ok_or(GSerializedError::Truncated)?;
    if buf.len().saturating_sub(*offset) < total_bytes {
        return Err(GSerializedError::Truncated);
    }

    let mut pos = *offset;
    let mut rem = npoints;
    while rem >= 2 {
        let pos1 = pos + ptsize;
        let x0 = read_f64_ne(buf, pos);
        let y0 = read_f64_ne(buf, pos + 8);
        let x1 = read_f64_ne(buf, pos1);
        let y1 = read_f64_ne(buf, pos1 + 8);
        let ((lat0, lng0), (lat1, lng1)) = apply_pair(kind, y0, x0, y1, x1);
        write_f64_ne(buf, pos, lng0);
        write_f64_ne(buf, pos + 8, lat0);
        write_f64_ne(buf, pos1, lng1);
        write_f64_ne(buf, pos1 + 8, lat1);
        if TRACK_BBOX {
            bbox.expand_point(lng0, lat0);
            bbox.expand_point(lng1, lat1);
        }
        pos = pos1 + ptsize;
        rem -= 2;
    }
    if rem == 1 {
        let x0 = read_f64_ne(buf, pos);
        let y0 = read_f64_ne(buf, pos + 8);
        let (lat0, lng0) = apply(kind, y0, x0);
        write_f64_ne(buf, pos, lng0);
        write_f64_ne(buf, pos + 8, lat0);
        if TRACK_BBOX {
            bbox.expand_point(lng0, lat0);
        }
        pos += ptsize;
    }

    *offset = pos;
    Ok(())
}

fn transform_geom_payload<const TRACK_BBOX: bool>(
    buf: &mut [u8],
    offset: &mut usize,
    ptsize: usize,
    kind: TransformKind,
    bbox: &mut BBox2D,
    saw_nurbs: &mut bool,
    depth: usize,
) -> Result<(), GSerializedError> {
    if depth > MAX_RECURSION_DEPTH {
        return Err(GSerializedError::RecursionLimitExceeded);
    }

    let gtype = read_u32_ne(buf, *offset)?;
    *offset += 4;

    match gtype {
        POINTTYPE => {
            let npoints = read_u32_ne(buf, *offset)? as usize;
            *offset += 4;
            if npoints > 1 {
                return Err(GSerializedError::Truncated);
            }
            transform_point_block::<TRACK_BBOX>(buf, offset, npoints, ptsize, kind, bbox)
        }
        LINETYPE | TRIANGLETYPE => {
            let npoints = read_u32_ne(buf, *offset)? as usize;
            *offset += 4;
            transform_point_block::<TRACK_BBOX>(buf, offset, npoints, ptsize, kind, bbox)
        }
        CIRCSTRINGTYPE => {
            let npoints = read_u32_ne(buf, *offset)? as usize;
            *offset += 4;
            let start = *offset;
            transform_point_block::<false>(buf, offset, npoints, ptsize, kind, bbox)?;
            if TRACK_BBOX && npoints > 0 {
                if npoints < 3 {
                    for idx in 0..npoints {
                        let p = start + idx * ptsize;
                        bbox.expand_point(read_f64_ne(buf, p), read_f64_ne(buf, p + 8));
                    }
                } else {
                    let mut idx = 0usize;
                    while idx + 2 < npoints {
                        let p1 = start + idx * ptsize;
                        let p2 = p1 + ptsize;
                        let p3 = p2 + ptsize;
                        expand_circular_arc_bbox(
                            bbox,
                            read_f64_ne(buf, p1),
                            read_f64_ne(buf, p1 + 8),
                            read_f64_ne(buf, p2),
                            read_f64_ne(buf, p2 + 8),
                            read_f64_ne(buf, p3),
                            read_f64_ne(buf, p3 + 8),
                        );
                        idx += 2;
                    }
                    if npoints % 2 == 0 {
                        let last = start + (npoints - 1) * ptsize;
                        bbox.expand_point(read_f64_ne(buf, last), read_f64_ne(buf, last + 8));
                    }
                }
            }
            Ok(())
        }
        POLYGONTYPE => {
            let nrings = read_u32_ne(buf, *offset)? as usize;
            *offset += 4;
            let header_bytes = nrings
                .checked_mul(4)
                .ok_or(GSerializedError::Truncated)?;
            if buf.len().saturating_sub(*offset) < header_bytes {
                return Err(GSerializedError::Truncated);
            }
            let mut total_points = 0usize;
            for _ in 0..nrings {
                let ring_pts = read_u32_ne(buf, *offset)? as usize;
                *offset += 4;
                total_points = total_points
                    .checked_add(ring_pts)
                    .ok_or(GSerializedError::Truncated)?;
            }
            if nrings % 2 == 1 {
                if buf.len().saturating_sub(*offset) < 4 {
                    return Err(GSerializedError::Truncated);
                }
                *offset += 4;
            }
            transform_point_block::<TRACK_BBOX>(buf, offset, total_points, ptsize, kind, bbox)
        }
        MULTIPOINTTYPE
        | MULTILINETYPE
        | MULTIPOLYGONTYPE
        | COLLECTIONTYPE
        | COMPOUNDTYPE
        | CURVEPOLYTYPE
        | MULTICURVETYPE
        | MULTISURFACETYPE
        | POLYHEDRALSURFACETYPE
        | TINTYPE => {
            let ngeoms = read_u32_ne(buf, *offset)? as usize;
            *offset += 4;
            let min_sub_bytes = ngeoms.checked_mul(8).ok_or(GSerializedError::Truncated)?;
            if buf.len().saturating_sub(*offset) < min_sub_bytes {
                return Err(GSerializedError::Truncated);
            }
            for _ in 0..ngeoms {
                transform_geom_payload::<TRACK_BBOX>(
                    buf,
                    offset,
                    ptsize,
                    kind,
                    bbox,
                    saw_nurbs,
                    depth + 1,
                )?;
            }
            Ok(())
        }
        NURBSCURVETYPE => {
            *saw_nurbs = true;
            // PostGIS 3.7 GSERIALIZED v2 NURBSCURVE layout after 4-byte type:
            // npoints(4), degree(4), nweights(4), nknots(4), pad(4),
            // weights[nweights * 8], knots[nknots * 8], points[npoints * ptsize].
            if buf.len().saturating_sub(*offset) < 20 {
                return Err(GSerializedError::Truncated);
            }
            let npoints = read_u32_ne(buf, *offset)? as usize;
            let _degree = read_u32_ne(buf, *offset + 4)?;
            let nweights = read_u32_ne(buf, *offset + 8)? as usize;
            let nknots = read_u32_ne(buf, *offset + 12)? as usize;
            *offset += 20;

            let skip_doubles = nweights
                .checked_add(nknots)
                .and_then(|c| c.checked_mul(8))
                .ok_or(GSerializedError::Truncated)?;
            if buf.len().saturating_sub(*offset) < skip_doubles {
                return Err(GSerializedError::Truncated);
            }
            *offset += skip_doubles;

            transform_point_block::<TRACK_BBOX>(buf, offset, npoints, ptsize, kind, bbox)
        }
        other => Err(GSerializedError::UnsupportedType(other)),
    }
}

/// Transforms any detoasted, writable 4-byte-header PostGIS GSERIALIZED v1 or v2
/// buffer in place, updating its SRID and Cartesian cached bounding box.
pub fn transform_gserialized_in_place(
    buf: &mut [u8],
    kind: TransformKind,
    dst_srid: i32,
) -> Result<TransformOutcome, GSerializedError> {
    if buf.len() < 16 {
        return Err(GSerializedError::Truncated);
    }

    let flags = buf[7];
    let is_v2 = (flags & G2FLAG_VER_0) != 0;
    if is_v2 && (flags & G2FLAG_RESERVED2) != 0 {
        return Err(GSerializedError::UnsupportedHeader(flags));
    }

    let has_z = (flags & FLAG_Z) != 0;
    let has_m = (flags & FLAG_M) != 0;
    let has_bbox = (flags & FLAG_BBOX) != 0;
    let is_geodetic = (flags & FLAG_GEODETIC) != 0;
    let has_extended = is_v2 && (flags & G2FLAG_EXTENDED) != 0;

    let ndims = 2usize + usize::from(has_z) + usize::from(has_m);
    let ptsize = ndims * 8;

    let mut offset = 8usize;
    if has_extended {
        if buf.len() < offset + 8 {
            return Err(GSerializedError::Truncated);
        }
        offset += 8;
    }

    let bbox_offset = offset;
    if has_bbox {
        let bbox_bytes = if is_geodetic { 6 * 4 } else { 2 * ndims * 4 };
        if buf.len() < offset + bbox_bytes {
            return Err(GSerializedError::Truncated);
        }
        offset += bbox_bytes;
    }

    let mut bbox = BBox2D::empty();
    let mut saw_nurbs = false;
    if has_bbox && !is_geodetic {
        transform_geom_payload::<true>(buf, &mut offset, ptsize, kind, &mut bbox, &mut saw_nurbs, 0)?;
    } else {
        transform_geom_payload::<false>(buf, &mut offset, ptsize, kind, &mut bbox, &mut saw_nurbs, 0)?;
    }

    if offset != buf.len() {
        return Err(GSerializedError::TrailingData(buf.len() - offset));
    }

    write_srid_in_gserialized(buf, dst_srid)?;

    if has_bbox {
        if is_geodetic || saw_nurbs {
            return Ok(TransformOutcome::RefreshBBoxViaPostgis);
        }
        if bbox.has_bounds {
            // X/Y bounds are updated; Z and M ordinates are invariant so their cached
            // float bounds remain exact without recomputation.
            write_f32_ne(buf, bbox_offset, next_float_down(bbox.xmin));
            write_f32_ne(buf, bbox_offset + 4, next_float_up(bbox.xmax));
            write_f32_ne(buf, bbox_offset + 8, next_float_down(bbox.ymin));
            write_f32_ne(buf, bbox_offset + 12, next_float_up(bbox.ymax));
        }
    }

    Ok(TransformOutcome::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_u32(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_ne_bytes());
    }

    fn push_f64(out: &mut Vec<u8>, v: f64) {
        out.extend_from_slice(&v.to_ne_bytes());
    }

    fn make_gser(srid: i32, flags: u8, extended: Option<u64>, bbox: Option<&[f32]>, payload: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        push_u32(&mut buf, 0);
        let sb = encode_srid_3bytes(srid);
        buf.extend_from_slice(&sb);
        buf.push(flags);
        if let Some(ext) = extended {
            buf.extend_from_slice(&ext.to_ne_bytes());
        }
        if let Some(b) = bbox {
            for f in b {
                buf.extend_from_slice(&f.to_ne_bytes());
            }
        }
        buf.extend_from_slice(payload);
        let len = (buf.len() as u32) << 2;
        buf[0..4].copy_from_slice(&len.to_ne_bytes());
        buf
    }

    #[test]
    fn srid_roundtrip_and_clamping() {
        for srid in [0, 4326, 3857, 4490, 990001, 990002, 999999] {
            let b = encode_srid_3bytes(srid);
            assert_eq!(read_srid_3bytes(b[0], b[1], b[2]), srid);
        }
        assert_eq!(clamp_srid(-1), 0);
        assert_eq!(clamp_srid(0), 0);
        assert_eq!(clamp_srid(1_000_000), 999_000 + (1_000_000 % 999));
    }

    #[test]
    fn extended_flags_solid_polyhedral_transforms_without_corruption() {
        let mut payload = Vec::new();
        push_u32(&mut payload, POLYHEDRALSURFACETYPE);
        push_u32(&mut payload, 1); // 1 polygon patch
        push_u32(&mut payload, POLYGONTYPE);
        push_u32(&mut payload, 1); // 1 ring (odd -> 4-byte pad)
        push_u32(&mut payload, 4); // 4 points
        push_u32(&mut payload, 0); // alignment pad
        for &(x, y, z) in &[
            (120.0, 30.0, 0.0),
            (121.0, 30.0, 0.0),
            (121.0, 31.0, 1.0),
            (120.0, 30.0, 0.0),
        ] {
            push_f64(&mut payload, x);
            push_f64(&mut payload, y);
            push_f64(&mut payload, z);
        }

        let flags = FLAG_Z | FLAG_BBOX | G2FLAG_EXTENDED | G2FLAG_VER_0;
        let mut gser = make_gser(
            4326,
            flags,
            Some(1u64), // G2FLAG_X_SOLID
            Some(&[120.0, 121.0, 30.0, 31.0, 0.0, 1.0]),
            &payload,
        );

        let outcome =
            transform_gserialized_in_place(&mut gser, TransformKind::Wgs2Gcj, 990001).unwrap();
        assert_eq!(outcome, TransformOutcome::Done);
        assert_eq!(read_srid_in_gserialized(&gser).unwrap(), 990001);
        assert_eq!(u64::from_ne_bytes(gser[8..16].try_into().unwrap()), 1u64);
        let xmin = f32::from_ne_bytes(gser[16..20].try_into().unwrap());
        let xmax = f32::from_ne_bytes(gser[20..24].try_into().unwrap());
        let ymin = f32::from_ne_bytes(gser[24..28].try_into().unwrap());
        let ymax = f32::from_ne_bytes(gser[28..32].try_into().unwrap());
        let zmin = f32::from_ne_bytes(gser[32..36].try_into().unwrap());
        let zmax = f32::from_ne_bytes(gser[36..40].try_into().unwrap());
        assert!(xmin > 120.0 && xmax > 121.0);
        assert!(ymin < 30.0 && ymax < 31.0);
        assert_eq!(zmin, 0.0);
        assert_eq!(zmax, 1.0);
    }

    #[test]
    fn nurbscurve_transforms_control_points_and_preserves_weights_knots() {
        let mut payload = Vec::new();
        push_u32(&mut payload, NURBSCURVETYPE);
        push_u32(&mut payload, 3); // npoints
        push_u32(&mut payload, 2); // degree
        push_u32(&mut payload, 3); // nweights
        push_u32(&mut payload, 6); // nknots
        push_u32(&mut payload, 0); // pad
        for w in [1.0, 2.0, 1.0] {
            push_f64(&mut payload, w);
        }
        for k in [0.0, 0.0, 0.0, 1.0, 1.0, 1.0] {
            push_f64(&mut payload, k);
        }
        for (x, y) in [(120.0, 30.0), (120.5, 30.5), (121.0, 30.0)] {
            push_f64(&mut payload, x);
            push_f64(&mut payload, y);
        }

        let mut gser = make_gser(4326, G2FLAG_VER_0, None, None, &payload);
        let outcome =
            transform_gserialized_in_place(&mut gser, TransformKind::Wgs2Gcj, 990001).unwrap();
        assert_eq!(outcome, TransformOutcome::Done);
        assert_eq!(read_srid_in_gserialized(&gser).unwrap(), 990001);
        let pts_off = 8 + 24 + (3 + 6) * 8;
        let x0 = read_f64_ne(&gser, pts_off);
        let y0 = read_f64_ne(&gser, pts_off + 8);
        let (exp_lat, exp_lng) = apply(TransformKind::Wgs2Gcj, 30.0, 120.0);
        assert!((x0 - exp_lng).abs() < 1e-12);
        assert!((y0 - exp_lat).abs() < 1e-12);
        assert_eq!(read_f64_ne(&gser, 8 + 24), 1.0);
        assert_eq!(read_f64_ne(&gser, 8 + 32), 2.0);
    }

    #[test]
    fn circularstring_arc_bbox_includes_circle_extrema() {
        let mut payload = Vec::new();
        push_u32(&mut payload, CIRCSTRINGTYPE);
        push_u32(&mut payload, 3);
        for (x, y) in [(120.0, 30.0), (120.5, 30.5), (121.0, 30.0)] {
            push_f64(&mut payload, x);
            push_f64(&mut payload, y);
        }
        let mut gser = make_gser(
            4326,
            FLAG_BBOX | G2FLAG_VER_0,
            None,
            Some(&[120.0, 121.0, 30.0, 30.5]),
            &payload,
        );
        let outcome =
            transform_gserialized_in_place(&mut gser, TransformKind::Wgs2Gcj, 990001).unwrap();
        assert_eq!(outcome, TransformOutcome::Done);
        let pts_off = 8 + 16 + 8;
        let (exp_lat1, _) = apply(TransformKind::Wgs2Gcj, 30.5, 120.5);
        let ymax = f32::from_ne_bytes(gser[20..24].try_into().unwrap()) as f64;
        assert!(ymax >= exp_lat1);
        assert!((read_f64_ne(&gser, pts_off + 24) - exp_lat1).abs() < 1e-12);
    }
}
