use std::f64::consts::{FRAC_1_SQRT_2, PI};

use crate::china_bounds::in_china;

const EARTH_R: f64 = 6_378_137.0;
const EE: f64 = 0.006_693_421_622_965_943;
const X_PI_OVER_PI: f64 = 3000.0 / 180.0;
const DEG_TO_RAD: f64 = PI / 180.0;
const LAT_SCALE: f64 = 180.0 / (EARTH_R * (1.0 - EE) * PI);
const LNG_SCALE: f64 = 180.0 / (EARTH_R * PI);

const ROUND_MAGIC: f64 = 6_755_399_441_055_744.0;

const S1: f64 = -1.0 / 6.0;
const S2: f64 = 1.0 / 120.0;
const S3: f64 = -1.0 / 5_040.0;
const S4: f64 = 1.0 / 362_880.0;
const S5: f64 = -1.0 / 39_916_800.0;
const S6: f64 = 1.0 / 6_227_020_800.0;
const S7: f64 = -1.0 / 1_307_674_368_000.0;

const C1: f64 = -0.5;
const C2: f64 = 1.0 / 24.0;
const C3: f64 = -1.0 / 720.0;
const C4: f64 = 1.0 / 40_320.0;
const C5: f64 = -1.0 / 3_628_800.0;
const C6: f64 = 1.0 / 479_001_600.0;
const C7: f64 = -1.0 / 87_178_291_200.0;
const C8: f64 = 1.0 / 20_922_789_888_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransformKind {
    Wgs2Gcj,
    Gcj2Wgs,
    Gcj2Bd,
    Bd2Gcj,
    Wgs2Bd,
    Bd2Wgs,
}

impl TransformKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "wgs2gcj" => Some(Self::Wgs2Gcj),
            "gcj2wgs" => Some(Self::Gcj2Wgs),
            "gcj2bd" => Some(Self::Gcj2Bd),
            "bd2gcj" => Some(Self::Bd2Gcj),
            "wgs2bd" => Some(Self::Wgs2Bd),
            "bd2wgs" => Some(Self::Bd2Wgs),
            _ => None,
        }
    }
}

#[cfg(target_arch = "aarch64")]
mod simd {
    use core::arch::aarch64::*;

    #[derive(Clone, Copy)]
    #[repr(transparent)]
    pub struct F64x2(pub float64x2_t);

    impl F64x2 {
        #[inline(always)]
        pub fn splat(val: f64) -> Self {
            unsafe { Self(vdupq_n_f64(val)) }
        }

        #[inline(always)]
        pub fn new(lo: f64, hi: f64) -> Self {
            let arr = [lo, hi];
            unsafe { Self(vld1q_f64(arr.as_ptr())) }
        }

        #[inline(always)]
        pub fn to_array(self) -> [f64; 2] {
            let mut out = [0.0; 2];
            unsafe { vst1q_f64(out.as_mut_ptr(), self.0) };
            out
        }

        #[inline(always)]
        pub fn add(self, rhs: Self) -> Self {
            unsafe { Self(vaddq_f64(self.0, rhs.0)) }
        }

        #[inline(always)]
        pub fn sub(self, rhs: Self) -> Self {
            unsafe { Self(vsubq_f64(self.0, rhs.0)) }
        }

        #[inline(always)]
        pub fn mul(self, rhs: Self) -> Self {
            unsafe { Self(vmulq_f64(self.0, rhs.0)) }
        }

        #[inline(always)]
        pub fn div(self, rhs: Self) -> Self {
            unsafe { Self(vdivq_f64(self.0, rhs.0)) }
        }

        #[inline(always)]
        pub fn fma(self, mul_rhs: Self, add_rhs: Self) -> Self {
            unsafe { Self(vfmaq_f64(add_rhs.0, self.0, mul_rhs.0)) }
        }

        #[inline(always)]
        pub fn sqrt(self) -> Self {
            unsafe { Self(vsqrtq_f64(self.0)) }
        }

        #[inline(always)]
        pub fn abs(self) -> Self {
            unsafe { Self(vabsq_f64(self.0)) }
        }

