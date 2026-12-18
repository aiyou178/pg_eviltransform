use crate::coord::{TransformKind, apply, apply_pair};

const EWKB_Z: u32 = 0x8000_0000;
const EWKB_M: u32 = 0x4000_0000;
const EWKB_SRID: u32 = 0x2000_0000;
const EWKB_FLAGS_MASK: u32 = EWKB_Z | EWKB_M | EWKB_SRID;
const MAX_EWKB_DEPTH: usize = 128;

const WKB_POINT_TYPE: u32 = 1;
const WKB_LINESTRING_TYPE: u32 = 2;
const WKB_POLYGON_TYPE: u32 = 3;
const WKB_MULTIPOINT_TYPE: u32 = 4;
const WKB_MULTILINESTRING_TYPE: u32 = 5;
const WKB_MULTIPOLYGON_TYPE: u32 = 6;
const WKB_GEOMETRYCOLLECTION_TYPE: u32 = 7;
const WKB_CIRCULARSTRING_TYPE: u32 = 8;
const WKB_COMPOUNDCURVE_TYPE: u32 = 9;
const WKB_CURVEPOLYGON_TYPE: u32 = 10;
const WKB_MULTICURVE_TYPE: u32 = 11;
const WKB_MULTISURFACE_TYPE: u32 = 12;
const WKB_POLYHEDRALSURFACE_TYPE: u32 = 15;
const WKB_TIN_TYPE: u32 = 16;
const WKB_TRIANGLE_TYPE: u32 = 17;
const WKB_NURBSCURVE_TYPE: u32 = 21;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EwkbError {
    UnexpectedEof,
    InvalidEndian(u8),
    UnsupportedType(u32),
    RecursionLimitExceeded,
    TrailingData(usize),
}

impl std::fmt::Display for EwkbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EwkbError::UnexpectedEof => write!(f, "unexpected end of EWKB"),
            EwkbError::InvalidEndian(v) => write!(f, "invalid EWKB endian marker: {v}"),
            EwkbError::UnsupportedType(v) => write!(f, "unsupported EWKB geometry type: {v}"),
            EwkbError::RecursionLimitExceeded => {
                write!(f, "EWKB geometry nesting exceeds limit")
            }
            EwkbError::TrailingData(n) => write!(f, "EWKB has {n} trailing bytes"),
        }
    }
}

impl std::error::Error for EwkbError {}

#[derive(Clone, Copy, Debug)]
enum Endian {
    Big,
    Little,
}

impl Endian {
    #[inline]
    fn from_marker(marker: u8) -> Result<Self, EwkbError> {
        match marker {
            0 => Ok(Self::Big),
            1 => Ok(Self::Little),
            other => Err(EwkbError::InvalidEndian(other)),
        }
    }

    #[inline]
    fn read_u32(self, bytes: [u8; 4]) -> u32 {
        match self {
            Self::Big => u32::from_be_bytes(bytes),
            Self::Little => u32::from_le_bytes(bytes),
        }
    }

    #[inline]
    fn read_f64(self, bytes: [u8; 8]) -> f64 {
        match self {
            Self::Big => f64::from_be_bytes(bytes),
            Self::Little => f64::from_le_bytes(bytes),
        }
    }

    #[inline]
    fn write_f64(self, value: f64) -> [u8; 8] {
        match self {
            Self::Big => value.to_be_bytes(),
            Self::Little => value.to_le_bytes(),
        }
    }
}

#[inline]
fn ensure_remaining(buf: &[u8], offset: usize, need: usize) -> Result<(), EwkbError> {
    if buf.len().saturating_sub(offset) < need {
        return Err(EwkbError::UnexpectedEof);
    }
    Ok(())
}

#[inline]
fn read_u8(buf: &[u8], offset: &mut usize) -> Result<u8, EwkbError> {
    ensure_remaining(buf, *offset, 1)?;
    let v = buf[*offset];
    *offset += 1;
    Ok(v)
}

#[inline]
fn read_u32(buf: &[u8], offset: &mut usize, endian: Endian) -> Result<u32, EwkbError> {
    ensure_remaining(buf, *offset, 4)?;
    let mut raw = [0u8; 4];
    raw.copy_from_slice(&buf[*offset..*offset + 4]);
    *offset += 4;
    Ok(endian.read_u32(raw))
}

