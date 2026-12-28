#[path = "../../wasm/lib.rs"]
mod buffer;

use eviltransform::TransformKind;
use std::cell::Cell;

const KINDS: [TransformKind; 6] = [
    TransformKind::Wgs2Gcj,
    TransformKind::Gcj2Wgs,
    TransformKind::Gcj2Bd,
    TransformKind::Bd2Gcj,
    TransformKind::Wgs2Bd,
    TransformKind::Bd2Wgs,
];

thread_local! {
    static LONGITUDE: Cell<f64> = const { Cell::new(0.0) };
}

#[unsafe(no_mangle)]
pub extern "C" fn in_china(lat: f64, lng: f64) -> bool {
    eviltransform::in_china(lat, lng)
}

#[unsafe(no_mangle)]
pub extern "C" fn point(kind: usize, lat: f64, lng: f64) -> f64 {
    let (latitude, longitude) = eviltransform::apply(KINDS[kind], lat, lng);
    LONGITUDE.set(longitude);
    latitude
}

#[unsafe(no_mangle)]
pub extern "C" fn longitude() -> f64 {
    LONGITUDE.get()
}

#[unsafe(no_mangle)]
pub extern "C" fn batch(kind: usize) {
    buffer::with_buffer(|values| {
        eviltransform::transform_in_place(values.as_chunks_mut::<2>().0, KINDS[kind]);
    });
}
