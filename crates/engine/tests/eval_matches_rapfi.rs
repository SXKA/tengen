//! The classical evaluation is a port of Rapfi's, one set of tables per
//! rule (two for renju, one per color). On positions from real games it
//! must agree with Rapfi's own static evaluation up to scale under every
//! rule: a drop in correlation or a sign disagreement means a weight, a
//! pattern or a threat term was ported or changed wrongly, or a rule plays
//! with another rule's tables.
//!
//! If the evaluation is deliberately changed away from Rapfi's (tuned
//! weights, new terms), update the bounds here and say why.

use tengen_engine::{Board, Color, Pos, Rule};

/// Rapfi's evaluation scale (`ScalingFactor` 116.37) against ours (200).
const EXPECTED_SLOPE: f64 = 200.0 / 116.37;

fn positions(text: &str, rule: Rule) -> Vec<(f64, Board)> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .map(|line| {
            let mut words = line.split_whitespace();
            let rapfi = words.next().unwrap().parse().unwrap();
            let mut board = Board::with_rule(15, rule);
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

/// Checks our evaluation against Rapfi's on `text`'s positions under `rule`.
fn check(text: &str, rule: Rule, min_positions: usize) {
    let pairs: Vec<(f64, f64)> = positions(text, rule).iter().map(|(r, b)| (*r, black_view(b))).collect();
    assert!(
        pairs.len() >= min_positions,
        "{rule:?}: fixture has {} positions",
        pairs.len()
    );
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
    assert!(correlation > 0.995, "{rule:?}: correlation with Rapfi {correlation:.4}");
    assert!(
        (slope / EXPECTED_SLOPE - 1.0).abs() < 0.05,
        "{rule:?}: slope {slope:.3}, expected {EXPECTED_SLOPE:.3}"
    );
    // No single position far off the line: a term wrong in only a few
    // positions (say one threat entry) barely moves the correlation.
    let worst = pairs
        .iter()
        .map(|&(r, t)| (t - mt - slope * (r - mr)).abs())
        .fold(0.0, f64::max);
    assert!(worst < 140.0, "{rule:?}: largest residual {worst:.0}");
    // Where Rapfi sees a clear edge, we must see the same side ahead.
    let flipped: Vec<_> = pairs
        .iter()
        .filter(|(r, t)| r.abs() > 30.0 && r.signum() != t.signum())
        .collect();
    assert!(
        flipped.is_empty(),
        "{rule:?}: sign disagreements (Rapfi, ours): {flipped:?}"
    );
}

#[test]
fn freestyle_evaluation_matches_rapfi() {
    check(include_str!("data/rapfi_classical_eval.txt"), Rule::Freestyle, 300);
}

#[test]
fn standard_evaluation_matches_rapfi() {
    check(
        include_str!("data/rapfi_classical_eval_standard.txt"),
        Rule::Standard,
        140,
    );
}

#[test]
fn renju_evaluation_matches_rapfi() {
    check(include_str!("data/rapfi_classical_eval_renju.txt"), Rule::Renju, 140);
}