#[inline]
fn read_f64(buf: &[u8], offset: &mut usize, endian: Endian) -> Result<f64, EwkbError> {
    ensure_remaining(buf, *offset, 8)?;
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&buf[*offset..*offset + 8]);
    *offset += 8;
    Ok(endian.read_f64(raw))
}

#[inline]
fn write_f64(buf: &mut [u8], offset: usize, endian: Endian, value: f64) -> Result<(), EwkbError> {
    ensure_remaining(buf, offset, 8)?;
    buf[offset..offset + 8].copy_from_slice(&endian.write_f64(value));
    Ok(())
}

#[inline]
fn skip_bytes(buf: &[u8], offset: &mut usize, n: usize) -> Result<(), EwkbError> {
    ensure_remaining(buf, *offset, n)?;
    *offset += n;
    Ok(())
}

#[inline]
fn transform_coord_tuple(
    buf: &mut [u8],
    offset: &mut usize,
    endian: Endian,
    has_z: bool,
    has_m: bool,
    kind: TransformKind,
) -> Result<(), EwkbError> {
    let x_offset = *offset;
    let x = read_f64(buf, offset, endian)?;
    let y_offset = *offset;
    let y = read_f64(buf, offset, endian)?;

    let (lat, lng) = apply(kind, y, x);
    write_f64(buf, x_offset, endian, lng)?;
    write_f64(buf, y_offset, endian, lat)?;

    if has_z {
        skip_bytes(buf, offset, 8)?;
    }
    if has_m {
        skip_bytes(buf, offset, 8)?;
    }
    Ok(())
}

fn transform_point_array(
    buf: &mut [u8],
    offset: &mut usize,
    endian: Endian,
    has_z: bool,
    has_m: bool,
    kind: TransformKind,
) -> Result<(), EwkbError> {
    let npoints = read_u32(buf, offset, endian)? as usize;
    let ptsize = 16usize + if has_z { 8 } else { 0 } + if has_m { 8 } else { 0 };
    let total_bytes = npoints
        .checked_mul(ptsize)
        .ok_or(EwkbError::UnexpectedEof)?;
    ensure_remaining(buf, *offset, total_bytes)?;

    let mut pos = *offset;
    let mut rem = npoints;
    while rem >= 2 {
        let pos1 = pos + ptsize;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&buf[pos..pos + 8]);
        let x0 = endian.read_f64(raw);
        raw.copy_from_slice(&buf[pos + 8..pos + 16]);
        let y0 = endian.read_f64(raw);
        raw.copy_from_slice(&buf[pos1..pos1 + 8]);
        let x1 = endian.read_f64(raw);
        raw.copy_from_slice(&buf[pos1 + 8..pos1 + 16]);
        let y1 = endian.read_f64(raw);

        let ((lat0, lng0), (lat1, lng1)) = apply_pair(kind, y0, x0, y1, x1);
        buf[pos..pos + 8].copy_from_slice(&endian.write_f64(lng0));
        buf[pos + 8..pos + 16].copy_from_slice(&endian.write_f64(lat0));
        buf[pos1..pos1 + 8].copy_from_slice(&endian.write_f64(lng1));
        buf[pos1 + 8..pos1 + 16].copy_from_slice(&endian.write_f64(lat1));

        pos = pos1 + ptsize;
        rem -= 2;
    }
    if rem == 1 {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&buf[pos..pos + 8]);
        let x0 = endian.read_f64(raw);
        raw.copy_from_slice(&buf[pos + 8..pos + 16]);
        let y0 = endian.read_f64(raw);
        let (lat0, lng0) = apply(kind, y0, x0);
        buf[pos..pos + 8].copy_from_slice(&endian.write_f64(lng0));
        buf[pos + 8..pos + 16].copy_from_slice(&endian.write_f64(lat0));
        pos += ptsize;
    }
    *offset = pos;
    Ok(())
}

fn transform_polygon(
    buf: &mut [u8],
    offset: &mut usize,
    endian: Endian,
    has_z: bool,
    has_m: bool,
    kind: TransformKind,
) -> Result<(), EwkbError> {
    let nrings = read_u32(buf, offset, endian)? as usize;
    let min_bytes = nrings.checked_mul(4).ok_or(EwkbError::UnexpectedEof)?;
    ensure_remaining(buf, *offset, min_bytes)?;
    for _ in 0..nrings {
        transform_point_array(buf, offset, endian, has_z, has_m, kind)?;
    }
    Ok(())
}

