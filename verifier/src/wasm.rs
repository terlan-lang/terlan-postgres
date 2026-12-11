//! One verifier instance processes one request. All pointers index its exported memory.
use std::cell::RefCell;

thread_local! {
    static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn sql_input(len: u32) -> u32 {
    BUFFER.with_borrow_mut(|bytes| {
        bytes.resize(len as usize, 0);
        bytes.as_mut_ptr() as u32
    })
}

/// Returns zero on success, or a packed UTF-8 diagnostic (address high, length low).
#[no_mangle]
pub extern "C" fn sql_verify(count: u32) -> u64 {
    BUFFER.with_borrow_mut(|bytes| {
        let result = std::str::from_utf8(bytes)
            .map_err(|err| err.to_string())
            .and_then(|sql| crate::verify(sql, count as usize));
        match result {
            Ok(()) => 0,
            Err(message) => {
                *bytes = message.into_bytes();
                ((bytes.as_ptr() as u64) << 32) | bytes.len() as u64
            }
        }
    })
}

/// JSON analysis is an additive capability of the v1 module. The return buffer
/// contains either {"ok": <analysis>} or {"error": <diagnostic>}.
#[no_mangle]
pub extern "C" fn sql_analyze() -> u64 {
    BUFFER.with_borrow_mut(|bytes| {
        let response = match crate::analyze_request(bytes) {
            Ok(result) => format!("{{\"ok\":{result}}}"),
            Err(error) => serde_json::json!({"error": error}).to_string(),
        };
        *bytes = response.into_bytes();
        ((bytes.as_ptr() as u64) << 32) | bytes.len() as u64
    })
}
