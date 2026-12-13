//! Systematic Reed-Solomon erasure code over GF(2^8) producing the wfb-ng FEC
//! bytes.
//!
//! The generator starts from an `n`×`k` Vandermonde matrix whose rows evaluate
//! the points 0, 1, alpha, alpha^2, … and multiplies it by the inverse of its top
//! `k`×`k` block, so fragments `0..k` are the data itself and fragments `k..n`
//! are parity. Any `k` of the `n` fragments recover the block.

use crate::gf;

/// Parameter or index-set error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FecError {
    #[error("invalid FEC parameters k={k} n={n} (need 1 <= k <= n)")]
    BadParams { k: u8, n: u8 },
    #[error("expected {expected} blocks, got {got}")]
    BlockCount { expected: usize, got: usize },
    #[error("invalid fragment index set for decode")]
    BadIndex,
}

/// One `(k, n)` code instance.
#[derive(Debug, Clone)]
pub struct Fec {
    k: usize,
    n: usize,
    /// Parity rows of the generator, `(n - k)`×`k`, row-major.
    parity_rows: Vec<u8>,
}

impl Fec {
    pub fn new(k: u8, n: u8) -> Result<Self, FecError> {
        if k == 0 || k > n {
            return Err(FecError::BadParams { k, n });
        }
        let (ku, nu) = (usize::from(k), usize::from(n));
        let vdm = |row: usize, col: usize| -> u8 {
            if row == 0 {
                u8::from(col == 0)
            } else {
                gf::exp((row - 1) * col)
            }
        };
        let mut top_inv = vec![0u8; ku * ku];
        for r in 0..ku {
            for c in 0..ku {
                top_inv[r * ku + c] = vdm(r, c);
            }
        }
        if !gf::invert(&mut top_inv, ku) {
            return Err(FecError::BadParams { k, n });
        }
        let mut parity_rows = vec![0u8; (nu - ku) * ku];
        for r in ku..nu {
            for c in 0..ku {
                let mut acc = 0u8;
                for i in 0..ku {
                    acc ^= gf::mul(vdm(r, i), top_inv[i * ku + c]);
                }
                parity_rows[(r - ku) * ku + c] = acc;
            }
        }
        Ok(Self {
            k: ku,
            n: nu,
            parity_rows,
        })
    }

    pub fn k(&self) -> usize {
        self.k
    }

    pub fn n(&self) -> usize {
        self.n
    }

    /// Computes the `n - k` parity fragments of `data` (exactly `k` primaries),
    /// each `sz` bytes. A primary shorter than `sz` counts as zero-padded.
    pub fn encode<D: AsRef<[u8]>>(
        &self,
        data: &[D],
        parity: &mut [Vec<u8>],
        sz: usize,
    ) -> Result<(), FecError> {
        check_count(self.k, data.len())?;
        check_count(self.n - self.k, parity.len())?;
        for (i, out) in parity.iter_mut().enumerate() {
            out.clear();
            out.resize(sz, 0);
            let row = &self.parity_rows[i * self.k..(i + 1) * self.k];
            for (src, &coef) in data.iter().zip(row) {
                let src = src.as_ref();
                let len = src.len().min(sz);
                gf::addmul(&mut out[..len], &src[..len], coef);
            }
        }
        Ok(())
    }

    /// Recovers missing primaries.
    ///
    /// `inputs[i]` holds fragment `index[i]`: either primary `i` itself
    /// (`index[i] == i`) or a parity fragment (`k <= index[i] < n`) standing in
    /// for missing primary `i`. Inputs shorter than `sz` count as zero-padded.
    /// One recovered primary per parity input is written to `out`, in ascending
    /// primary order, each `sz` bytes.
    pub fn decode<D: AsRef<[u8]>>(
        &self,
        inputs: &[D],
        index: &[usize],
        out: &mut [Vec<u8>],
        sz: usize,
    ) -> Result<(), FecError> {
        let k = self.k;
        check_count(k, inputs.len())?;
        check_count(k, index.len())?;
        let mut seen = [false; 256];
        let mut missing = 0;
        for (i, &idx) in index.iter().enumerate() {
            let valid = idx == i || (idx >= k && idx < self.n && !seen[idx]);
            if !valid {
                return Err(FecError::BadIndex);
            }
            seen[idx] = true;
            missing += usize::from(idx >= k);
        }
        check_count(missing, out.len())?;

        let mut matrix = vec![0u8; k * k];
        for (i, &idx) in index.iter().enumerate() {
            let row = &mut matrix[i * k..(i + 1) * k];
            if idx < k {
                row[i] = 1;
            } else {
                row.copy_from_slice(&self.parity_rows[(idx - k) * k..(idx - k + 1) * k]);
            }
        }
        if !gf::invert(&mut matrix, k) {
            return Err(FecError::BadIndex);
        }

        let mut outs = out.iter_mut();
        for (i, _) in index.iter().enumerate().filter(|(_, &idx)| idx >= k) {
            let Some(dst) = outs.next() else {
                return Err(FecError::BadIndex);
            };
            dst.clear();
            dst.resize(sz, 0);
            for (src, &coef) in inputs.iter().zip(&matrix[i * k..(i + 1) * k]) {
                let src = src.as_ref();
                let len = src.len().min(sz);
                gf::addmul(&mut dst[..len], &src[..len], coef);
            }
        }
        Ok(())
    }
}

fn check_count(expected: usize, got: usize) -> Result<(), FecError> {
    if expected == got {
        Ok(())
    } else {
        Err(FecError::BlockCount { expected, got })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_params() {
        assert_eq!(
            Fec::new(0, 2).unwrap_err(),
            FecError::BadParams { k: 0, n: 2 }
        );
        assert_eq!(
            Fec::new(3, 2).unwrap_err(),
            FecError::BadParams { k: 3, n: 2 }
        );
        assert!(Fec::new(255, 255).is_ok());
    }

    #[test]
    fn any_k_of_n_recover_the_block() {
        let fec = Fec::new(4, 7).unwrap();
        let data: Vec<Vec<u8>> = (0..4u8)
            .map(|i| {
                (0..40)
                    .map(|j| i.wrapping_mul(31).wrapping_add(j))
                    .collect()
            })
            .collect();
        let mut parity = vec![Vec::new(); 3];
        fec.encode(&data, &mut parity, 40).unwrap();
        // Lose primaries 1 and 3, stand in parity 6 and 4.
        let inputs = [&data[0][..], &parity[2][..], &data[2][..], &parity[0][..]];
        let mut out = vec![Vec::new(); 2];
        fec.decode(&inputs, &[0, 6, 2, 4], &mut out, 40).unwrap();
        assert_eq!(out[0], data[1]);
        assert_eq!(out[1], data[3]);
    }

    #[test]
    fn decode_rejects_misplaced_or_repeated_indices() {
        let fec = Fec::new(2, 4).unwrap();
        let blocks = [vec![0u8; 8], vec![0u8; 8]];
        let mut out = vec![Vec::new(); 2];
        assert_eq!(
            fec.decode(&blocks, &[1, 0], &mut out[..0], 8),
            Err(FecError::BadIndex)
        );
        assert_eq!(
            fec.decode(&blocks, &[3, 3], &mut out, 8),
            Err(FecError::BadIndex)
        );
    }
}
