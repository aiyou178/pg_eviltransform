use core_eviltransform::{TransformKind, transform_in_place as apply_batch};
use pyo3::buffer::{PyBuffer, PyUntypedBuffer};
use pyo3::exceptions::{PyBufferError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyMemoryView;

fn parse_kind(kind: &str) -> PyResult<TransformKind> {
    TransformKind::from_name(kind)
        .ok_or_else(|| PyValueError::new_err(format!("unknown transform: {kind}")))
}

#[pyfunction]
fn in_china(lat: f64, lng: f64) -> bool {
    core_eviltransform::in_china(lat, lng)
}

#[pyfunction]
fn transform(py: Python<'_>, mut points: Vec<[f64; 2]>, kind: &str) -> PyResult<Vec<(f64, f64)>> {
    let kind = parse_kind(kind)?;
    py.detach(|| apply_batch(&mut points, kind));
    Ok(points.into_iter().map(Into::into).collect())
}

#[pyfunction]
fn transform_in_place(py: Python<'_>, points: &Bound<'_, PyAny>, kind: &str) -> PyResult<()> {
    let kind = parse_kind(kind)?;
    let view = PyMemoryView::from(points)?;
    let points = PyUntypedBuffer::get(&view)?;
    let format = points.format().to_bytes();
    let explicit_native = if cfg!(target_endian = "little") {
        format == b"<d"
    } else {
        matches!(format, b">d" | b"!d")
    };
    if points.item_size() != size_of::<f64>()
        || !(explicit_native || matches!(format, b"d" | b"@d" | b"=d"))
    {
        return Err(PyBufferError::new_err("expected a native float64 buffer"));
    }
    if !matches!(points.shape(), [_] | [_, 2]) || !points.item_count().is_multiple_of(2) {
        return Err(PyValueError::new_err(
            "expected a flat sequence of pairs or shape (N, 2)",
        ));
    }
    if points.readonly() || !points.is_c_contiguous() {
        return Err(PyBufferError::new_err(
            "expected a writable, C-contiguous float64 buffer",
        ));
    }
    if points.len_bytes() == 0 {
        return Ok(());
    }
    let points = if explicit_native {
        let native = view
            .call_method1("cast", ("B",))?
            .call_method1("cast", ("d",))?;
        PyBuffer::<f64>::get(&native)?
    } else {
        points.into_typed::<f64>()?
    };
    let mut data = points.to_vec(py)?;
    py.detach(|| apply_batch(data.as_chunks_mut::<2>().0, kind));
    points.copy_from_slice(py, &data)
}

macro_rules! register_transforms {
    ($module:ident, $($name:ident),+) => {
        $(
            #[pyfunction]
            fn $name(lat: f64, lng: f64) -> (f64, f64) {
                core_eviltransform::$name(lat, lng)
            }
            $module.add_function(wrap_pyfunction!($name, $module)?)?;
        )+
    };
}

#[pymodule]
fn eviltransform_fast(module: &Bound<'_, PyModule>) -> PyResult<()> {
    register_transforms!(module, wgs2gcj, gcj2wgs, gcj2bd, bd2gcj, wgs2bd, bd2wgs);
    module.add_function(wrap_pyfunction!(in_china, module)?)?;
    module.add_function(wrap_pyfunction!(transform, module)?)?;
    module.add_function(wrap_pyfunction!(transform_in_place, module)?)
}
