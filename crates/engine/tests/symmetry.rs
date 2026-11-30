//! Gomoku has no preferred direction: rotating or reflecting a position, or
//! (where the rule treats both colors alike) swapping the colors, must not
//! change the evaluation or the moves the generator lists. A difference
//! points at a line, direction or color handled differently from the
//! others.

use std::collections::BTreeMap;

use tengen_engine::board::Board;
use tengen_engine::eval;
use tengen_engine::movegen::{self, Gen};
use tengen_engine::pattern::Pattern4;
use tengen_engine::{Pos, Rule};

/// A small deterministic generator for random games.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

/// The eight rotations and reflections of a square board of `size`.
fn transform(t: usize, size: usize, p: Pos) -> Pos {
    let (x, y) = (p.x(), p.y());
    let m = size - 1;
    let (x, y) = if t & 4 != 0 { (y, x) } else { (x, y) };
    let x = if t & 1 != 0 { m - x } else { x };
    let y = if t & 2 != 0 { m - y } else { y };
    Pos::new(x, y)
}

/// The moves of a random game of up to `stones` stones that stops before
/// anyone makes five. Moves are drawn from the best few of each list, so
/// threats are common.
fn random_game(rng: &mut Lcg, size: usize, rule: Rule, stones: usize) -> Vec<Pos> {
    let mut board = Board::with_rule(size, rule);
    let mut moves = Vec::new();
    for _ in 0..stones {
        let mut list = Vec::new();
        if !matches!(movegen::generate(&mut board, &mut list), Gen::Moves { .. }) || list.is_empty() {
            break;
        }
        let pick = list[rng.below(list.len().min(6) as u64) as usize].pos;
        board.play(pick);
        if board.p4_count(board.side_to_move().opponent(), Pattern4::AFive) > 0 {
            board.undo();
            break;
        }
        moves.push(pick);
    }
    moves
}

/// The evaluation, the generator's verdict and its moves with their scores,
/// with every position mapped back through `back`.
fn snapshot(board: &mut Board, back: impl Fn(Pos) -> Pos) -> (i32, Gen, BTreeMap<(usize, usize), i32>) {
    let value = eval::evaluate(board);
    let mut list = Vec::new();
    let verdict = match movegen::generate(board, &mut list) {
        Gen::Win(p) => Gen::Win(back(p)),
        g => g,
    };
    let moves = list
        .iter()
        .map(|m| {
            let p = back(m.pos);
            ((p.x(), p.y()), m.score)
        })
        .collect();
    (value, verdict, moves)
}

fn replay(size: usize, rule: Rule, moves: &[Pos], swap_colors: bool, map: impl Fn(Pos) -> Pos) -> Board {
    let mut board = Board::with_rule(size, rule);
    if swap_colors {
        board.pass();
    }
    for &p in moves {
        board.play(map(p));
    }
    board
}

#[test]
fn rotations_and_reflections_change_nothing() {
    let mut rng = Lcg(7);
    for (size, rule) in [
        (15, Rule::Freestyle),
        (15, Rule::Standard),
        (15, Rule::Renju),
        (20, Rule::Freestyle),
    ] {
        for _ in 0..40 {
            let stones = 4 + rng.below(40) as usize;
            let moves = random_game(&mut rng, size, rule, stones);
            let mut board = replay(size, rule, &moves, false, |p| p);
            let expected = snapshot(&mut board, |p| p);
            for t in 1..8 {
                // Transforms 0-3 and 4 are their own inverses; 5 and 6
                // invert each other.
                let inverse = [0, 1, 2, 3, 4, 6, 5, 7][t];
                let mut moved = replay(size, rule, &moves, false, |p| transform(t, size, p));
                let got = snapshot(&mut moved, |p| transform(inverse, size, p));
                assert_eq!(got, expected, "{rule:?} {size} transform {t} after {moves:?}");
            }
        }
    }
}

#[test]
fn swapping_colors_changes_nothing_where_the_rule_is_symmetric() {
    let mut rng = Lcg(11);
    for rule in [Rule::Freestyle, Rule::Standard] {
        for _ in 0..60 {
            let stones = 4 + rng.below(40) as usize;
            let moves = random_game(&mut rng, 15, rule, stones);
            let mut board = replay(15, rule, &moves, false, |p| p);
            let mut swapped = replay(15, rule, &moves, true, |p| p);
            assert_eq!(
                snapshot(&mut swapped, |p| p),
                snapshot(&mut board, |p| p),
                "{rule:?} after {moves:?}"
            );
        }
    }
}
