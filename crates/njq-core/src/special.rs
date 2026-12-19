// Copyright (c) 2026 Qianqian Fang. All rights reserved.
// Dual-licensed under BSD-3-Clause or GPL-3.0-or-later; see LICENSE_BSD.txt and LICENSE_GPLv3.txt.

//! The C library's special functions jq offers, which Rust's standard
//! library lacks: the error functions `erf`, `erfc` and the Bessel functions
//! of the first and second kinds `j0 j1 jn y0 y1 yn`, written out here.
//!
//! - erf: for |x| < 2.5 the series e^(-x²) Σ 2^k x^(2k+1) / (2k+1)!!, whose
//!   terms are all positive; beyond, 1 - erfc.
//! - erfc: for x >= 0.75 a continued fraction (Lentz), so tiny tails keep
//!   their relative precision; below, 1 - erf; for x < 0, 2 - erfc(-x).
//! - J_n: Miller's backward recurrence, normalized by J0 + 2 Σ J_2k = 1
//!   (stable for every order), up to x = 25 or while n >= x; beyond, Hankel's
//!   asymptotic expansion for J0 and J1, then forward recurrence.
//! - Y0: Neumann's series in the J's, (2/π)(ln(x/2) + γ) J0 - (4/π) Σ (-1)^k
//!   J_2k / k; Y1 = -Y0' from it term by term; Y_n by forward recurrence,
//!   which is stable for Y; beyond x = 25 the asymptotic expansion.
//!
//! The results agree with glibc's to 13 significant digits or better (erf and
//! erfc to 14),
//! except near the zeros of the Bessel functions, where any method's relative
//! error grows.

use std::f64::consts::{FRAC_2_SQRT_PI, PI};

/// The Euler-Mascheroni constant. `std::f64::consts::EULER_GAMMA` is newer
/// than the Rust njq supports (1.82), so it is written out here.
#[allow(clippy::approx_constant)]
const EULER: f64 = 0.577_215_664_901_532_9;
/// Above this, J0, J1, Y0, Y1 come from the asymptotic expansion.
const ASYMPTOTIC: f64 = 25.0;

/// erf(x) = 2/√π ∫0..x e^(-t²) dt
pub fn erf(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let a = x.abs();
    let r = if a < 2.5 {
        erf_series(a)
    } else {
        1.0 - erfc_cf(a)
    };
    r.copysign(x)
}

/// erfc(x) = 1 - erf(x), accurate in its tail
pub fn erfc(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x < 0.0 {
        return 2.0 - erfc(-x);
    }
    if x < 0.75 {
        1.0 - erf_series(x)
    } else {
        erfc_cf(x)
    }
}

/// erf for 0 <= x < 2.5: 2/√π e^(-x²) Σ 2^k x^(2k+1) / (1·3·…·(2k+1)).
fn erf_series(x: f64) -> f64 {
    if x == 0.0 {
        return 0.0;
    }
    let x2 = x * x;
    let mut term = x;
    let mut sum = x;
    let mut k = 0.0;
    loop {
        k += 1.0;
        term *= 2.0 * x2 / (2.0 * k + 1.0);
        sum += term;
        if term <= sum * 1e-17 {
            break;
        }
    }
    FRAC_2_SQRT_PI * (-x2).exp() * sum
}

/// erfc for x >= 0.75: e^(-x²)/√π · 1/(x + (1/2)/(x + 1/(x + (3/2)/(x + …)))),
/// by the modified Lentz method.
fn erfc_cf(x: f64) -> f64 {
    if x > 27.3 {
        return 0.0; // below the smallest double
    }
    let tiny = 1e-300;
    let mut f = x;
    let mut c = x;
    let mut d = 0.0;
    for k in 1..5000 {
        let a = k as f64 / 2.0;
        d = x + a * d;
        d = if d.abs() < tiny { tiny } else { d };
        c = x + a / c;
        c = if c.abs() < tiny { tiny } else { c };
        d = 1.0 / d;
        let delta = c * d;
        f *= delta;
        if (delta - 1.0).abs() < 1e-16 {
            break;
        }
    }
    (-x * x).exp() / (f * PI.sqrt())
}

