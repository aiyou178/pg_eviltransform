use std::cell::RefCell;

thread_local! {
    static BUFFER: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
}

#[unsafe(no_mangle)]
pub extern "C" fn resize(length: usize) -> *mut f64 {
    BUFFER.with_borrow_mut(|buffer| {
        if buffer
            .try_reserve(length.saturating_sub(buffer.len()))
            .is_err()
        {
            return std::ptr::null_mut();
        }
        buffer.resize(length, 0.0);
        buffer.as_mut_ptr()
    })
}

pub fn with_buffer<Output>(operation: impl FnOnce(&mut [f64]) -> Output) -> Output {
    BUFFER.with_borrow_mut(|buffer| operation(buffer))
}