fn transform_nurbscurve(
    buf: &mut [u8],
    offset: &mut usize,
    endian: Endian,
    has_z: bool,
    has_m: bool,
    kind: TransformKind,
) -> Result<(), EwkbError> {
    let _degree = read_u32(buf, offset, endian)?;
    let npoints = read_u32(buf, offset, endian)? as usize;
    let min_pt_bytes = 1usize + 16 + if has_z { 8 } else { 0 } + if has_m { 8 } else { 0 } + 1;
    let min_total = npoints
        .checked_mul(min_pt_bytes)
        .ok_or(EwkbError::UnexpectedEof)?;
    ensure_remaining(buf, *offset, min_total)?;

    for _ in 0..npoints {
        let pt_endian = Endian::from_marker(read_u8(buf, offset)?)?;
        transform_coord_tuple(buf, offset, pt_endian, has_z, has_m, kind)?;
        let has_weight = read_u8(buf, offset)?;
        if has_weight != 0 {
            skip_bytes(buf, offset, 8)?;
        }
    }

    let nknots = read_u32(buf, offset, endian)? as usize;
    let knot_bytes = nknots.checked_mul(8).ok_or(EwkbError::UnexpectedEof)?;
    skip_bytes(buf, offset, knot_bytes)?;
    Ok(())
}

fn transform_collection(
    buf: &mut [u8],
    offset: &mut usize,
    endian: Endian,
    kind: TransformKind,
    depth: usize,
) -> Result<(), EwkbError> {
    let ngeoms = read_u32(buf, offset, endian)? as usize;
    let min_bytes = ngeoms.checked_mul(5).ok_or(EwkbError::UnexpectedEof)?;
    ensure_remaining(buf, *offset, min_bytes)?;
    for _ in 0..ngeoms {
        transform_geometry(buf, offset, kind, depth + 1)?;
    }
    Ok(())
}

fn transform_geometry(
    buf: &mut [u8],
    offset: &mut usize,
    kind: TransformKind,
    depth: usize,
) -> Result<(), EwkbError> {
    if depth > MAX_EWKB_DEPTH {
        return Err(EwkbError::RecursionLimitExceeded);
    }

    let marker = read_u8(buf, offset)?;
    let endian = Endian::from_marker(marker)?;

    let type_word = read_u32(buf, offset, endian)?;
    let mut has_z = (type_word & EWKB_Z) != 0;
    let mut has_m = (type_word & EWKB_M) != 0;
    let has_srid = (type_word & EWKB_SRID) != 0;
    let raw_type = type_word & !EWKB_FLAGS_MASK;

    let (gtype, iso_z, iso_m) = if raw_type < 1000 {
        (raw_type, false, false)
    } else if raw_type < 2000 {
        (raw_type - 1000, true, false)
    } else if raw_type < 3000 {
        (raw_type - 2000, false, true)
    } else if raw_type < 4000 {
        (raw_type - 3000, true, true)
    } else {
        return Err(EwkbError::UnsupportedType(raw_type));
    };
    has_z |= iso_z;
    has_m |= iso_m;

    if has_srid {
        let _ = read_u32(buf, offset, endian)?;
    }

    match gtype {
        WKB_POINT_TYPE => transform_coord_tuple(buf, offset, endian, has_z, has_m, kind),
        WKB_LINESTRING_TYPE | WKB_CIRCULARSTRING_TYPE => {
            transform_point_array(buf, offset, endian, has_z, has_m, kind)
        }
        WKB_POLYGON_TYPE | WKB_TRIANGLE_TYPE => {
            transform_polygon(buf, offset, endian, has_z, has_m, kind)
        }
        WKB_MULTIPOINT_TYPE
        | WKB_MULTILINESTRING_TYPE
        | WKB_MULTIPOLYGON_TYPE
        | WKB_GEOMETRYCOLLECTION_TYPE
        | WKB_COMPOUNDCURVE_TYPE
        | WKB_CURVEPOLYGON_TYPE
        | WKB_MULTICURVE_TYPE
        | WKB_MULTISURFACE_TYPE
        | WKB_POLYHEDRALSURFACE_TYPE
        | WKB_TIN_TYPE => transform_collection(buf, offset, endian, kind, depth),
        WKB_NURBSCURVE_TYPE => transform_nurbscurve(buf, offset, endian, has_z, has_m, kind),
        _ => Err(EwkbError::UnsupportedType(raw_type)),
    }
}

