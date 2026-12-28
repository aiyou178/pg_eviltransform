#![doc = include_str!("../README.md")]

mod china_bounds;
pub mod coord;
pub mod ewkb;

pub use china_bounds::in_china;
pub use coord::{
    TransformKind, apply, apply_pair, bd2gcj, bd2wgs, gcj2bd, gcj2wgs, transform_in_place, wgs2bd,
    wgs2gcj,
};
