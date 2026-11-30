//! Gomoku has no preferred direction: rotating or reflecting a position, or
//! (where the rule treats both colors alike) swapping the colors, must not
//! change the evaluation, the generator's verdict or the moves it lists.
//! Under renju Black's forbidden points must move with the board. A
//! difference points at a line, direction or color handled differently
//! from the others.

use std::collections::BTreeMap;

use tengen_engine::board::Board;
use tengen_engine::eval::{self, PHASE_PLIES};
use tengen_engine::movegen::{self, Gen};
use tengen_engine::pattern::Pattern4;
use tengen_engine::{Color, Pos, Rule};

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

/// The transform that undoes transform `t`: the reflections and 4 and 7
/// undo themselves; 5 and 6 undo each other.
fn inverse(t: usize) -> usize {
    [0, 1, 2, 3, 4, 6, 5, 7][t]
}

/// The moves of a random game of up to `stones` stones. It stops when the
/// generator's verdict is no longer a list of moves, so the last position
/// can be a win or a loss. Moves are drawn from the `best` highest-scored
/// of each list (all of them if `best` is 0).
fn random_game(rng: &mut Lcg, size: usize, rule: Rule, stones: usize, best: usize) -> Vec<Pos> {
    let mut board = Board::with_rule(size, rule);
    let mut moves = Vec::new();
    for _ in 0..stones {
        let mut list = Vec::new();
        if !matches!(movegen::generate(&mut board, &mut list), Gen::Moves { .. }) || list.is_empty() {
            break;
        }
        list.sort_by_key(|m| (-m.score, m.pos.index()));
        let n = if best == 0 { list.len() } else { list.len().min(best) };
        let pick = list[rng.below(n as u64) as usize].pos;
        board.play(pick);
        moves.push(pick);
    }
    moves
}

/// What the tests compare: the evaluation, the generator's verdict, its
/// moves with their scores, the points where the side to move makes five
/// and, under renju with Black to move, Black's forbidden points, every
/// position mapped back through `back`. A win is compared by its five
/// points: with several, which one the generator names is arbitrary.
type Snapshot = (
    i32,
    Gen,
    BTreeMap<(usize, usize), i32>,
    Vec<(usize, usize)>,
    Vec<(usize, usize)>,
);

fn snapshot(board: &mut Board, back: impl Fn(Pos) -> Pos) -> Snapshot {
    let xy = |p: Pos| {
        let p = back(p);
        (p.x(), p.y())
    };
    let value = eval::evaluate(board);
    let mut list = Vec::new();
    let verdict = match movegen::generate(board, &mut list) {
        Gen::Win(p) => {
            assert_eq!(
                board.p4(p, board.side_to_move()),
                Pattern4::AFive,
                "a win must make five"
            );
            Gen::Win(Pos::NONE)
        }
        g => g,
    };
    let moves = list.iter().map(|m| (xy(m.pos), m.score)).collect();
    let size = board.size();
    let us = board.side_to_move();
    let empties: Vec<Pos> = (0..size * size)
        .map(|i| Pos::new(i % size, i / size))
        .filter(|&p| board.is_empty(p))
        .collect();
    let mut fives: Vec<_> = empties
        .iter()
        .filter(|&&p| board.p4(p, us) == Pattern4::AFive)
        .map(|&p| xy(p))
        .collect();
    fives.sort();
    let mut forbidden: Vec<_> = if board.rule() == Rule::Renju && us == Color::Black {
        empties
            .iter()
            .filter(|&&p| board.is_forbidden(p))
            .map(|&p| xy(p))
            .collect()
    } else {
        Vec::new()
    };
    forbidden.sort();
    (value, verdict, moves, fives, forbidden)
}

/// The position after `moves` mapped through `map`, with a pass first if
/// `swap_colors` and a pass last if `pass_last` (which hands a win to the
/// opponent when the side to move had to block a four).
fn replay(
    size: usize,
    rule: Rule,
    moves: &[Pos],
    (swap_colors, pass_last): (bool, bool),
    map: impl Fn(Pos) -> Pos,
) -> Board {
    let mut board = Board::with_rule(size, rule);
    if swap_colors {
        board.pass();
    }
    for &p in moves {
        board.play(map(p));
    }
    if pass_last {
        board.pass();
    }
    board
}

