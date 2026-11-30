//! The search, with every forward pruning, reduction and extension turned
//! off, must return exactly the value of a plain negamax over the same move
//! lists and the same game knowledge. Any difference is a bug in the search
//! machinery: alpha-beta windows, the transposition table, mate scores or
//! move ordering.

use tengen_engine::board::Board;
use tengen_engine::eval;
use tengen_engine::eval::Value;
use tengen_engine::movegen::{self, Gen};
use tengen_engine::pattern::Pattern4;
use tengen_engine::search::{self, INFINITE, Params, mate_in, mated_in};
use tengen_engine::{Engine, Limits, Rule};

/// Parameters that leave a full-width search: nothing is pruned, reduced or
/// extended, and quiescence only plays forced blocks.
const NO_SELECTIVITY: &str = "trivial_depth=0,quick_win=0,ext_single=0,razor_depth=0,futility_depth=0,\
lmp_base=1000,iir_depth=99,fail_high_reduction=0,root_lmr_depth=99,distract_depth=0,se_depth=99,\
lmr_depth=99,alpha_reduce_max=0,qsearch_plies=0,threat_horizon=0,rfp_depth=0";

/// Quiescence with no plies left: five threats are answered, an open four
/// against no four wins, otherwise the static evaluation.
fn leaf(board: &mut Board, ply: usize) -> Value {
    let us = board.side_to_move();
    let them = us.opponent();
    if board.p4_count(us, Pattern4::AFive) > 0 {
        return mate_in(ply + 1);
    }
    let opp_fives = board.p4_count(them, Pattern4::AFive);
    if opp_fives >= 2 {
        return mated_in(ply + 2);
    }
    if board.is_full() {
        return 0;
    }
    if opp_fives == 1 {
        let block = board.five_point(them).expect("counted five point");
        board.play(block);
        let v = -leaf(board, ply + 1);
        board.undo();
        return v;
    }
    if board.p4_count(us, Pattern4::BFlex4) > 0 && board.p4_count_at_least(them, Pattern4::EBlock4) == 0 {
        return mate_in(ply + 3);
    }
    eval::evaluate(board)
}

/// Plain negamax to `depth` over `movegen::generate`'s lists.
fn negamax(board: &mut Board, depth: i32, ply: usize) -> Value {
    let us = board.side_to_move();
    let them = us.opponent();
    if board.p4_count(us, Pattern4::AFive) > 0 {
        return mate_in(ply + 1);
    }
    let opp_fives = board.p4_count(them, Pattern4::AFive);
    if opp_fives >= 2 {
        return mated_in(ply + 2);
    }
    if board.is_full() {
        return 0;
    }
    if depth <= 0 {
        return leaf(board, ply);
    }
    if opp_fives == 0
        && board.p4_count(us, Pattern4::BFlex4) > 0
        && board.p4_count_at_least(them, Pattern4::EBlock4) == 0
    {
        return mate_in(ply + 3);
    }
    let mut list = Vec::new();
    match movegen::generate(board, &mut list) {
        Gen::Win(_) => return mate_in(ply + 1),
        Gen::Lost(plies) => return mated_in(ply + plies as usize),
        Gen::Moves { .. } => {}
    }
    if list.is_empty() {
        return 0;
    }
    let mut best = -INFINITE;
    for m in list {
        board.play(m.pos);
        best = best.max(-negamax(board, depth - 1, ply + 1));
        board.undo();
    }
    best
}

/// A small deterministic generator for random positions.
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

/// A random position of `stones` stones near the centre with no five, and
/// the side to move having more than one move to choose from.
fn random_position(rng: &mut Lcg, stones: usize) -> Option<Board> {
    let mut board = Board::with_rule(15, Rule::Freestyle);
    for _ in 0..stones {
        let us = board.side_to_move();
        if board.p4_count(us, Pattern4::AFive) > 0 || board.p4_count(us.opponent(), Pattern4::AFive) > 0 {
            return None;
        }
        let mut list = Vec::new();
        if !matches!(movegen::generate(&mut board, &mut list), Gen::Moves { .. }) || list.is_empty() {
            return None;
        }
        let pick = list[rng.below(list.len().min(8) as u64) as usize].pos;
        board.play(pick);
    }
    let mut list = Vec::new();
    match movegen::generate(&mut board, &mut list) {
        Gen::Moves { .. } if list.len() > 1 => Some(board),
        _ => None,
    }
}

#[test]
fn full_width_search_matches_negamax() {
    search::set_params(Params::parse(NO_SELECTIVITY).unwrap()).unwrap();
    let mut rng = Lcg(2026);
    let mut engine = Engine::new(16);
    let mut checked = 0;
    let mut mismatches = Vec::new();
    while checked < 24 {
        let stones = 6 + rng.below(14) as usize;
        let Some(mut board) = random_position(&mut rng, stones) else {
            continue;
        };
        for depth in 1..=3 {
            engine.clear();
            let result = engine.search(&board, &Limits::depth(depth), |_| {});
            let expected = negamax(&mut board, depth, 0);
            if result.value != expected {
                mismatches.push(format!(
                    "{} stones, {:?} to move, depth {depth}: search {} negamax {}",
                    stones,
                    board.side_to_move(),
                    result.value,
                    expected
                ));
            }
        }
        checked += 1;
    }
    assert!(
        mismatches.is_empty(),
        "{} mismatches:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}
