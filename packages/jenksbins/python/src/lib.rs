use pyo3::buffer::PyUntypedBuffer;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyMemoryView};

#[pyfunction(signature = (values, classes, *, invert = false))]
fn jenks_bins(
    py: Python<'_>,
    values: &Bound<'_, PyAny>,
    classes: i32,
    invert: bool,
) -> PyResult<Vec<f64>> {
    let input = if let Ok(buffer) = PyUntypedBuffer::get(values) {
        if buffer.dimensions() != 1 {
            return Err(PyValueError::new_err("expected a one-dimensional sequence"));
        }
        let format = buffer.format().to_bytes();
        if matches!(format, b"<d" | b">d" | b"!d") && buffer.item_size() == size_of::<f64>() {
            let decode = if format == b"<d" {
                f64::from_le_bytes
            } else {
                f64::from_be_bytes
            };
            let bytes = PyMemoryView::from(values)?.call_method0("tobytes")?;
            let (chunks, _) = bytes.cast::<PyBytes>()?.as_bytes().as_chunks::<8>();
            chunks.iter().copied().map(decode).collect()
        } else if let Ok(doubles) = buffer.into_typed::<f64>() {
            doubles.to_vec(py)?
        } else {
            values.extract::<Vec<f64>>()?
        }
    } else {
        values.extract::<Vec<f64>>()?
    };
    py.detach(|| core_jenksbins::jenks_bins(&input, classes, invert))
        .map_err(|error| match error {
            core_jenksbins::JenksError::Internal(message) => PyRuntimeError::new_err(message),
            _ => PyValueError::new_err(error.to_string()),
        })
}

#[pymodule]
fn jenksbins(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(jenks_bins, module)?)
}
