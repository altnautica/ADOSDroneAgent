//! Arithmetic in GF(2^8) over x^8 + x^4 + x^3 + x^2 + 1 (0x11d), generator
//! alpha = x. Tables are built at compile time.

/// Low byte of the field polynomial (the x^8 term is implicit).
const POLY_LOW: u8 = 0x1d;

struct Tables {
    /// `exp[i]` = alpha^i, doubled so `exp[a + b]` needs no reduction.
    exp: [u8; 510],
    /// `log[x]` = i with alpha^i = x; `log[0]` is unused.
    log: [u8; 256],
}

const fn build_tables() -> Tables {
    let mut exp = [0u8; 510];
    let mut log = [0u8; 256];
    let mut x: u8 = 1;
    let mut i = 0;
    while i < 255 {
        exp[i] = x;
        exp[i + 255] = x;
        log[x as usize] = i as u8;
        let carry = x & 0x80 != 0;
        x <<= 1;
        if carry {
            x ^= POLY_LOW;
        }
        i += 1;
    }
    Tables { exp, log }
}

const TABLES: Tables = build_tables();

const fn build_mul() -> [[u8; 256]; 256] {
    let mut mul = [[0u8; 256]; 256];
    let mut a = 1;
    while a < 256 {
        let mut b = 1;
        while b < 256 {
            let idx = TABLES.log[a] as usize + TABLES.log[b] as usize;
            mul[a][b] = TABLES.exp[idx];
            b += 1;
        }
        a += 1;
    }
    mul
}

/// Full multiplication table; row `c` maps `x` to `c * x`.
static MUL: [[u8; 256]; 256] = build_mul();

/// alpha^i for any non-negative `i`.
pub(crate) fn exp(i: usize) -> u8 {
    TABLES.exp[i % 255]
}

pub(crate) fn mul(a: u8, b: u8) -> u8 {
    MUL[a as usize][b as usize]
}

/// Multiplicative inverse; `a` must be non-zero.
pub(crate) fn inv(a: u8) -> u8 {
    TABLES.exp[255 - TABLES.log[a as usize] as usize]
}

/// `dst[i] ^= c * src[i]` over the shorter of the two slices.
pub(crate) fn addmul(dst: &mut [u8], src: &[u8], c: u8) {
    if c == 0 {
        return;
    }
    let row = &MUL[c as usize];
    for (d, s) in dst.iter_mut().zip(src) {
        *d ^= row[*s as usize];
    }
}

/// Replaces the row-major `k`×`k` matrix `m` with its inverse.
/// Returns false, leaving `m` unspecified, when the matrix is singular.
pub(crate) fn invert(m: &mut [u8], k: usize) -> bool {
    let mut inv_m = vec![0u8; k * k];
    for i in 0..k {
        inv_m[i * k + i] = 1;
    }
    for col in 0..k {
        let Some(pivot) = (col..k).find(|&r| m[r * k + col] != 0) else {
            return false;
        };
        if pivot != col {
            swap_rows(m, k, pivot, col);
            swap_rows(&mut inv_m, k, pivot, col);
        }
        let scale = inv(m[col * k + col]);
        for c in 0..k {
            m[col * k + c] = mul(m[col * k + c], scale);
            inv_m[col * k + c] = mul(inv_m[col * k + c], scale);
        }
        for row in 0..k {
            let factor = m[row * k + col];
            if row == col || factor == 0 {
                continue;
            }
            eliminate(m, k, row, col, factor);
            eliminate(&mut inv_m, k, row, col, factor);
        }
    }
    m.copy_from_slice(&inv_m);
    true
}

fn swap_rows(m: &mut [u8], k: usize, a: usize, b: usize) {
    for c in 0..k {
        m.swap(a * k + c, b * k + c);
    }
}

/// `row ^= factor * pivot_row`.
fn eliminate(m: &mut [u8], k: usize, row: usize, pivot_row: usize, factor: u8) {
    let (dst, src) = if row < pivot_row {
        let (head, tail) = m.split_at_mut(pivot_row * k);
        (&mut head[row * k..row * k + k], &tail[..k])
    } else {
        let (head, tail) = m.split_at_mut(row * k);
        (&mut tail[..k], &head[pivot_row * k..pivot_row * k + k])
    };
    addmul(dst, src, factor);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_axioms_hold_for_every_element() {
        for a in 1..=255u8 {
            assert_eq!(mul(a, inv(a)), 1, "inverse of {a}");
            assert_eq!(mul(a, 1), a);
            assert_eq!(mul(a, 0), 0);
        }
        // x^8 reduces to the low polynomial byte.
        assert_eq!(exp(8), POLY_LOW);
        assert_eq!(exp(255), 1);
    }

    #[test]
    fn invert_round_trips_and_detects_singular() {
        let original = [2u8, 3, 1, 7, 9, 4, 5, 6, 8];
        let mut m = original;
        assert!(invert(&mut m, 3));
        // original * inverse = identity
        for r in 0..3 {
            for c in 0..3 {
                let mut acc = 0u8;
                for i in 0..3 {
                    acc ^= mul(original[r * 3 + i], m[i * 3 + c]);
                }
                assert_eq!(acc, u8::from(r == c));
            }
        }
        let mut singular = [1u8, 2, 1, 2];
        assert!(!invert(&mut singular, 2));
    }
}