pub fn transform_ewkb_in_place(buf: &mut [u8], kind: TransformKind) -> Result<(), EwkbError> {
    let mut offset = 0usize;
    transform_geometry(buf, &mut offset, kind, 0)?;
    if offset != buf.len() {
        return Err(EwkbError::TrailingData(buf.len() - offset));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coord::TransformKind;

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(hex.len() / 2);
        let bytes = hex.as_bytes();
        let mut i = 0;
        while i + 1 < bytes.len() {
            let hi = (bytes[i] as char).to_digit(16).unwrap();
            let lo = (bytes[i + 1] as char).to_digit(16).unwrap();
            out.push(((hi << 4) | lo) as u8);
            i += 2;
        }
        out
    }

    fn read_le_f64(bytes: &[u8], offset: usize) -> f64 {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&bytes[offset..offset + 8]);
        f64::from_le_bytes(raw)
    }

    #[test]
    fn test_transform_point_wkb() {
        let mut ewkb = hex_to_bytes("01010000000000000000005E400000000000003E40");
        transform_ewkb_in_place(&mut ewkb, TransformKind::Wgs2Gcj).unwrap();

        let lng = read_le_f64(&ewkb, 5);
        let lat = read_le_f64(&ewkb, 13);
        assert!((lng - 120.004_660_445_597).abs() < 1e-6);
        assert!((lat - 29.997_534_331_696_1).abs() < 1e-6);
    }

    #[test]
    fn test_invalid_geometry_type() {
        let mut ewkb = vec![1, 0xFF, 0, 0, 0];
        let err = transform_ewkb_in_place(&mut ewkb, TransformKind::Wgs2Gcj).unwrap_err();
        assert_eq!(err, EwkbError::UnsupportedType(255));

        // Abstract OGC WKB types 13 (Curve) and 14 (Surface) must be rejected.
        for bad in [13u32, 14u32] {
            let mut buf = vec![1];
            buf.extend_from_slice(&bad.to_le_bytes());
            assert_eq!(
                transform_ewkb_in_place(&mut buf, TransformKind::Wgs2Gcj),
                Err(EwkbError::UnsupportedType(bad))
            );
        }
    }

    #[test]
    fn test_iso_wkb_z_m_zm_point() {
        for (code, extra) in [(1001u32, 1usize), (2001u32, 1usize), (3001u32, 2usize)] {
            let mut wkb = vec![1];
            wkb.extend_from_slice(&code.to_le_bytes());
            wkb.extend_from_slice(&120.0f64.to_le_bytes());
            wkb.extend_from_slice(&30.0f64.to_le_bytes());
            for idx in 0..extra {
                wkb.extend_from_slice(&((idx as f64) + 5.0).to_le_bytes());
            }
            transform_ewkb_in_place(&mut wkb, TransformKind::Wgs2Gcj).unwrap();
            let lng = read_le_f64(&wkb, 5);
            let lat = read_le_f64(&wkb, 13);
            assert!((lng - 120.004_660_445_597).abs() < 1e-6);
            assert!((lat - 29.997_534_331_696_1).abs() < 1e-6);
            for idx in 0..extra {
                assert_eq!(read_le_f64(&wkb, 21 + idx * 8), (idx as f64) + 5.0);
            }
        }
    }

    #[test]
    fn test_deeply_nested_collection_rejected() {
        let mut wkb = Vec::new();
        for _ in 0..(MAX_EWKB_DEPTH + 2) {
            wkb.push(1);
            wkb.extend_from_slice(&WKB_GEOMETRYCOLLECTION_TYPE.to_le_bytes());
            wkb.extend_from_slice(&1u32.to_le_bytes());
        }
        wkb.push(1);
        wkb.extend_from_slice(&WKB_POINT_TYPE.to_le_bytes());
        wkb.extend_from_slice(&120.0f64.to_le_bytes());
        wkb.extend_from_slice(&30.0f64.to_le_bytes());
        assert_eq!(
            transform_ewkb_in_place(&mut wkb, TransformKind::Wgs2Gcj),
            Err(EwkbError::RecursionLimitExceeded)
        );
    }
}
