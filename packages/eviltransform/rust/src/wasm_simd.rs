use core::arch::wasm32::*;

#[derive(Clone, Copy)]
pub struct F64x2(v128);

impl F64x2 {
    #[inline(always)]
    pub fn splat(value: f64) -> Self {
        Self(f64x2_splat(value))
    }

    #[inline(always)]
    pub fn new(low: f64, high: f64) -> Self {
        Self(f64x2(low, high))
    }

    #[inline(always)]
    pub fn to_array(self) -> [f64; 2] {
        [
            f64x2_extract_lane::<0>(self.0),
            f64x2_extract_lane::<1>(self.0),
        ]
    }

    #[inline(always)]
    pub fn add(self, rhs: Self) -> Self {
        Self(f64x2_add(self.0, rhs.0))
    }

    #[inline(always)]
    pub fn sub(self, rhs: Self) -> Self {
        Self(f64x2_sub(self.0, rhs.0))
    }

    #[inline(always)]
    pub fn mul(self, rhs: Self) -> Self {
        Self(f64x2_mul(self.0, rhs.0))
    }

    #[inline(always)]
    pub fn div(self, rhs: Self) -> Self {
        Self(f64x2_div(self.0, rhs.0))
    }

    #[inline(always)]
    pub fn fma(self, factor: Self, offset: Self) -> Self {
        self.mul(factor).add(offset)
    }

    #[inline(always)]
    pub fn sqrt(self) -> Self {
        Self(f64x2_sqrt(self.0))
    }

    #[inline(always)]
    pub fn abs(self) -> Self {
        Self(f64x2_abs(self.0))
    }

    #[inline(always)]
    pub fn sincospi_select(sine: Self, cosine: Self, rounded: Self) -> (Self, Self) {
        let one = i64x2_splat(1);
        let two = i64x2_splat(2);
        let swap = i64x2_neg(v128_and(rounded.0, one));
        let sin_sign = i64x2_shl(v128_and(rounded.0, two), 62);
        let cos_sign = i64x2_shl(v128_and(i64x2_add(rounded.0, one), two), 62);
        let sin = v128_bitselect(cosine.0, sine.0, swap);
        let cos = v128_bitselect(sine.0, cosine.0, swap);
        (Self(v128_xor(sin, sin_sign)), Self(v128_xor(cos, cos_sign)))
    }
}
