#![no_main]

use libfuzzer_sys::fuzz_target;
use parpar::packets::{scan_buffer, PKT_HEADER_SIZE};

// Byte-wise packet scanner over an in-memory par2 image. Asserts the
// invariants validate_header is supposed to enforce: every returned
// header covers the 64-byte header, is 4-aligned, and stays in bounds.
fuzz_target!(|data: &[u8]| {
    for validate in [false, true] {
        for h in scan_buffer(data, data.len() as u64, validate) {
            assert!(h.length >= PKT_HEADER_SIZE as u64);
            assert_eq!(h.length % 4, 0);
            assert!(h.offset + h.length <= data.len() as u64);
        }
    }
});
