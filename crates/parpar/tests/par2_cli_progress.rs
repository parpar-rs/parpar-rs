//! Regression tests for par2cmdline-compatible progress output. Verification
//! and repair spend nearly all of their time inside parallel scan/compute
//! workers, so these tests pin the byte-level events crossing back to the CLI
//! rather than only the final verdict.

mod common;

use parpar::args::MethodRef;
use std::path::PathBuf;

fn fill(len: usize, seed: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut x = seed as u32 ^ 0x9e3779b9;
    while out.len() < len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.truncate(len);
    out
}

struct Fixture {
    dir: PathBuf,
    original: Vec<u8>,
}

impl Fixture {
    fn build(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("par2_cli_progress_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let original = fill(2 * 1024 * 1024, 17);
        std::fs::write(dir.join("data.bin"), &original).unwrap();
        let mut infos = common::file_info_for(&dir, &["data.bin"]);
        common::generate(
            &mut infos,
            &dir.join("set"),
            MethodRef::Name("".into()),
            4.0,
        )
        .unwrap();
        Self { dir, original }
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        std::process::Command::new(env!("CARGO_BIN_EXE_par2"))
            .args(args)
            .current_dir(&self.dir)
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn verify_reports_loading_and_scanning_progress() {
    let fx = Fixture::build("verify");

    let normal = fx.run(&["v", "set.par2"]);
    assert!(
        normal.status.success(),
        "verify failed: {}",
        String::from_utf8_lossy(&normal.stderr)
    );
    let out = stdout(&normal);
    assert!(out.contains("Loading \"set.par2\"."), "{out:?}");
    assert!(out.contains("Loading: 0.0%\r"), "{out:?}");
    assert!(out.contains("Loaded "), "{out:?}");
    assert!(out.contains("Scanning: 0.0%\r"), "{out:?}");
    assert!(out.contains("Scanning: 100.0%\r"), "{out:?}");
    assert!(out.contains("Target: \"data.bin\" - found."), "{out:?}");
    assert!(
        out.contains("All files are correct, repair is not required."),
        "{out:?}"
    );

    let verbose = fx.run(&["v", "-v", "set.par2"]);
    assert!(verbose.status.success());
    let out = stdout(&verbose);
    assert!(out.contains("Data hash method: "), "{out:?}");
    assert!(out.contains("MD5/CRC32 method: "), "{out:?}");
    assert!(out.contains("Scanning: 100.0%\r"), "{out:?}");

    let quiet = fx.run(&["v", "-q", "set.par2"]);
    assert!(quiet.status.success());
    let out = stdout(&quiet);
    assert!(!out.contains("Loading: "), "{out:?}");
    assert!(!out.contains("Scanning: "), "{out:?}");
    assert!(out.contains("Loading \"set.par2\"."), "{out:?}");
    assert!(out.contains("Target: \"data.bin\" - found."), "{out:?}");
    assert!(
        out.contains("All files are correct, repair is not required."),
        "{out:?}"
    );

    let silent = fx.run(&["v", "-q", "-q", "set.par2"]);
    assert!(silent.status.success());
    assert!(silent.stdout.is_empty(), "{:?}", silent.stdout);
}

#[test]
fn repair_reports_processing_and_reverification_progress() {
    let fx = Fixture::build("repair");
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(fx.dir.join("data.bin"))
            .unwrap();
        f.seek(SeekFrom::Start(8192)).unwrap();
        f.write_all(&[0xffu8; 4096]).unwrap();
    }

    let repair = fx.run(&["r", "set.par2"]);
    assert!(
        repair.status.success(),
        "repair failed: {}\n{}",
        stdout(&repair),
        String::from_utf8_lossy(&repair.stderr)
    );
    let out = stdout(&repair);
    assert!(out.contains("Scanning: 0.0%\r"), "{out:?}");
    assert!(out.contains("Target: \"data.bin\" - damaged."), "{out:?}");
    assert!(out.contains("Repairing: "), "{out:?}");
    assert!(out.contains("Verifying repaired files:"), "{out:?}");
    assert!(out.contains("Scanning: 100.0%\r"), "{out:?}");
    assert!(out.contains("Repair complete:"), "{out:?}");
    assert_eq!(
        std::fs::read(fx.dir.join("data.bin")).unwrap(),
        fx.original,
        "repair did not restore the original bytes"
    );

    let fxq = Fixture::build("repair-quiet");
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(fxq.dir.join("data.bin"))
            .unwrap();
        f.seek(SeekFrom::Start(8192)).unwrap();
        f.write_all(&[0xffu8; 4096]).unwrap();
    }
    let quiet = fxq.run(&["r", "-q", "set.par2"]);
    assert!(quiet.status.success());
    let out = stdout(&quiet);
    assert!(!out.contains("Repairing: "), "{out:?}");
    assert!(!out.contains("Scanning: "), "{out:?}");
    assert!(out.contains("Verifying repaired files:"), "{out:?}");
    assert!(out.contains("Repair complete:"), "{out:?}");
}
