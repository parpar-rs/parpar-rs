#![no_main]

use libfuzzer_sys::fuzz_target;
use parpar::cliparse::{parse_size, parse_throttle, parse_time};

// CLI numeric parsers (sizes, times, throttle specs) - user-supplied
// strings from argv, so any panic on malformed input is a finding.
fuzz_target!(|data: &[u8]| {
    let s = String::from_utf8_lossy(data);
    let _ = parse_size(&s);
    let _ = parse_time(&s);
    let _ = parse_throttle(&s, &s);
});
