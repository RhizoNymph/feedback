//! Julia-set maths for the Julia modulator (ADR-51): features of the set for a constant `c`
//! that are cheap and exact to compute, so the render thread, the audio thread and export all
//! agree without exchanging values.
//!
//! Everything here is about the *critical orbit*, z₀ = 0, zₙ₊₁ = zₙ² + c. Its fate decides
//! the shape of the Julia set: bounded → the set is connected (c is in the Mandelbrot set);
//! escaping → the set is Cantor dust. When it is bounded it usually settles into a cycle,
//! whose period is the number of "arms" meeting at the set's pinch points.

/// Iterations before an orbit counts as bounded.
pub const MAX_ITER: u32 = 256;
/// |z| beyond which an orbit has escaped.
const ESCAPE_RADIUS: f64 = 2.0;
/// Longest cycle `period` looks for.
pub const MAX_PERIOD: u32 = 16;
/// Steps the orbit is given to fall onto its cycle before `period` looks for one; orbit
/// patterns that follow the period start here.
pub const SETTLE: u32 = 400;

#[derive(Clone, Copy)]
struct C(f64, f64);

impl C {
    fn step(self, c: C) -> C {
        C(self.0 * self.0 - self.1 * self.1 + c.0, 2.0 * self.0 * self.1 + c.1)
    }
    fn norm2(self) -> f64 {
        self.0 * self.0 + self.1 * self.1
    }
}

fn c_of(c: [f32; 2]) -> C {
    C(c[0] as f64, c[1] as f64)
}

/// Whether the critical orbit stays bounded: the Julia set is connected.
pub fn connected(c: [f32; 2]) -> bool {
    escape_time(c).is_none()
}

/// Smooth iteration count at which the critical orbit escapes, or `None` if it stays bounded.
pub fn escape_time(c: [f32; 2]) -> Option<f32> {
    let c = c_of(c);
    let mut z = C(0.0, 0.0);
    for n in 0..MAX_ITER {
        z = z.step(c);
        let r2 = z.norm2();
        if r2 > ESCAPE_RADIUS * ESCAPE_RADIUS {
            // Continuous escape count (removes the banding of the integer count).
            let nu = (r2.ln() * 0.5 / ESCAPE_RADIUS.ln()).log2();
            return Some((n as f64 + 1.0 - nu).max(0.0) as f32);
        }
    }
    None
}

/// How close the set is to breaking apart, 0..1: 1 when connected, rising towards 1 as `c`
/// nears the Mandelbrot boundary from outside, near 0 far away.
pub fn tension(c: [f32; 2]) -> f32 {
    match escape_time(c) {
        None => 1.0,
        // Log-scaled so the many slow escapes near the boundary spread across the range.
        Some(n) => ((1.0 + n).ln() / (1.0 + MAX_ITER as f32).ln()).clamp(0.0, 1.0),
    }
}

/// Period of the cycle the critical orbit settles into (1..=MAX_PERIOD), or `None` when it
/// escapes or doesn't settle (chaotic, or a longer cycle).
pub fn period(c: [f32; 2]) -> Option<u32> {
    let cc = c_of(c);
    let mut z = C(0.0, 0.0);
    // Let the orbit fall onto its attractor first.
    for _ in 0..SETTLE {
        z = z.step(cc);
        if z.norm2() > 4.0 {
            return None;
        }
    }
    let start = z;
    for p in 1..=MAX_PERIOD {
        z = z.step(cc);
        let d = C(z.0 - start.0, z.1 - start.1);
        if d.norm2() < 1e-10 {
            return Some(p);
        }
    }
    None
}

/// zₖ of the critical orbit (z₁ = c), and whether it is still bounded at that step. Once
/// escaped the orbit stops moving (it would only run off to infinity).
pub fn orbit_point(c: [f32; 2], k: u32) -> ([f32; 2], bool) {
    let cc = c_of(c);
    let mut z = C(0.0, 0.0);
    for _ in 0..k {
        let next = z.step(cc);
        if next.norm2() > ESCAPE_RADIUS * ESCAPE_RADIUS {
            return ([next.0 as f32, next.1 as f32], false);
        }
        z = next;
    }
    ([z.0 as f32, z.1 as f32], true)
}

/// The angle of a point as 0..1, counter-clockwise from the positive real axis.
pub fn angle01(z: [f32; 2]) -> f32 {
    (z[1].atan2(z[0]) / std::f32::consts::TAU).rem_euclid(1.0)
}

/// Distance from the origin, scaled so the escape radius is 1.
pub fn radius01(z: [f32; 2]) -> f32 {
    ((z[0] * z[0] + z[1] * z[1]).sqrt() / ESCAPE_RADIUS as f32).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mandelbrot_membership() {
        // The main cardioid and the period-2 bulb are inside; 0.3 + 0i and -2.1 are outside.
        assert!(connected([0.0, 0.0]));
        assert!(connected([-1.0, 0.0]));
        assert!(connected([-0.12, 0.75]));
        assert!(!connected([0.3, 0.0]));
        assert!(!connected([-2.1, 0.0]));
        assert_eq!(tension([0.0, 0.0]), 1.0);
        // Closer to the boundary (0.25 on the real axis) escapes later: more tension.
        assert!(tension([0.26, 0.0]) > tension([0.5, 0.0]));
    }

    #[test]
    fn periods_of_known_bulbs() {
        assert_eq!(period([0.0, 0.0]), Some(1)); // fixed point at 0
        assert_eq!(period([-1.0, 0.0]), Some(2)); // 0 → -1 → 0
        assert_eq!(period([-0.12, 0.75]), Some(3)); // the "rabbit"
        assert_eq!(period([0.3, 0.0]), None); // escapes
    }

    #[test]
    fn orbit_steps() {
        let (z1, alive) = orbit_point([0.25, -0.5], 1);
        assert_eq!(z1, [0.25, -0.5]);
        assert!(alive);
        // -1 alternates between -1 and 0.
        assert_eq!(orbit_point([-1.0, 0.0], 3).0, [-1.0, 0.0]);
        assert_eq!(orbit_point([-1.0, 0.0], 4).0, [0.0, 0.0]);
        // 1 + 0i: 1, 2, 5 → escaped at step 3.
        assert!(orbit_point([1.0, 0.0], 2).1);
        assert!(!orbit_point([1.0, 0.0], 3).1);
        assert!((angle01([0.0, 1.0]) - 0.25).abs() < 1e-6);
        assert!((angle01([0.0, -1.0]) - 0.75).abs() < 1e-6);
    }
}
