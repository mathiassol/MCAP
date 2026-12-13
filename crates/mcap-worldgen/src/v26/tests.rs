//! Unit tests for the 26.x port (ground-truth comparisons live in `examples/verify26.rs`).

use super::climate::ParameterList;
use super::interval::Interval;
use super::jmath::*;
use super::upscale::{plan, Upscaler};
use super::df::{UpAxis, UpMode};
use crate::rng::{Random, XoroshiroRandom};

#[test]
fn rtree_matches_brute_force() {
    for v26_4 in [false, true] {
        let p = ParameterList::overworld(v26_4);
        let mut r = XoroshiroRandom::new(7);
        let mut last = None;
        for _ in 0..20000 {
            let t: [i64; 6] = std::array::from_fn(|i| {
                let span = if i == 4 { 15000 } else { 12000 };
                r.next_int_bound(2 * span) as i64 - span as i64
            });
            let ranked = p.ranked(&t);
            let best = ranked[0].0;
            let b = p.find(&t);
            assert!(ranked.iter().any(|(d, id)| *d == best && *id == b), "cold search not optimal");
            let w = p.find_warm(&t, &mut last);
            assert!(ranked.iter().any(|(d, id)| *d == best && *id == w), "warm search not optimal");
        }
    }
}

#[test]
fn java_floor_and_round() {
    for v in [-2.5f64, -1.0, -0.5, -0.0, 0.0, 0.3, 1.0, 1e10, -1e10, f64::NAN] {
        assert_eq!(floor_f64(v), v.floor() as i32, "{v}");
    }
    assert_eq!(jround_f32(-1.5), -1);
    assert_eq!(jround_f32(1.5), 2);
    assert_eq!(jmax(-0.0, 0.0).to_bits(), 0.0f32.to_bits());
    assert_eq!(jmin(0.0, -0.0).to_bits(), (-0.0f32).to_bits());
    assert!(jmax(f32::NAN, 1.0).is_nan());
}

#[test]
fn interval_basics() {
    let a = Interval::of(-1.0, 2.0);
    let b = Interval::of(3.0, 4.0);
    assert_eq!(Interval::mul(a, b), Interval::of(-4.0, 8.0));
    assert_eq!(Interval::abs(a), Interval::of(0.0, 2.0));
    assert_eq!(Interval::clamp(a, 0.0, 1.0), Interval::of(0.0, 1.0));
    assert!(Interval::reciprocal(Interval::exact(0.0)).is_nai());
}

#[test]
fn upscale_scalar_and_volume_agree_on_vertices() {
    // On cell vertices both paths must return the input samples exactly.
    let up = Upscaler::new(UpMode::Linear, UpMode::Linear, UpMode::Linear, 4, 8, 4);
    let cells: Vec<f32> = (0..8).map(|i| i as f32 * 0.37 - 1.0).collect();
    assert_eq!(up.upscale_value(0, 0, 0, &cells), cells[0]);
    let p = plan(UpAxis { mode: UpMode::Linear, cell: 4 }, 0, 16, 1).unwrap();
    assert_eq!((p.cell_sample_count, p.cell_output_count, p.cell_size), (5, 4, 4));
    let p = plan(UpAxis { mode: UpMode::Linear, cell: 4 }, 0, 4, 4).unwrap();
    assert!(p.exactly_aligned);
}