        #[inline(always)]
        pub fn sincospi_select(s: Self, c: Self, rounded_magic: Self) -> (Self, Self) {
            unsafe {
                let bits = vreinterpretq_u64_f64(rounded_magic.0);
                let one = vdupq_n_u64(1);
                let two = vdupq_n_u64(2);
                let swap_mask = vtstq_u64(bits, one);
                let sin_sign = vshlq_n_u64::<62>(vandq_u64(bits, two));
                let cos_sign = vshlq_n_u64::<62>(vandq_u64(vaddq_u64(bits, one), two));
                let s_sel = vbslq_f64(swap_mask, c.0, s.0);
                let c_sel = vbslq_f64(swap_mask, s.0, c.0);
                let sin_out =
                    vreinterpretq_f64_u64(veorq_u64(vreinterpretq_u64_f64(s_sel), sin_sign));
                let cos_out =
                    vreinterpretq_f64_u64(veorq_u64(vreinterpretq_u64_f64(c_sel), cos_sign));
                (Self(sin_out), Self(cos_out))
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod simd {
    use core::arch::x86_64::*;

    #[derive(Clone, Copy)]
    #[repr(transparent)]
    pub struct F64x2(pub __m128d);

    impl F64x2 {
        #[inline(always)]
        pub fn splat(val: f64) -> Self {
            unsafe { Self(_mm_set1_pd(val)) }
        }

        #[inline(always)]
        pub fn new(lo: f64, hi: f64) -> Self {
            unsafe { Self(_mm_set_pd(hi, lo)) }
        }

        #[inline(always)]
        pub fn to_array(self) -> [f64; 2] {
            let mut out = [0.0; 2];
            unsafe { _mm_storeu_pd(out.as_mut_ptr(), self.0) };
            out
        }

        #[inline(always)]
        pub fn add(self, rhs: Self) -> Self {
            unsafe { Self(_mm_add_pd(self.0, rhs.0)) }
        }

        #[inline(always)]
        pub fn sub(self, rhs: Self) -> Self {
            unsafe { Self(_mm_sub_pd(self.0, rhs.0)) }
        }

        #[inline(always)]
        pub fn mul(self, rhs: Self) -> Self {
            unsafe { Self(_mm_mul_pd(self.0, rhs.0)) }
        }

        #[inline(always)]
        pub fn div(self, rhs: Self) -> Self {
            unsafe { Self(_mm_div_pd(self.0, rhs.0)) }
        }

        #[inline(always)]
        pub fn fma(self, mul_rhs: Self, add_rhs: Self) -> Self {
            self.mul(mul_rhs).add(add_rhs)
        }

        #[inline(always)]
        pub fn sqrt(self) -> Self {
            unsafe { Self(_mm_sqrt_pd(self.0)) }
        }

        #[inline(always)]
        pub fn abs(self) -> Self {
            unsafe {
                let mask = _mm_castsi128_pd(_mm_set1_epi64x(0x7FFF_FFFF_FFFF_FFFFu64 as i64));
                Self(_mm_and_pd(self.0, mask))
            }
        }

        #[inline(always)]
        pub fn sincospi_select(s: Self, c: Self, rounded_magic: Self) -> (Self, Self) {
            unsafe {
                let bits = _mm_castpd_si128(rounded_magic.0);
                let one = _mm_set1_epi64x(1);
                let two = _mm_set1_epi64x(2);
                let zero = _mm_setzero_si128();
                let swap_bit = _mm_and_si128(bits, one);
                let swap_mask_i = _mm_sub_epi64(zero, swap_bit);
                let swap_mask = _mm_castsi128_pd(swap_mask_i);
                let sin_sign = _mm_castsi128_pd(_mm_slli_epi64::<62>(_mm_and_si128(bits, two)));
                let cos_sign = _mm_castsi128_pd(_mm_slli_epi64::<62>(_mm_and_si128(
                    _mm_add_epi64(bits, one),
                    two,
                )));
                let s_sel = _mm_or_pd(_mm_and_pd(swap_mask, c.0), _mm_andnot_pd(swap_mask, s.0));
                let c_sel = _mm_or_pd(_mm_and_pd(swap_mask, s.0), _mm_andnot_pd(swap_mask, c.0));
                (
                    Self(_mm_xor_pd(s_sel, sin_sign)),
                    Self(_mm_xor_pd(c_sel, cos_sign)),
                )
            }
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[path = "wasm_simd.rs"]
mod simd;

#[cfg(not(any(
    target_arch = "aarch64",
    target_arch = "x86_64",
    all(target_arch = "wasm32", target_feature = "simd128")
)))]
mod simd {
    #[derive(Clone, Copy)]
    pub struct F64x2(pub [f64; 2]);

    impl F64x2 {
        #[inline(always)]
        pub fn splat(val: f64) -> Self {
            Self([val, val])
        }

        #[inline(always)]
        pub fn new(lo: f64, hi: f64) -> Self {
            Self([lo, hi])
        }

        #[inline(always)]
        pub fn to_array(self) -> [f64; 2] {
            self.0
        }

        #[inline(always)]
        pub fn add(self, rhs: Self) -> Self {
            Self([self.0[0] + rhs.0[0], self.0[1] + rhs.0[1]])
        }

        #[inline(always)]
        pub fn sub(self, rhs: Self) -> Self {
            Self([self.0[0] - rhs.0[0], self.0[1] - rhs.0[1]])
        }

        #[inline(always)]
        pub fn mul(self, rhs: Self) -> Self {
            Self([self.0[0] * rhs.0[0], self.0[1] * rhs.0[1]])
        }

        #[inline(always)]
        pub fn div(self, rhs: Self) -> Self {
            Self([self.0[0] / rhs.0[0], self.0[1] / rhs.0[1]])
        }

        #[inline(always)]
        pub fn fma(self, mul_rhs: Self, add_rhs: Self) -> Self {
            Self([
                self.0[0].mul_add(mul_rhs.0[0], add_rhs.0[0]),
                self.0[1].mul_add(mul_rhs.0[1], add_rhs.0[1]),
            ])
        }

        #[inline(always)]
        pub fn sqrt(self) -> Self {
            Self([self.0[0].sqrt(), self.0[1].sqrt()])
        }

        #[inline(always)]
        pub fn abs(self) -> Self {
            Self([self.0[0].abs(), self.0[1].abs()])
        }

        #[inline(always)]
        pub fn sincospi_select(s: Self, c: Self, rounded_magic: Self) -> (Self, Self) {
            let mut sin_out = [0.0; 2];
            let mut cos_out = [0.0; 2];
            for idx in 0..2 {
                let q = rounded_magic.0[idx].to_bits() & 3;
                let (sv, cv) = match q {
                    0 => (s.0[idx], c.0[idx]),
                    1 => (c.0[idx], -s.0[idx]),
                    2 => (-s.0[idx], -c.0[idx]),
                    _ => (-c.0[idx], s.0[idx]),
                };
                sin_out[idx] = sv;
                cos_out[idx] = cv;
            }
            (Self(sin_out), Self(cos_out))
        }
    }
}

use simd::F64x2;

#[inline(always)]
fn sincos_poly_x2(a: F64x2) -> (F64x2, F64x2) {
    let a2 = a.mul(a);
    let a4 = a2.mul(a2);
    let a8 = a4.mul(a4);

    let s_lo = a2
        .fma(F64x2::splat(S3), F64x2::splat(S2))
        .fma(a4, a2.fma(F64x2::splat(S1), F64x2::splat(1.0)));
    let s_hi = a2
        .fma(F64x2::splat(S7), F64x2::splat(S6))
        .fma(a4, a2.fma(F64x2::splat(S5), F64x2::splat(S4)));
    let sin_val = a.mul(s_hi.fma(a8, s_lo));

    let c_lo = a2
        .fma(F64x2::splat(C3), F64x2::splat(C2))
        .fma(a4, a2.fma(F64x2::splat(C1), F64x2::splat(1.0)));
    let c_hi = a2
        .fma(F64x2::splat(C7), F64x2::splat(C6))
        .fma(a4, a2.fma(F64x2::splat(C5), F64x2::splat(C4)));
    let c_tail = a8.mul(a8).mul(F64x2::splat(C8));
    let cos_val = c_hi.fma(a8, c_lo).add(c_tail);

    (sin_val, cos_val)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn sincospi_x2(t: F64x2) -> (F64x2, F64x2) {
    let magic = F64x2::splat(ROUND_MAGIC);
    let u = t.add(t);
    let rounded_magic = u.add(magic);
    let k2 = rounded_magic.sub(magic);
    let frac = F64x2::splat(-0.5).fma(k2, t);
    let angle = frac.mul(F64x2::splat(PI));
    let (s, c) = sincos_poly_x2(angle);
    F64x2::sincospi_select(s, c, rounded_magic)
}

#[inline(always)]
fn scalar_fma(value: f64, factor: f64, offset: f64) -> f64 {
    if cfg!(any(target_arch = "aarch64", target_feature = "fma")) {
        value.mul_add(factor, offset)
    } else {
        value * factor + offset
    }
}

#[inline(always)]
fn sincos_lat_china_x2(lat: F64x2) -> (F64x2, F64x2) {
    let angle = lat.sub(F64x2::splat(45.0)).mul(F64x2::splat(DEG_TO_RAD));
    let (sa, ca) = sincos_poly_x2(angle);
    let k = F64x2::splat(FRAC_1_SQRT_2);
    (ca.add(sa).mul(k), ca.sub(sa).mul(k))
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn delta_in_china(lat: f64, lng: f64) -> (f64, f64) {
    let x = lng - 105.0;
    let y = lat - 35.0;

    // Pack [x/12, y/12] and [x/30, y/30] into 2-lane SIMD evaluations.
    let xy = F64x2::new(x, y);
    let (s12_v, c12_v) = sincospi_x2(xy.mul(F64x2::splat(1.0 / 12.0)));
    let (s30_v, _) = sincospi_x2(xy.mul(F64x2::splat(1.0 / 30.0)));

    let s2_v = s12_v.add(s12_v).mul(c12_v);
    let c2_v = c12_v.add(c12_v).fma(c12_v, F64x2::splat(-1.0));
    let s4_v = s2_v.add(s2_v).mul(c2_v);
    let c4_v = c2_v.add(c2_v).fma(c2_v, F64x2::splat(-1.0));
    let s12_full = s4_v.mul(F64x2::splat(-4.0).fma(s4_v.mul(s4_v), F64x2::splat(3.0)));

    let [sx_12, sy_12] = s12_v.to_array();
    let [sx_30, sy_30] = s30_v.to_array();
    let [sx_3, sy_3] = s4_v.to_array();
    let [sx_1, sy_1] = s12_full.to_array();
    let [cx_4, _] = c4_v.to_array();

    let cx_1 = cx_4 * (4.0 * cx_4 * cx_4 - 3.0);
    let sx_2 = 2.0 * sx_1 * cx_1;
    let sx_6 = sx_2 * (3.0 - 4.0 * sx_2 * sx_2);

    let shared_trig = 20.0 * (sx_6 + sx_2);
    let mut d_lat =
        (shared_trig + 20.0 * sy_1 + 40.0 * sy_3 + 160.0 * sy_12 + 320.0 * sy_30) * (2.0 / 3.0);
    let mut d_lng =
        (shared_trig + 20.0 * sx_1 + 40.0 * sx_3 + 150.0 * sx_12 + 300.0 * sx_30) * (2.0 / 3.0);

    let xy_prod = x * y;
    let abs_x = x.abs().sqrt();
    d_lat += -100.0 + 2.0 * x + 3.0 * y + 0.2 * y * y + 0.1 * xy_prod + 0.2 * abs_x;
    d_lng += 300.0 + x + 2.0 * y + 0.1 * x * x + 0.1 * xy_prod + 0.1 * abs_x;

    let (sine, cosine) = sincos_lat_china_x2(F64x2::splat(lat));
    let sin_lat = sine.to_array()[0];
    let cos_lat = cosine.to_array()[0];
    let magic = scalar_fma(-EE, sin_lat * sin_lat, 1.0);
    let sqrt_magic = magic.sqrt();

    d_lat *= magic * sqrt_magic * LAT_SCALE;
    d_lng = (d_lng * (sqrt_magic * LNG_SCALE)) / cos_lat;
    (d_lat, d_lng)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn delta_in_china_x2(lat: F64x2, lng: F64x2) -> (F64x2, F64x2) {
    let x = lng.sub(F64x2::splat(105.0));
    let y = lat.sub(F64x2::splat(35.0));

    let (sx_12, cx_12) = sincospi_x2(x.mul(F64x2::splat(1.0 / 12.0)));
    let (sy_12, cy_12) = sincospi_x2(y.mul(F64x2::splat(1.0 / 12.0)));
    let (sx_30, _) = sincospi_x2(x.mul(F64x2::splat(1.0 / 30.0)));
    let (sy_30, _) = sincospi_x2(y.mul(F64x2::splat(1.0 / 30.0)));

    let sx2 = sx_12.add(sx_12).mul(cx_12);
    let cx2 = cx_12.add(cx_12).fma(cx_12, F64x2::splat(-1.0));
    let sx_3 = sx2.add(sx2).mul(cx2);
    let cx4 = cx2.add(cx2).fma(cx2, F64x2::splat(-1.0));
    let sx_1 = sx_3.mul(F64x2::splat(-4.0).fma(sx_3.mul(sx_3), F64x2::splat(3.0)));
    let cx_1 = cx4.mul(F64x2::splat(4.0).fma(cx4.mul(cx4), F64x2::splat(-3.0)));
    let sx_2 = sx_1.add(sx_1).mul(cx_1);
    let sx_6 = sx_2.mul(F64x2::splat(-4.0).fma(sx_2.mul(sx_2), F64x2::splat(3.0)));

    let sy2 = sy_12.add(sy_12).mul(cy_12);
    let cy2 = cy_12.add(cy_12).fma(cy_12, F64x2::splat(-1.0));
    let sy_3 = sy2.add(sy2).mul(cy2);
    let sy_1 = sy_3.mul(F64x2::splat(-4.0).fma(sy_3.mul(sy_3), F64x2::splat(3.0)));

    let shared_trig = F64x2::splat(20.0).mul(sx_6.add(sx_2));
    let two_thirds = F64x2::splat(2.0 / 3.0);

    let mut d_lat = F64x2::splat(320.0)
        .fma(
            sy_30,
            F64x2::splat(160.0).fma(
                sy_12,
                F64x2::splat(40.0).fma(sy_3, F64x2::splat(20.0).fma(sy_1, shared_trig)),
            ),
        )
        .mul(two_thirds);
    let mut d_lng = F64x2::splat(300.0)
        .fma(
            sx_30,
            F64x2::splat(150.0).fma(
                sx_12,
                F64x2::splat(40.0).fma(sx_3, F64x2::splat(20.0).fma(sx_1, shared_trig)),
            ),
        )
        .mul(two_thirds);

    let xy = x.mul(y);
    let abs_x = x.abs().sqrt();
    d_lat = d_lat.add(F64x2::splat(0.2).fma(
        abs_x,
        F64x2::splat(0.1).fma(
            xy,
            F64x2::splat(0.2).fma(
                y.mul(y),
                F64x2::splat(3.0).fma(y, F64x2::splat(2.0).fma(x, F64x2::splat(-100.0))),
            ),
        ),
    ));
    d_lng = d_lng.add(F64x2::splat(0.1).fma(
        abs_x,
        F64x2::splat(0.1).fma(
            xy,
            F64x2::splat(0.1).fma(
                x.mul(x),
                F64x2::splat(2.0).fma(y, x.add(F64x2::splat(300.0))),
            ),
        ),
    ));

    let (sin_lat, cos_lat) = sincos_lat_china_x2(lat);
    let magic = F64x2::splat(-EE).fma(sin_lat.mul(sin_lat), F64x2::splat(1.0));
    let sqrt_magic = magic.sqrt();

    d_lat = d_lat.mul(magic.mul(sqrt_magic).mul(F64x2::splat(LAT_SCALE)));
    d_lng = d_lng
        .mul(sqrt_magic.mul(F64x2::splat(LNG_SCALE)))
        .div(cos_lat);
    (d_lat, d_lng)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn gcj2bd_in_china(lat: f64, lng: f64) -> (f64, f64) {
    let (s_v, c_v) = sincospi_x2(F64x2::new(lat * X_PI_OVER_PI, lng * X_PI_OVER_PI));
    let sin_y = s_v.to_array()[0];
    let cos_x = c_v.to_array()[1];

    let r = (lng * lng + lat * lat).sqrt();
    let dz = 0.000_02 * sin_y;
    let dt = 0.000_003 * cos_x;
    let dt2 = dt * dt;
    let sin_dt = dt * scalar_fma(-1.0 / 6.0, dt2, 1.0);
    let cos_dt = scalar_fma(-0.5, dt2, 1.0);
    let scale = 1.0 + dz / r;
    let out_lng = scale * (lng * cos_dt - lat * sin_dt) + 0.0065;
    let out_lat = scale * (lat * cos_dt + lng * sin_dt) + 0.006;
    (out_lat, out_lng)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn bd2gcj_in_china(lat: f64, lng: f64) -> (f64, f64) {
    let x = lng - 0.0065;
    let y = lat - 0.006;
    let (s_v, c_v) = sincospi_x2(F64x2::new(y * X_PI_OVER_PI, x * X_PI_OVER_PI));
    let sin_y = s_v.to_array()[0];
    let cos_x = c_v.to_array()[1];

    let r = (x * x + y * y).sqrt();
    let dz = -0.000_02 * sin_y;
    let dt = -0.000_003 * cos_x;
    let dt2 = dt * dt;
    let sin_dt = dt * scalar_fma(-1.0 / 6.0, dt2, 1.0);
    let cos_dt = scalar_fma(-0.5, dt2, 1.0);
    let scale = 1.0 + dz / r;
    let out_lng = scale * (x * cos_dt - y * sin_dt);
    let out_lat = scale * (y * cos_dt + x * sin_dt);
    (out_lat, out_lng)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn gcj2bd_in_china_x2(lat: F64x2, lng: F64x2) -> (F64x2, F64x2) {
    let k = F64x2::splat(X_PI_OVER_PI);
    let (sin_y, _) = sincospi_x2(lat.mul(k));
    let (_, cos_x) = sincospi_x2(lng.mul(k));
    let r = lng.fma(lng, lat.mul(lat)).sqrt();
    let dz = sin_y.mul(F64x2::splat(0.000_02));
    let dt = cos_x.mul(F64x2::splat(0.000_003));
    let dt2 = dt.mul(dt);
    let sin_dt = dt.mul(F64x2::splat(-1.0 / 6.0).fma(dt2, F64x2::splat(1.0)));
    let cos_dt = F64x2::splat(-0.5).fma(dt2, F64x2::splat(1.0));
    let scale = F64x2::splat(1.0).add(dz.div(r));
    let out_lng = scale
        .mul(lng.mul(cos_dt).sub(lat.mul(sin_dt)))
        .add(F64x2::splat(0.0065));
    let out_lat = scale
        .mul(lat.mul(cos_dt).add(lng.mul(sin_dt)))
        .add(F64x2::splat(0.006));
    (out_lat, out_lng)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn bd2gcj_in_china_x2(lat: F64x2, lng: F64x2) -> (F64x2, F64x2) {
    let x = lng.sub(F64x2::splat(0.0065));
    let y = lat.sub(F64x2::splat(0.006));
    let k = F64x2::splat(X_PI_OVER_PI);
    let (sin_y, _) = sincospi_x2(y.mul(k));
    let (_, cos_x) = sincospi_x2(x.mul(k));
    let r = x.fma(x, y.mul(y)).sqrt();
    let dz = sin_y.mul(F64x2::splat(-0.000_02));
    let dt = cos_x.mul(F64x2::splat(-0.000_003));
    let dt2 = dt.mul(dt);
    let sin_dt = dt.mul(F64x2::splat(-1.0 / 6.0).fma(dt2, F64x2::splat(1.0)));
    let cos_dt = F64x2::splat(-0.5).fma(dt2, F64x2::splat(1.0));
    let scale = F64x2::splat(1.0).add(dz.div(r));
    let out_lng = scale.mul(x.mul(cos_dt).sub(y.mul(sin_dt)));
    let out_lat = scale.mul(y.mul(cos_dt).add(x.mul(sin_dt)));
    (out_lat, out_lng)
}

#[inline(always)]
pub fn wgs2gcj(lat: f64, lng: f64) -> (f64, f64) {
    if !in_china(lat, lng) {
        return (lat, lng);
    }
    let (d_lat, d_lng) = delta_in_china(lat, lng);
    (lat + d_lat, lng + d_lng)
}

#[inline(always)]
pub fn gcj2wgs(lat: f64, lng: f64) -> (f64, f64) {
    if !in_china(lat, lng) {
        return (lat, lng);
    }
    let (d_lat, d_lng) = delta_in_china(lat, lng);
    (lat - d_lat, lng - d_lng)
}

#[inline(always)]
pub fn gcj2bd(lat: f64, lng: f64) -> (f64, f64) {
    if !in_china(lat, lng) {
        return (lat, lng);
    }
    gcj2bd_in_china(lat, lng)
}

#[inline(always)]
pub fn bd2gcj(lat: f64, lng: f64) -> (f64, f64) {
    if !in_china(lat, lng) {
        return (lat, lng);
    }
    bd2gcj_in_china(lat, lng)
}

#[inline(always)]
pub fn wgs2bd(lat: f64, lng: f64) -> (f64, f64) {
    if !in_china(lat, lng) {
        return (lat, lng);
    }
    let (d_lat, d_lng) = delta_in_china(lat, lng);
    gcj2bd_in_china(lat + d_lat, lng + d_lng)
}

#[inline(always)]
pub fn bd2wgs(lat: f64, lng: f64) -> (f64, f64) {
    if !in_china(lat, lng) {
        return (lat, lng);
    }
    let (gcj_lat, gcj_lng) = bd2gcj_in_china(lat, lng);
    let (d_lat, d_lng) = delta_in_china(gcj_lat, gcj_lng);
    (gcj_lat - d_lat, gcj_lng - d_lng)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub fn apply(kind: TransformKind, lat: f64, lng: f64) -> (f64, f64) {
    match kind {
        TransformKind::Wgs2Gcj => wgs2gcj(lat, lng),
        TransformKind::Gcj2Wgs => gcj2wgs(lat, lng),
        TransformKind::Gcj2Bd => gcj2bd(lat, lng),
        TransformKind::Bd2Gcj => bd2gcj(lat, lng),
        TransformKind::Wgs2Bd => wgs2bd(lat, lng),
        TransformKind::Bd2Wgs => bd2wgs(lat, lng),
    }
}

/// Transforms two `(lat, lng)` points together using 2-lane SIMD when both lie
/// inside the China region, falling back to per-point guards at the boundary.
#[inline(always)]
pub fn apply_pair(
    kind: TransformKind,
    lat0: f64,
    lng0: f64,
    lat1: f64,
    lng1: f64,
) -> ((f64, f64), (f64, f64)) {
    if in_china(lat0, lng0) && in_china(lat1, lng1) {
        let lat = F64x2::new(lat0, lat1);
        let lng = F64x2::new(lng0, lng1);
        match kind {
            TransformKind::Wgs2Gcj => {
                let (d_lat, d_lng) = delta_in_china_x2(lat, lng);
                let [ola0, ola1] = lat.add(d_lat).to_array();
                let [oln0, oln1] = lng.add(d_lng).to_array();
                return ((ola0, oln0), (ola1, oln1));
            }
            TransformKind::Gcj2Wgs => {
                let (d_lat, d_lng) = delta_in_china_x2(lat, lng);
                let [ola0, ola1] = lat.sub(d_lat).to_array();
                let [oln0, oln1] = lng.sub(d_lng).to_array();
                return ((ola0, oln0), (ola1, oln1));
            }
            TransformKind::Gcj2Bd => {
                let (ola, oln) = gcj2bd_in_china_x2(lat, lng);
                let [ola0, ola1] = ola.to_array();
                let [oln0, oln1] = oln.to_array();
                return ((ola0, oln0), (ola1, oln1));
            }
            TransformKind::Bd2Gcj => {
                let (ola, oln) = bd2gcj_in_china_x2(lat, lng);
                let [ola0, ola1] = ola.to_array();
                let [oln0, oln1] = oln.to_array();
                return ((ola0, oln0), (ola1, oln1));
            }
            TransformKind::Wgs2Bd => {
                let (d_lat, d_lng) = delta_in_china_x2(lat, lng);
                let gcj_lat = lat.add(d_lat);
                let gcj_lng = lng.add(d_lng);
                let (ola, oln) = gcj2bd_in_china_x2(gcj_lat, gcj_lng);
                let [ola0, ola1] = ola.to_array();
                let [oln0, oln1] = oln.to_array();
                return ((ola0, oln0), (ola1, oln1));
            }
            TransformKind::Bd2Wgs => {
                let (gcj_lat, gcj_lng) = bd2gcj_in_china_x2(lat, lng);
                let (d_lat, d_lng) = delta_in_china_x2(gcj_lat, gcj_lng);
                let [ola0, ola1] = gcj_lat.sub(d_lat).to_array();
                let [oln0, oln1] = gcj_lng.sub(d_lng).to_array();
                return ((ola0, oln0), (ola1, oln1));
            }
        }
    }
    (apply(kind, lat0, lng0), apply(kind, lat1, lng1))
}

pub fn transform_in_place(points: &mut [[f64; 2]], kind: TransformKind) {
    let (pairs, tail) = points.as_chunks_mut::<2>();
    for [first, second] in pairs {
        let (left, right) = apply_pair(kind, first[0], first[1], second[0], second[1]);
        *first = left.into();
        *second = right.into();
    }
    if let [point] = tail {
        *point = apply(kind, point[0], point[1]).into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_preserves_order_boundaries_and_odd_tail() {
        let input = [
            [39.915, 116.404],
            [25.033, 121.5654],
            [37.5665, 126.978],
            [22.2819, 114.1589],
            [22.1987, 113.5439],
        ];
        for name in ["wgs2gcj", "gcj2wgs", "gcj2bd", "bd2gcj", "wgs2bd", "bd2wgs"] {
            let kind = TransformKind::from_name(name).unwrap();
            for length in 0..=input.len() {
                let mut output = input;
                transform_in_place(&mut output[..length], kind);
                for (point, [lat, lng]) in output[..length].iter().zip(input) {
                    let expected = ref_apply(kind, lat, lng);
                    assert!((point[0] - expected.0).abs() < 1e-12);
                    assert!((point[1] - expected.1).abs() < 1e-12);
                }
                assert_eq!(input[length..], output[length..]);
            }
        }
        assert_eq!(TransformKind::from_name("unknown"), None);
    }

    fn ref_delta(lat: f64, lng: f64) -> (f64, f64) {
        let x = lng - 105.0;
        let y = lat - 35.0;
        let xy = x * y;
        let abs_x = x.abs().sqrt();
        let x_pi = x * PI;
        let y_pi = y * PI;
        let d = 20.0 * (6.0 * x_pi).sin() + 20.0 * (2.0 * x_pi).sin();
        let mut d_lat = d
            + 20.0 * y_pi.sin()
            + 40.0 * (y_pi / 3.0).sin()
            + 160.0 * (y_pi / 12.0).sin()
            + 320.0 * (y_pi / 30.0).sin();
        let mut d_lng = d
            + 20.0 * x_pi.sin()
            + 40.0 * (x_pi / 3.0).sin()
            + 150.0 * (x_pi / 12.0).sin()
            + 300.0 * (x_pi / 30.0).sin();
        d_lat *= 2.0 / 3.0;
        d_lng *= 2.0 / 3.0;
        d_lat += -100.0 + 2.0 * x + 3.0 * y + 0.2 * y * y + 0.1 * xy + 0.2 * abs_x;
        d_lng += 300.0 + x + 2.0 * y + 0.1 * x * x + 0.1 * xy + 0.1 * abs_x;
        let rad_lat = lat.to_radians();
        let sin_lat = rad_lat.sin();
        let magic = 1.0 - EE * sin_lat * sin_lat;
        let sqrt_magic = magic.sqrt();
        d_lat = (d_lat * 180.0) / (((EARTH_R * (1.0 - EE)) / (magic * sqrt_magic)) * PI);
        d_lng = (d_lng * 180.0) / ((EARTH_R / sqrt_magic) * rad_lat.cos() * PI);
        (d_lat, d_lng)
    }

    fn ref_apply(kind: TransformKind, lat: f64, lng: f64) -> (f64, f64) {
        const X_PI: f64 = PI * 3000.0 / 180.0;
        if !in_china(lat, lng) {
            return (lat, lng);
        }
        let w2g_raw = |la: f64, ln: f64| {
            let (dl, dn) = ref_delta(la, ln);
            (la + dl, ln + dn)
        };
        let g2w_raw = |la: f64, ln: f64| {
            let (dl, dn) = ref_delta(la, ln);
            (la - dl, ln - dn)
        };
        let g2b_raw = |la: f64, ln: f64| {
            let z = ln.hypot(la) + 0.00002 * (la * X_PI).sin();
            let theta = la.atan2(ln) + 0.000003 * (ln * X_PI).cos();
            (z * theta.sin() + 0.006, z * theta.cos() + 0.0065)
        };
        let b2g_raw = |la: f64, ln: f64| {
            let x = ln - 0.0065;
            let y = la - 0.006;
            let z = x.hypot(y) - 0.00002 * (y * X_PI).sin();
            let theta = y.atan2(x) - 0.000003 * (x * X_PI).cos();
            (z * theta.sin(), z * theta.cos())
        };
        match kind {
            TransformKind::Wgs2Gcj => w2g_raw(lat, lng),
            TransformKind::Gcj2Wgs => g2w_raw(lat, lng),
            TransformKind::Gcj2Bd => g2b_raw(lat, lng),
            TransformKind::Bd2Gcj => b2g_raw(lat, lng),
            TransformKind::Wgs2Bd => {
                let (la, ln) = w2g_raw(lat, lng);
                g2b_raw(la, ln)
            }
            TransformKind::Bd2Wgs => {
                let (la, ln) = b2g_raw(lat, lng);
                g2w_raw(la, ln)
            }
        }
    }

    #[test]
    fn fast_and_batch_match_libm_reference_across_china() {
        let kinds = [
            TransformKind::Wgs2Gcj,
            TransformKind::Gcj2Wgs,
            TransformKind::Gcj2Bd,
            TransformKind::Bd2Gcj,
            TransformKind::Wgs2Bd,
            TransformKind::Bd2Wgs,
        ];
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next_f64 = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
        };

        let mut pts = vec![
            (0.8293, 72.004),
            (55.8271, 137.8347),
            (18.125, 109.56),
            (53.558, 123.262),
            (50.245, 127.528),
            (48.374, 135.040),
            (35.0, 105.0),
            (30.0, 120.0),
            (39.9042, 116.4074),
            (22.5431, 114.0579),
            (45.0, 126.5),
            (18.25, 109.5),
            (25.0330, 121.5654),
            (39.9042, 116.4074),
            (22.2819, 114.1589),
            (37.5665, 126.9780),
            (39.6980, 73.9200),
            (27.7172, 85.3240),
            (43.8256, 87.6168),
            (47.8864, 106.9057),
        ];
        for _ in 0..4000 {
            let lat = 17.5 + next_f64() * (54.5 - 17.5);
            let lng = 73.0 + next_f64() * (136.0 - 73.0);
            pts.push((lat, lng));
        }

        for kind in kinds {
            for pair in pts.as_chunks::<2>().0 {
                let (la0, ln0) = pair[0];
                let (la1, ln1) = pair[1];
                let (rla0, rln0) = ref_apply(kind, la0, ln0);
                let (rla1, rln1) = ref_apply(kind, la1, ln1);
                let (sla0, sln0) = apply(kind, la0, ln0);
                let (sla1, sln1) = apply(kind, la1, ln1);
                let ((bla0, bln0), (bla1, bln1)) = apply_pair(kind, la0, ln0, la1, ln1);

                assert!((sla0 - rla0).abs() < 1e-12, "{kind:?} scalar lat err");
                assert!((sln0 - rln0).abs() < 1e-12, "{kind:?} scalar lng err");
                assert!((sla1 - rla1).abs() < 1e-12, "{kind:?} scalar lat1 err");
                assert!((sln1 - rln1).abs() < 1e-12, "{kind:?} scalar lng1 err");
                assert!((bla0 - rla0).abs() < 1e-12, "{kind:?} batch lat0 err");
                assert!((bln0 - rln0).abs() < 1e-12, "{kind:?} batch lng0 err");
                assert!((bla1 - rla1).abs() < 1e-12, "{kind:?} batch lat1 err");
                assert!((bln1 - rln1).abs() < 1e-12, "{kind:?} batch lng1 err");
            }
        }
    }

    fn assert_nearly(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-6, "{a} != {b}");
    }

    #[test]
    fn test_wgs2gcj_reference_point() {
        let (lat, lng) = wgs2gcj(39.915, 116.404);
        assert_nearly(lat, 39.916_404_281_501_64);
        assert_nearly(lng, 116.410_244_499_169_38);
    }

    #[test]
    fn test_gcj2bd_reference_point() {
        let (lat, lng) = gcj2bd(39.915, 116.404);
        assert_nearly(lat, 39.921_336_993_510_21);
        assert_nearly(lng, 116.410_369_493_710_29);
    }

    #[test]
    fn test_out_of_china_not_changed() {
        let outside = [
            (30.0, -120.0),
            (37.5665, 126.9780), // Seoul
            (35.6762, 139.6503), // Tokyo
            (24.4680, 122.9920), // Yonaguni
            (20.4487, 121.9702), // Basco (Batanes)
            (43.1155, 131.8855), // Vladivostok
            (48.4802, 135.0719), // Khabarovsk
            (47.8864, 106.9057), // Ulaanbaatar
            (27.7172, 85.3240),  // Kathmandu
            (28.6139, 77.2090),  // New Delhi
            (21.0278, 105.8342), // Hanoi
            (14.5995, 120.9842), // Manila
            (1.3521, 103.8198),  // Singapore
        ];
        for (lat, lng) in outside {
            for kind in [
                TransformKind::Wgs2Gcj,
                TransformKind::Gcj2Wgs,
                TransformKind::Gcj2Bd,
                TransformKind::Bd2Gcj,
                TransformKind::Wgs2Bd,
                TransformKind::Bd2Wgs,
            ] {
                assert_eq!(
                    apply(kind, lat, lng),
                    (lat, lng),
                    "{kind:?} shifted ({lat}, {lng})"
                );
            }
        }
    }

    #[test]
    fn test_border_cities_transform_and_round_trip() {
        let border_cities = [
            ("Heihe", 50.2450, 127.5280),
            ("Wusuli Shoal", 53.5580, 123.2620),
            ("Dongji Plaza", 48.3740, 135.0400),
            ("Fangchuan", 42.4580, 130.6120),
            ("Dandong", 40.0005, 124.3544),
            ("Simuhana", 39.6980, 73.9200),
            ("Kashgar", 39.4677, 75.9898),
            ("Horgos", 44.2140, 80.4090),
            ("Gyirong", 28.2780, 85.3790),
            ("Ruili", 24.0120, 97.8510),
            ("Hekou", 22.5290, 103.9390),
            ("Dongxing", 21.5470, 107.9720),
            ("Sanya", 18.2528, 109.5120),
            ("Hong Kong", 22.2819, 114.1589),
            ("Macau", 22.1987, 113.5439),
            ("HK-Zhuhai-Macau Bridge", 22.2830, 113.7800),
            ("Taipei", 25.0330, 121.5654),
            ("Kaohsiung", 22.6273, 120.3014),
            ("Eluanbi Cape", 21.9022, 120.8520),
            ("Penghu", 23.5711, 119.5793),
            ("Kinmen", 24.4490, 118.3760),
            ("Matsu", 26.1580, 119.9360),
        ];
        for (name, lat, lng) in border_cities {
            let (glat, glng) = wgs2gcj(lat, lng);
            assert!(
                (glat - lat).abs() > 1e-5 || (glng - lng).abs() > 1e-5,
                "{name} was not transformed by wgs2gcj"
            );
            let (wlat, wlng) = gcj2wgs(glat, glng);
            assert!(
                (wlat - lat).abs() < 1e-4 && (wlng - lng).abs() < 1e-4,
                "{name} gcj round-trip drift too large: ({wlat}, {wlng}) vs ({lat}, {lng})"
            );

            let (blat, blng) = wgs2bd(lat, lng);
            assert!(
                (blat - glat).abs() > 1e-3 && (blng - glng).abs() > 1e-3,
                "{name} did not apply BD-09 offset"
            );
            let (bwlat, bwlng) = bd2wgs(blat, blng);
            assert!(
                (bwlat - lat).abs() < 1e-4 && (bwlng - lng).abs() < 1e-4,
                "{name} bd round-trip drift too large: ({bwlat}, {bwlng}) vs ({lat}, {lng})"
            );
        }
    }

    #[test]
    fn test_chained_transforms_never_half_shift_on_rectangle_edge() {
        // Walk eastward across Shanghai's latitude band to find the exact last inside point.
        let lat = 31.23;
        let mut lng = 121.5;
        while in_china(lat, lng + 0.0005) {
            lng += 0.0005;
        }
        assert!(in_china(lat, lng));
        assert!(!in_china(lat, lng + 0.001));

        let (glat, glng) = wgs2gcj(lat, lng);
        let (blat, blng) = wgs2bd(lat, lng);
        // Even though (glat, glng) shifts eastward past the band edge, wgs2bd must still
        // apply the full BD-09 step rather than returning an unshifted GCJ-02 coordinate.
        assert!(!in_china(glat, glng));
        assert!((blat - glat).abs() > 0.005);
        assert!((blng - glng).abs() > 0.005);
    }

    #[test]
    fn test_nan_ordinates_do_not_corrupt_finite_partner() {
        for kind in [
            TransformKind::Wgs2Gcj,
            TransformKind::Gcj2Wgs,
            TransformKind::Gcj2Bd,
            TransformKind::Bd2Gcj,
            TransformKind::Wgs2Bd,
            TransformKind::Bd2Wgs,
        ] {
            let (lat, lng) = apply(kind, 30.0, f64::NAN);
            assert_eq!(lat, 30.0, "{kind:?}");
            assert!(lng.is_nan(), "{kind:?}");

            let (lat, lng) = apply(kind, f64::NAN, 120.0);
            assert!(lat.is_nan(), "{kind:?}");
            assert_eq!(lng, 120.0, "{kind:?}");

            let ((la0, ln0), (la1, ln1)) = apply_pair(kind, 30.0, f64::NAN, 39.9, 116.4);
            assert_eq!(la0, 30.0, "{kind:?}");
            assert!(ln0.is_nan(), "{kind:?}");
            assert_eq!((la1, ln1), apply(kind, 39.9, 116.4), "{kind:?}");
        }
    }
}
