//! The classical evaluation is a port of Rapfi's. On positions from real
//! games it must equal Rapfi's own static evaluation converted to our
//! scale, up to rounding: any difference means a weight, a pattern or a
//! threat term was ported or changed wrongly.
//!
//! If the evaluation is deliberately changed away from Rapfi's (tuned
//! weights, new terms), update the bounds here and say why. The positions
//! are freestyle only.

use tengen_engine::{Board, Color, Pos, Rule};

/// Rapfi's evaluation scale (`ScalingFactor` 116.37) against ours (200).
const EXPECTED_SLOPE: f64 = 200.0 / 116.371_498;

fn positions() -> Vec<(f64, Board)> {
    include_str!("data/rapfi_classical_eval.txt")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|line| {
            let mut words = line.split_whitespace();
            let rapfi = words.next().unwrap().parse().unwrap();
            let mut board = Board::with_rule(15, Rule::Freestyle);
            for w in words {
                let (x, y) = w.split_once(',').unwrap();
                let (x, y) = (x.parse().unwrap(), y.parse().unwrap());
                let pos = Pos::new(x, y);
                // Play checks legality only in debug builds.
                assert!(x < 15 && y < 15 && board.is_empty(pos), "illegal move {w} in: {line}");
                board.play(pos);
            }
            (rapfi, board)
        })
        .collect()
}

/// Our static evaluation from Black's side.
fn black_view(board: &Board) -> f64 {
    let v = tengen_engine::eval::evaluate(board) as f64;
    if board.side_to_move() == Color::Black { v } else { -v }
}

#[test]
fn evaluation_matches_rapfi_up_to_scale() {
    let pairs: Vec<(f64, f64)> = positions().iter().map(|(r, b)| (*r, black_view(b))).collect();
    assert!(pairs.len() >= 300, "fixture has {} positions", pairs.len());
    let n = pairs.len() as f64;
    let (mr, mt) = (
        pairs.iter().map(|p| p.0).sum::<f64>() / n,
        pairs.iter().map(|p| p.1).sum::<f64>() / n,
    );
    let (mut srr, mut stt, mut srt) = (0.0, 0.0, 0.0);
    for &(r, t) in &pairs {
        srr += (r - mr) * (r - mr);
        stt += (t - mt) * (t - mt);
        srt += (r - mr) * (t - mt);
    }
    let correlation = srt / (srr * stt).sqrt();
    let slope = srt / srr;
    assert!(correlation > 0.995, "correlation with Rapfi {correlation:.4}");
    assert!(
        (slope / EXPECTED_SLOPE - 1.0).abs() < 0.05,
        "slope {slope:.3}, expected {EXPECTED_SLOPE:.3}"
    );
    // No single position far off the line: a term wrong in only a few
    // positions (say one threat entry) barely moves the correlation.
    let worst = pairs
        .iter()
        .map(|&(r, t)| (t - mt - slope * (r - mr)).abs())
        .fold(0.0, f64::max);
    assert!(worst < 140.0, "largest residual {worst:.0}");
    // Where Rapfi sees a clear edge, we must see the same side ahead.
    let flipped: Vec<_> = pairs
        .iter()
        .filter(|(r, t)| r.abs() > 30.0 && r.signum() != t.signum())
        .collect();
    assert!(flipped.is_empty(), "sign disagreements (Rapfi, ours): {flipped:?}");
}

#[test]
fn evaluation_equals_rapfi_converted() {
    let off: Vec<_> = positions()
        .iter()
        .map(|(r, b)| (*r, black_view(b)))
        .filter(|&(r, t)| (t - r * EXPECTED_SLOPE).abs() > 0.5 + 1e-3)
        .collect();
    assert!(off.is_empty(), "{} positions differ (Rapfi, ours): {off:?}", off.len());
}
