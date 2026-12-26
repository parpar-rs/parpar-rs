//! GF(2^16) recovery-matrix inversion for PAR2 repair, ported from
//! gf16/gfmat_inv.cpp (Galois16RecMatrix).
//!
//! The system to solve: each recovery equation `r` states
//!     `sum_i coeff(i, exp_r) * srcdata[i] = recdata[r]`
//! over all source blocks `i` (valid and missing). With `num_rec` missing
//! source blocks and `num_rec` recovery equations, the missing blocks are
//! recovered by inverting the square formed by the missing-input columns.
//!
//! This implementation performs in-place Gauss-Jordan inversion over the
//! missing columns: row operations span the full matrix width, so the valid
//! columns end up holding invM*Cvalid (factors for valid source inputs) and
//! the missing-column square ends up holding invM itself (factors for the
//! recovery inputs), matching gfmat_inv.cpp semantics exactly.

use crate::gf::{calc_table, gf16_recip, gfmat_coeff_from_log, gfmat_input_log};

/// Error returned by [`RecMatrix::compute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvertError {
    /// Fewer recovery exponents supplied than missing inputs.
    NotEnoughRecovery,
    /// A pivot coefficient was zero: the recovery equation at the returned
    /// row cannot contribute to the inversion. The caller may retry with a
    /// different recovery exponent in that row.
    BadRecoveryRow(u16),
    /// No inputs are missing: inversion is trivial/unnecessary.
    NothingToDo,
}

/// Inverted recovery matrix. Column ordering: the first `valid_count`
/// columns are the valid source inputs in original order, the remaining
/// `num_rec` columns correspond positionally to the recovery inputs fed to
/// the repair engine (valid-first input ordering, matching par2cmdline).
#[derive(Debug)]
pub struct RecMatrix {
    /// Row-major matrix, stride `num_inputs`.
    mat: Vec<u16>,
    num_inputs: usize,
    num_rec: usize,
}

/// dst[i] ^= src[i] * coeff word-wise, using the 512-entry byte lookup table.
fn row_muladd(dst: &mut [u16], src: &[u16], lt: &[u16; 512]) {
    debug_assert_eq!(dst.len(), src.len());
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        if s != 0 {
            let lo = lt[(s & 0xff) as usize];
            let hi = lt[256 + (s >> 8) as usize];
            *d ^= lo ^ hi;
        }
    }
}

/// row[i] *= coeff word-wise.
fn row_scale(row: &mut [u16], lt: &[u16; 512]) {
    for d in row.iter_mut() {
        if *d != 0 {
            let lo = lt[(*d & 0xff) as usize];
            let hi = lt[256 + (*d >> 8) as usize];
            *d = lo ^ hi;
        }
    }
}

