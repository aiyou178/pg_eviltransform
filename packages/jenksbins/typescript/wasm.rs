#[path = "../../wasm/lib.rs"]
mod buffer;

#[unsafe(no_mangle)]
pub extern "C" fn classify(classes: i32, invert: bool) -> i32 {
    buffer::with_buffer(
        |values| match jenksbins::jenks_bins(values, classes, invert) {
            Ok(edges) => {
                values[..edges.len()].copy_from_slice(&edges);
                edges.len() as i32
            }
            Err(jenksbins::JenksError::NonFiniteValue(_)) => -1,
            Err(_) => -2,
        },
    )
}
