// Kernel metadata must agree with method_info() for every method the
// native backend can instantiate - proc.info() reports kernel values
// while gf_info reports the table, and both must match C++.
#[test]
fn kernel_meta_matches_method_info() {
    for m in 1..32 {
        let Some(k) = parpar_gf16::kernel::pick_explicit(m) else {
            continue;
        };
        let mi = parpar_gf16::kernel::method_info(m);
        assert_eq!(mi.id, m);
        assert_eq!(k.name(), mi.name, "name {}", m);
        // the kernel may be more permissive than the declared method
        // geometry (e.g. scalar serving a SIMD method), never stricter:
        // buffers are allocated/sized to the declared values
        assert!(
            k.alignment() as u64 <= mi.alignment && mi.alignment % k.alignment() as u64 == 0,
            "alignment {}: kernel {} declared {}",
            m,
            k.alignment(),
            mi.alignment
        );
        assert!(
            k.stride() as u64 <= mi.stride && mi.stride % k.stride() as u64 == 0,
            "stride {}: kernel {} declared {}",
            m,
            k.stride(),
            mi.stride
        );
    }
}

/// The C++ oracle's NEON input grouping is aarch64-specific (32-bit ARM uses
/// smaller groups). Creation sizes its input batch from this value, so a
/// regression here changes the multiply-pass structure, not just reporting.
#[cfg(target_arch = "aarch64")]
#[test]
fn neon_method_info_matches_aarch64_oracle_grouping() {
    assert_eq!(parpar_gf16::kernel::method_info(4).target_grouping, 2);
    assert_eq!(parpar_gf16::kernel::method_info(28).target_grouping, 8);
    assert_eq!(parpar_gf16::kernel::method_info(29).target_grouping, 8);
    let auto = parpar_gf16::kernel::method_info(0);
    if auto.id == 28 || auto.id == 29 {
        assert_eq!(auto.target_grouping, 8);
    }
}
