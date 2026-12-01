//! The classical evaluation is a port of Rapfi's, one set of tables per
//! rule (two for renju, one per color). On positions from real games it
//! must equal Rapfi's own static evaluation converted to our scale, up to
//! rounding, under every rule: any difference means a weight, a pattern or
//! a threat term was ported or changed wrongly, or a rule plays with
//! another rule's tables.
//!
//! If the evaluation is deliberately changed away from Rapfi's (tuned
//! weights, new terms), update the bounds here and say why.

use tengen_engine::{Board, Color, Pos, Rule};

/// Rapfi's evaluation scale (`ScalingFactor` 116.37) against ours (200).
const EXPECTED_SLOPE: f64 = 200.0 / 116.371_498;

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
    let off: Vec<_> = pairs
        .iter()
        .filter(|&&(r, t)| (t - r * EXPECTED_SLOPE).abs() > 0.5 + 1e-3)
        .collect();
    assert!(
        off.is_empty(),
        "{rule:?}: {} of {} positions differ (Rapfi, ours): {off:?}",
        off.len(),
        pairs.len()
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
