#![no_main]

use libfuzzer_sys::fuzz_target;
use parpar::packets::sanitize_par2_name;

// Filename sanitization for names stored inside untrusted par2 files.
// Asserts the traversal-safety contract: no leading '/', no backslashes,
// no control chars and no exact ".." path component may survive.
fuzz_target!(|data: &[u8]| {
    let name = String::from_utf8_lossy(data);
    let out = sanitize_par2_name(&name);
    assert!(!out.starts_with('/'));
    assert!(!out.contains('\\'));
    assert!(out.chars().all(|c| (c as u32) >= 32));
    for comp in out.split('/') {
        assert_ne!(comp, "..");
    }
});