/// Which kinds of position a sample covered.
#[derive(Debug, Default)]
struct Coverage {
    win: usize,
    lost: usize,
    forced: usize,
    open: usize,
    forbidden: usize,
}

impl Coverage {
    fn add(&mut self, s: &Snapshot) {
        match s.1 {
            Gen::Win(_) => self.win += 1,
            Gen::Lost(_) => self.lost += 1,
            Gen::Moves { forced: true } => self.forced += 1,
            Gen::Moves { forced: false } => self.open += 1,
        }
        self.forbidden += !s.4.is_empty() as usize;
    }
}

#[test]
fn rotations_and_reflections_change_nothing() {
    let mut rng = Lcg(7);
    for (size, rule) in [
        (15, Rule::Freestyle),
        (15, Rule::Standard),
        (15, Rule::Renju),
        (15, Rule::Caro),
        (20, Rule::Freestyle),
        (20, Rule::Renju),
    ] {
        let mut coverage = Coverage::default();
        for _ in 0..60 {
            let stones = 4 + rng.below(60) as usize;
            let moves = random_game(&mut rng, size, rule, stones, 4);
            for pass_last in [false, true] {
                let mut board = replay(size, rule, &moves, (false, pass_last), |p| p);
                let expected = snapshot(&mut board, |p| p);
                coverage.add(&expected);
                for t in 1..8 {
                    let mut moved = replay(size, rule, &moves, (false, pass_last), |p| transform(t, size, p));
                    let got = snapshot(&mut moved, |p| transform(inverse(t), size, p));
                    assert_eq!(
                        got, expected,
                        "{rule:?} {size} transform {t} pass {pass_last} after {moves:?}"
                    );
                }
            }
        }
        // The sample must reach every verdict, and under renju positions
        // where Black has forbidden points.
        let c = &coverage;
        assert!(
            c.win >= 3 && c.lost >= 3 && c.forced >= 3 && c.open >= 3,
            "{rule:?} {size}: {c:?}"
        );
        assert!(rule != Rule::Renju || c.forbidden >= 3, "{rule:?} {size}: {c:?}");
    }
}

#[test]
fn swapping_colors_changes_nothing_where_the_rule_is_symmetric() {
    let mut rng = Lcg(11);
    for rule in [Rule::Freestyle, Rule::Standard, Rule::Caro] {
        let (mut coverage, mut late) = (Coverage::default(), 0);
        for _ in 0..80 {
            let stones = 4 + rng.below(80) as usize;
            let best = [0, 4][rng.below(2) as usize];
            let moves = random_game(&mut rng, 15, rule, stones, best);
            for pass_last in [false, true] {
                let mut board = replay(15, rule, &moves, (false, pass_last), |p| p);
                let mut swapped = replay(15, rule, &moves, (true, pass_last), |p| p);
                let context = format!("{rule:?} pass {pass_last} after {moves:?}");
                for color in [Color::Black, Color::White] {
                    let other = color.opponent();
                    assert_eq!(board.pattern_value(color), swapped.pattern_value(other), "{context}");
                    assert_eq!(
                        board.pattern_value_late(color),
                        swapped.pattern_value_late(other),
                        "{context}"
                    );
                    assert_eq!(board.open_windows(color), swapped.open_windows(other), "{context}");
                }
                let (mut expected, mut got) = (snapshot(&mut board, |p| p), snapshot(&mut swapped, |p| p));
                coverage.add(&expected);
                // The leading pass is a ply: the evaluation, which blends by
                // ply, can only be compared once the blend is complete.
                if board.ply() <= PHASE_PLIES {
                    (expected.0, got.0) = (0, 0);
                } else {
                    late += 1;
                }
                assert_eq!(got, expected, "{context}");
            }
        }
        let c = &coverage;
        assert!(
            c.win >= 3 && c.lost >= 3 && c.forced >= 3 && c.open >= 3,
            "{rule:?}: {c:?}"
        );
        assert!(late >= 10, "{rule:?}: only {late} positions past the phase blend");
    }
}