/// J_0 .. J_m at x > 0 by Miller's backward recurrence, normalized; the
/// vector runs on past m, as far as the recurrence started (for the series
/// of Y0 and Y1).
fn miller(m: usize, x: f64) -> Vec<f64> {
    let top = (m as f64).max(x);
    let mut n = (top + 30.0 + (50.0 * top).sqrt()) as usize;
    n += n % 2; // even, so the normalization sum ends on an even order
    let mut j = vec![0.0f64; n + 2];
    j[n] = 1e-300;
    for k in (1..=n).rev() {
        j[k - 1] = 2.0 * k as f64 / x * j[k] - j[k + 1];
        if j[k - 1].abs() > 1e250 {
            for v in j[k - 1..].iter_mut() {
                *v *= 1e-250;
            }
        }
    }
    let norm = j[0] + 2.0 * j.iter().skip(2).step_by(2).sum::<f64>();
    j.iter_mut().for_each(|v| *v /= norm);
    j
}

/// Hankel's expansion for order 0 or 1 at large x: (J, Y).
fn asymptotic(nu: u32, x: f64) -> (f64, f64) {
    let mu = 4.0 * (nu * nu) as f64;
    let (mut p, mut q) = (1.0, 0.0);
    let mut t = 1.0f64;
    let mut last = f64::INFINITY;
    for k in 1..60 {
        t *= (mu - ((2 * k - 1) * (2 * k - 1)) as f64) / (k as f64 * 8.0 * x);
        if t.abs() > last || t == 0.0 {
            break; // the series starts to diverge
        }
        last = t.abs();
        match k % 4 {
            1 => q += t,
            2 => p -= t,
            3 => q -= t,
            _ => p += t,
        }
        if t.abs() < 1e-17 {
            break;
        }
    }
    // cos and sin of x - (nu/2 + 1/4) π, from those of x
    let (s, c) = x.sin_cos();
    let r = std::f64::consts::FRAC_1_SQRT_2;
    let (cc, ss) = if nu == 0 {
        ((c + s) * r, (s - c) * r)
    } else {
        ((s - c) * r, (-s - c) * r)
    };
    let a = (2.0 / (PI * x)).sqrt();
    (a * (p * cc - q * ss), a * (p * ss + q * cc))
}

/// J_n(x) for n >= 0, x > 0.
fn j_pos(n: usize, x: f64) -> f64 {
    if x > ASYMPTOTIC && (n as f64) < x {
        let (mut a, _) = asymptotic(0, x);
        if n == 0 {
            return a;
        }
        let (mut b, _) = asymptotic(1, x);
        for k in 1..n {
            let c = 2.0 * k as f64 / x * b - a;
            a = b;
            b = c;
        }
        return b;
    }
    miller_one(n, x)
}

/// J_n(x) alone by Miller's recurrence, in constant memory: the running
/// values, the one at n, and the normalization sum. Zero at once where
/// |J_n(x)| <= (x/2)^n / n! is below the smallest double.
fn miller_one(m: usize, x: f64) -> f64 {
    let n = m as f64;
    if n > 2.0 * x && n > 1.0 {
        // Stirling's lower bound on ln n!
        let ln_fact = n * n.ln() - n + 0.5 * (2.0 * PI * n).ln();
        if n * (x / 2.0).ln() - ln_fact < -746.0 {
            return 0.0;
        }
    }
    let top = n.max(x);
    let mut start = (top + 30.0 + (50.0 * top).sqrt()) as usize;
    start += start % 2;
    let (mut hi, mut cur) = (0.0f64, 1e-300f64); // J_{k+1}, J_k at k = start
    let mut at_m = if start == m { cur } else { 0.0 };
    let mut sum = 0.0; // J_2 + J_4 + ... (J_0 added at the end)
    for k in (1..=start).rev() {
        let lo = 2.0 * k as f64 / x * cur - hi;
        hi = cur;
        cur = lo; // now J_{k-1}
        if (k - 1) % 2 == 0 && k - 1 > 0 {
            sum += cur;
        }
        if k - 1 == m {
            at_m = cur;
        }
        if cur.abs() > 1e250 {
            cur *= 1e-250;
            hi *= 1e-250;
            sum *= 1e-250;
            at_m *= 1e-250;
        }
    }
    at_m / (cur + 2.0 * sum)
}

/// J_n(x), for any integer order and real x.
pub fn jn(n: i64, x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x.is_infinite() {
        return 0.0;
    }
    let m = n.unsigned_abs() as usize;
    let mut sign = if n < 0 && m % 2 == 1 { -1.0 } else { 1.0 };
    if x < 0.0 && m % 2 == 1 {
        sign = -sign;
    }
    let a = x.abs();
    if a == 0.0 {
        return if m == 0 { 1.0 } else { 0.0 * sign };
    }
    sign * j_pos(m, a)
}

pub fn j0(x: f64) -> f64 {
    jn(0, x)
}

pub fn j1(x: f64) -> f64 {
    jn(1, x)
}

