#![no_main]

use libfuzzer_sys::fuzz_target;
use parpar::packets::load_set_opt;
use std::sync::atomic::{AtomicU64, Ordering};

// Drives the full packet-body parsers (Main/FileDesc/IFSC/RecvSlic/
// Creator/UniFileN) plus the set-consistency checks by writing the input
// to a temp file - merge_packet only reads through a File handle.
// Ok/Err are both fine; only panics, OOMs and hangs are findings.
static N: AtomicU64 = AtomicU64::new(0);

fuzz_target!(|data: &[u8]| {
    let n = N.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir()
        .join(format!("parpar-fuzz-loadset-{}-{}", std::process::id(), n));
    if std::fs::write(&path, data).is_err() {
        return;
    }
    // recovery MD5 validation on: the deeper read path through the
    // packet bodies
    let _ = load_set_opt(std::slice::from_ref(&path), true);
    let _ = std::fs::remove_file(&path);
});