impl RecMatrix {
    /// Build and invert the recovery matrix.
    ///
    /// * `input_valid` - one entry per source block, true if present.
    /// * `recovery` - recovery exponents available; sorted internally, the
    ///   first `num_missing` are used. Must contain at least as many entries
    ///   as there are missing inputs.
    ///
    /// Returns the inverted matrix, or an error describing why inversion is
    /// impossible with the given recovery exponents.
    pub fn compute(input_valid: &[bool], recovery: &[u16]) -> Result<Self, InvertError> {
        let num_inputs = input_valid.len();
        let valid_count = input_valid.iter().filter(|&&v| v).count();
        let num_rec = num_inputs - valid_count;
        if num_rec == 0 {
            return Err(InvertError::NothingToDo);
        }
        if num_rec > recovery.len() {
            return Err(InvertError::NotEnoughRecovery);
        }

        let mut exponents: Vec<u16> = recovery[..num_rec].to_vec();
        exponents.sort_unstable();

        // Column ordering: valid inputs first (original order), then missing.
        let mut col_of_input = vec![0usize; num_inputs];
        let mut valid_col = 0usize;
        let mut missing_col = valid_count;
        for (i, &valid) in input_valid.iter().enumerate() {
            if valid {
                col_of_input[i] = valid_col;
                valid_col += 1;
            } else {
                col_of_input[i] = missing_col;
                missing_col += 1;
            }
        }
        debug_assert_eq!(valid_col, valid_count);
        debug_assert_eq!(missing_col, num_inputs);

        // Construct: mat[row][col(i)] = coeff of input i in recovery equation row.
        let mut mat = vec![0u16; num_rec * num_inputs];
        for (i, &valid) in input_valid.iter().enumerate() {
            let _ = valid;
            let input_log = gfmat_input_log(i as u16);
            let col = col_of_input[i];
            for row in 0..num_rec {
                mat[row * num_inputs + col] = gfmat_coeff_from_log(input_log, exponents[row]);
            }
        }

        // In-place Gauss-Jordan inversion over the missing columns.
        // Pivot for row k is column valid_count + k.
        for k in 0..num_rec {
            let pcol = valid_count + k;
            let pivot = mat[k * num_inputs + pcol];
            if pivot == 0 {
                return Err(InvertError::BadRecoveryRow(k as u16));
            }
            let inv = gf16_recip(pivot);
            let lt = calc_table(inv);

            // Scale pivot row: writing 1 into the pivot position before
            // scaling yields recip(pivot) there, exactly like gfmat_inv.cpp.
            let row_start = k * num_inputs;
            mat[row_start + pcol] = 1;
            row_scale(&mut mat[row_start..row_start + num_inputs], &lt);

            // Eliminate the pivot column from all other rows.
            for i in 0..num_rec {
                if i == k {
                    continue;
                }
                let c = mat[i * num_inputs + pcol];
                if c == 0 {
                    continue;
                }
                mat[i * num_inputs + pcol] = 0;
                let c_lt = calc_table(c);
                row_muladd_inplace(&mut mat, i, k, num_inputs, &c_lt);
            }
        }

        Ok(RecMatrix {
            mat,
            num_inputs,
            num_rec,
        })
    }

    /// Factor for input column `in_idx` when reconstructing missing output
    /// `rec_idx`. Input columns are indexed in the valid-first ordering:
    /// valid source blocks in original order, then recovery inputs.
    #[inline]
    pub fn get_factor(&self, in_idx: u16, rec_idx: u16) -> u16 {
        self.mat[rec_idx as usize * self.num_inputs + in_idx as usize]
    }

    /// Number of missing outputs (rows).
    pub fn num_rec(&self) -> usize {
        self.num_rec
    }

    /// Total input columns.
    pub fn num_inputs(&self) -> usize {
        self.num_inputs
    }
}