/// (Y0, Y1) at x > 0.
fn y01(x: f64) -> (f64, f64) {
    if x > ASYMPTOTIC {
        return (asymptotic(0, x).1, asymptotic(1, x).1);
    }
    let j = miller(1, x);
    let l = (x / 2.0).ln() + EULER;
    let mut s0 = 0.0; // Σ (-1)^k J_2k / k
    let mut s1 = 0.0; // Σ (-1)^k (J_2k-1 - J_2k+1) / 2k
    let mut k = 1;
    while 2 * k + 1 < j.len() {
        let sign = if k % 2 == 1 { -1.0 } else { 1.0 };
        s0 += sign * j[2 * k] / k as f64;
        s1 += sign * (j[2 * k - 1] - j[2 * k + 1]) / (2 * k) as f64;
        k += 1;
    }
    let y0 = 2.0 / PI * l * j[0] - 4.0 / PI * s0;
    // Y1 = -Y0', the derivative taken term by term
    let y1 = -2.0 / PI * j[0] / x + 2.0 / PI * l * j[1] + 4.0 / PI * s1;
    (y0, y1)
}

/// Y_n(x), for any integer order; NaN for x < 0, -inf at 0.
pub fn yn(n: i64, x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return 0.0;
    }
    let m = n.unsigned_abs();
    let sign = if n < 0 && m % 2 == 1 { -1.0 } else { 1.0 };
    let (mut a, mut b) = y01(x);
    if m == 0 {
        return a;
    }
    for k in 1..m {
        let c = 2.0 * k as f64 / x * b - a;
        a = b;
        b = c;
        if b == f64::NEG_INFINITY {
            break;
        }
    }
    sign * b
}

pub fn y0(x: f64) -> f64 {
    yn(0, x)
}

pub fn y1(x: f64) -> f64 {
    yn(1, x)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, rel: f64) -> bool {
        a == b || (a - b).abs() <= rel * b.abs().max(1e-300)
    }

    #[test]
    fn known_values() {
        // the values of glibc's functions (through jq 1.7.1)
        for (x, e) in [
            (0.5, 0.5204998778130465),
            (1.0, 0.8427007929497149),
            (2.0, 0.9953222650189527),
            (3.0, 0.9999779095030014),
            (-0.1, -0.1124629160182849),
        ] {
            assert!(close(erf(x), e, 2e-15), "erf({x}) = {}", erf(x));
        }
        for (x, e) in [
            (0.5, 0.4795001221869535),
            (3.0, 2.2090496998585438e-05),
            (6.0, 2.1519736712498916e-17),
            (10.0, 2.088487583762545e-45),
            (-1.0, 1.842700792949715),
        ] {
            assert!(close(erfc(x), e, 1e-14), "erfc({x}) = {}", erfc(x));
        }
        for (f, x, e) in [
            (j0 as fn(f64) -> f64, 1.0, 0.7651976865579666),
            (j0, 10.0, -0.2459357644513483),
            (j0, 30.0, -0.08636798358104021),
            (j1, 1.0, 0.4400505857449335),
            (j1, 7.0, -0.004682823482345837),
            (y0, 1.0, 0.08825696421567698),
            (y0, 10.0, 0.055671167283599395),
            (y1, 1.0, -0.7812128213002887),
            (y1, 40.0, -0.005793505821549633),
        ] {
            assert!(close(f(x), e, 1e-13), "f({x}) = {} want {e}", f(x));
        }
        assert!(close(jn(2, 1.0), 0.11490348493190049, 1e-13));
        assert!(close(jn(5, 30.0), -0.14324029551207706, 1e-13));
        assert!(close(jn(50, 1.0), 2.9060049481732396e-80, 1e-13));
        assert!(close(yn(2, 1.0), -1.6506826068162543, 1e-13));
        assert!(close(yn(5, 30.0), 0.031627359289264426, 1e-12));
        assert_eq!(jn(-1, 1.0), -j1(1.0));
        assert_eq!(j1(-1.0), -j1(1.0));
        assert_eq!(y0(0.0), f64::NEG_INFINITY);
        assert!(y0(-1.0).is_nan());
        assert_eq!(j0(0.0), 1.0);
        assert_eq!(erf(0.0), 0.0);
        assert_eq!(erf(f64::INFINITY), 1.0);
        assert_eq!(erfc(f64::NEG_INFINITY), 2.0);
        assert_eq!(erfc(30.0), 0.0);
        // huge orders: underflow at once, or constant memory
        assert_eq!(jn(2147483647, 1.0), 0.0);
        assert_eq!(jn(-2147483648, 1.0), 0.0);
        assert!(jn(3000, 2500.0).abs() < 1.0);
        assert_eq!(j0(f64::INFINITY), 0.0);
    }
}