/// row_dst ^= row_src * coeff across the full row width.
/// Rows must differ. Operates on the flat row-major matrix.
fn row_muladd_inplace(mat: &mut [u16], dst: usize, src: usize, stride: usize, lt: &[u16; 512]) {
    debug_assert_ne!(dst, src);
    let (lo, hi) = if dst < src { (dst, src) } else { (src, dst) };
    let (before, after) = mat.split_at_mut(hi * stride);
    let row_lo = &mut before[lo * stride..lo * stride + stride];
    let row_hi = &mut after[..stride];
    let (dst_row, src_row) = if dst < src { (row_lo, row_hi) } else { (row_hi, row_lo) };
    row_muladd(dst_row, src_row, lt);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gf::{gf16_mul, gfmat_coeff};

    /// Textbook Gaussian elimination solver over GF(2^16), written
    /// independently of the in-place algorithm under test. Solves M*x = b for
    /// the missing blocks given the full equation system, and returns the
    /// reconstruction factors for every input column.
    fn reference_factors(
        input_valid: &[bool],
        exponents: &[u16],
    ) -> Option<Vec<Vec<u16>>> {
        let num_inputs = input_valid.len();
        let valid_count = input_valid.iter().filter(|&&v| v).count();
        let num_rec = num_inputs - valid_count;
        if num_rec == 0 || num_rec > exponents.len() {
            return None;
        }
        let mut exp: Vec<u16> = exponents[..num_rec].to_vec();
        exp.sort_unstable();

        // Build the num_rec x num_rec system: rows are recovery equations,
        // unknowns are missing inputs. Augment with num_inputs rhs columns:
        //   rhs for recovery input s = identity column s
        //   rhs for valid input i    = coeff(i, exp_r) (moved to rhs by XOR)
        // Solve M * X = A by Gauss-Jordan with full pivoting-free inversion.
        let missing: Vec<usize> = (0..num_inputs).filter(|&i| !input_valid[i]).collect();
        let valid: Vec<usize> = (0..num_inputs).filter(|&i| input_valid[i]).collect();

        // sys[row][col] for col in 0..num_rec: missing-input coefficients
        // aug[row][num_inputs]: right-hand side coefficients per input column
        let mut sys = vec![vec![0u16; num_rec]; num_rec];
        let mut aug = vec![vec![0u16; num_inputs]; num_rec];
        for row in 0..num_rec {
            for (col, &m) in missing.iter().enumerate() {
                sys[row][col] = gfmat_coeff(m as u16, exp[row]);
            }
            for (vi, &v) in valid.iter().enumerate() {
                aug[row][vi] = gfmat_coeff(v as u16, exp[row]);
            }
            for s in 0..num_rec {
                aug[row][valid_count + s] = if s == row { 1 } else { 0 };
            }
        }

        // Gauss-Jordan invert sys, applying operations to aug.
        for k in 0..num_rec {
            let pivot = sys[k][k];
            if pivot == 0 {
                return None; // singular with this exponent set
            }
            let inv = gf16_recip(pivot);
            for col in 0..num_rec {
                sys[k][col] = gf16_mul(sys[k][col], inv);
            }
            for col in 0..num_inputs {
                aug[k][col] = gf16_mul(aug[k][col], inv);
            }
            for i in 0..num_rec {
                if i == k {
                    continue;
                }
                let c = sys[i][k];
                if c == 0 {
                    continue;
                }
                for col in 0..num_rec {
                    sys[i][col] ^= gf16_mul(c, sys[k][col]);
                }
                for col in 0..num_inputs {
                    aug[i][col] ^= gf16_mul(c, aug[k][col]);
                }
            }
        }
        // aug now holds the reconstruction factors: output row m, input col.
        Some(aug)
    }

    /// Simple deterministic PRNG (xorshift) for reproducible tests.
    struct XorShift(u64);
    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    fn random_case(seed: u64, num_inputs: usize, num_missing: usize, extra_rec: usize) {
        let mut rng = XorShift(seed);
        // choose distinct missing positions
        let mut input_valid = vec![true; num_inputs];
        let mut chosen = 0;
        while chosen < num_missing {
            let pos = (rng.next() as usize) % num_inputs;
            if input_valid[pos] {
                input_valid[pos] = false;
                chosen += 1;
            }
        }
        let valid_count = num_inputs - num_missing;
        // recovery exponents: enough distinct values, plus spares
        let mut exponents: Vec<u16> = Vec::new();
        let mut e = 0u16;
        while exponents.len() < num_missing + extra_rec {
            if !exponents.contains(&e) {
                exponents.push(e);
            }
            e = e.wrapping_add((rng.next() as u16) % 7 + 1);
        }

        let result = RecMatrix::compute(&input_valid, &exponents);
        let reference = reference_factors(&input_valid, &exponents);
        // implementations must agree on whether the system is invertible in
        // diagonal pivot order
        assert_eq!(
            result.is_ok(),
            reference.is_some(),
            "seed {} num_inputs {} missing {}: invertibility disagreement",
            seed,
            num_inputs,
            num_missing
        );
        let matrix = match result {
            Ok(m) => m,
            Err(_) => return,
        };
        let reference = reference.unwrap();

        for rec in 0..num_missing {
            for inp in 0..valid_count + num_missing {
                assert_eq!(
                    matrix.get_factor(inp as u16, rec as u16),
                    reference[rec][inp],
                    "seed {} num_inputs {} missing {} rec {} inp {}",
                    seed,
                    num_inputs,
                    num_missing,
                    rec,
                    inp
                );
            }
        }
    }

    #[test]
    fn matches_reference_small() {
        for seed in 1..40u64 {
            random_case(seed, 6, 2, 0);
            random_case(seed + 1000, 10, 3, 2);
            random_case(seed + 2000, 5, 1, 0);
        }
    }

    #[test]
    fn matches_reference_medium() {
        for seed in 100..110u64 {
            random_case(seed, 40, 8, 3);
        }
    }

    #[test]
    fn reconstructs_missing_data() {
        // End-to-end mathematical identity: random source data, compute
        // recovery data, drop missing inputs, reconstruct via factors.
        let mut rng = XorShift(42);
        let num_inputs = 12usize;
        let num_missing = 4usize;
        let block_words = 16usize;
        let input_valid: Vec<bool> = {
            let mut v = vec![true; num_inputs];
            for pos in [1, 4, 7, 10] {
                v[pos] = false;
            }
            v
        };
        let valid_count = num_inputs - num_missing;
        let exponents: Vec<u16> = vec![0, 1, 2, 3, 4, 5];

        // random source data
        let src: Vec<Vec<u16>> = (0..num_inputs)
            .map(|_| (0..block_words).map(|_| rng.next() as u16).collect())
            .collect();
        // recovery data for num_missing exponents
        let rec_data: Vec<Vec<u16>> = exponents[..num_missing]
            .iter()
            .map(|&exp| {
                let mut out = vec![0u16; block_words];
                for (i, s) in src.iter().enumerate() {
                    let coeff = gfmat_coeff(i as u16, exp);
                    for (o, &w) in out.iter_mut().zip(s.iter()) {
                        *o ^= gf16_mul(coeff, w);
                    }
                }
                out
            })
            .collect();

        let matrix = RecMatrix::compute(&input_valid, &exponents).expect("invertible");

        // feed inputs valid-first, then recovery inputs, exactly like the
        // repair engine will
        let mut inputs: Vec<&Vec<u16>> = Vec::new();
        for (i, s) in src.iter().enumerate() {
            if input_valid[i] {
                inputs.push(s);
            }
        }
        for r in rec_data.iter() {
            inputs.push(r);
        }
        assert_eq!(inputs.len(), valid_count + num_missing);

        let missing_positions: Vec<usize> = (0..num_inputs).filter(|&i| !input_valid[i]).collect();
        for m in 0..num_missing {
            let mut reconstructed = vec![0u16; block_words];
            for inp in 0..inputs.len() {
                let f = matrix.get_factor(inp as u16, m as u16);
                if f != 0 {
                    for (o, &w) in reconstructed.iter_mut().zip(inputs[inp].iter()) {
                        *o ^= gf16_mul(f, w);
                    }
                }
            }
            assert_eq!(
                reconstructed, src[missing_positions[m]],
                "missing block {} not reconstructed",
                m
            );
        }
    }

    #[test]
    fn rejects_bad_inputs() {
        assert_eq!(
            RecMatrix::compute(&[true, true], &[0]).unwrap_err(),
            InvertError::NothingToDo
        );
        assert_eq!(
            RecMatrix::compute(&[true, false, false], &[0]).unwrap_err(),
            InvertError::NotEnoughRecovery
        );
    }

    #[test]
    fn sequential_exponents_common_case() {
        // real-world repair: recovery exponents are typically 0..n sequential
        for num_missing in [1usize, 2, 5, 17, 64] {
            for num_inputs in [num_missing + 1, num_missing * 3, 200] {
                let mut input_valid = vec![true; num_inputs];
                for i in 0..num_missing {
                    input_valid[i * num_inputs / num_missing] = false;
                }
                let exponents: Vec<u16> = (0..num_missing as u16).collect();
                let matrix = RecMatrix::compute(&input_valid, &exponents)
                    .expect("sequential exponents must invert");
                assert_eq!(matrix.num_rec(), num_missing);
            }
        }
    }

    #[test]
    fn recip_correct() {
        use crate::gf::gf16_recip;
        for &x in &[1u16, 2, 3, 0x1234, 0x8000, 0xffff] {
            assert_eq!(gf16_mul(x, gf16_recip(x)), 1, "recip of {:x}", x);
        }
    }
}
