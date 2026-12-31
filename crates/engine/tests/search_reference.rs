//! The search, with every forward pruning, reduction and extension turned
//! off, must return exactly the value of a plain negamax over the same move
//! lists and the same game knowledge, and a best move that keeps that value.
//! Any difference is a bug in the search framework: alpha-beta and
//! aspiration windows, the transposition table, mate scores or move
//! ordering.
//!
//! The reference shares move generation, evaluation and the game-knowledge
//! shortcuts with the engine (fives, open fours), so it does not test those;
//! they have their own tests.
//!
//! Search parameters are process-wide and set once (a `OnceLock`), so every
//! test in this file must use the same ones: keep searches in this one test.

use tengen_engine::board::Board;
use tengen_engine::eval::{self, Value};
use tengen_engine::movegen::{self, Gen};
use tengen_engine::pattern::Pattern4;
use tengen_engine::search::{self, INFINITE, MATE_BOUND, Params, mate_in, mated_in};
use tengen_engine::{CandidateRange, Engine, Limits, Pos, Rule};

/// Parameters that leave a full-width search: nothing is pruned, reduced or
/// extended, and quiescence only plays forced blocks. Every selective
/// feature is set explicitly, even where its default is already off, so a
/// tuned default cannot quietly turn one on. Aspiration windows start at
/// depth 2 so they are exercised.
const NO_SELECTIVITY: &str = "rfp_depth=0,razor_depth=0,futility_depth=0,trivial_depth=0,\
distract_depth=0,threat_four_depth=0,probcut_depth=99,nmp_depth=99,iir_depth=99,se_depth=99,\
lmr_depth=99,root_lmr_depth=99,lmp_base=1000,lmp_shallow_depth=0,fail_high_reduction=0,\
alpha_reduce_max=0,quick_win=0,renju_forbidden_four=0,iir_rapfi=0,threat_horizon=0,qsearch_plies=0,ext_single=0,ext_tt=0,ext_tt_pv=0,\
ext_near_four=0,ext_near_four_far=0,tt_eval=0,aspiration_depth=2";

/// Quiescence with no plies left: five threats are answered (under renju a
/// forbidden block loses), an open four against no four wins, otherwise the
/// static evaluation.
fn leaf(board: &mut Board, ply: usize) -> Value {
    let us = board.side_to_move();
    let them = us.opponent();
    if board.p4_count(us, Pattern4::AFive) > 0 {
        return mate_in(ply + 1);
    }
    let opp_fives = board.p4_count(them, Pattern4::AFive);
    if board.is_full() {
        return 0;
    }
    if opp_fives > 0 {
        let mut blocks = Vec::new();
        match movegen::generate(board, &mut blocks) {
            Gen::Lost(2) => return mated_in(ply + 2),
            Gen::Moves { forced: true } => assert!(!blocks.is_empty()),
            other => panic!("expected a forced reply, got {other:?}"),
        }
        let mut best = -INFINITE;
        for m in blocks {
            board.play(m.pos);
            best = best.max(-leaf(board, ply + 1));
            board.undo();
        }
        return best;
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

/// A random position of `stones` stones on a `size` board under `rule`,
/// with no five and the side to move having more than one move to choose
/// from. Moves are drawn from the best few of each move list, so threats
/// are common.
fn random_position(rng: &mut Lcg, size: usize, rule: Rule, stones: usize) -> Option<Board> {
    let mut board = Board::with_rule(size, rule);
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

fn moves_text(board: &Board) -> String {
    board
        .moves()
        .map(|p: Pos| format!("{},{}", p.x(), p.y()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Searches `board` to `depth` and checks the value, the reported depth and
/// that the best move keeps the value. Returns a description of any failure.
fn check(engine: &mut Engine, board: &mut Board, depth: i32) -> Option<String> {
    engine.clear();
    let result = engine.search(board, &Limits::depth(depth), |_| {});
    let expected = negamax(board, depth, 0);
    let best = result.best_move.expect("a move");
    board.play(best);
    let after_best = -negamax(board, depth - 1, 1);
    board.undo();
    (result.value != expected || after_best != expected || result.depth != depth).then(|| {
        format!(
            "{:?} {} depth {depth} [{}]: search {} at depth {}, negamax {}, after best move {:?} {}",
            board.rule(),
            board.size(),
            moves_text(board),
            result.value,
            result.depth,
            expected,
            best,
            after_best
        )
    })
}

/// Checks `count` random positions at each of `depths`, keeping only
/// positions with a forced result if `forced`. Returns
/// the failures and how many positions had a forced result.
fn run(
    engine: &mut Engine,
    rng: &mut Lcg,
    (size, rule): (usize, Rule),
    stones: std::ops::Range<u64>,
    depths: std::ops::RangeInclusive<i32>,
    count: usize,
    forced: bool,
) -> (Vec<String>, usize) {
    let (mut failures, mut decided, mut checked) = (Vec::new(), 0, 0);
    for _ in 0..count * 100 {
        if checked == count {
            break;
        }
        let n = (stones.start + rng.below(stones.end - stones.start)) as usize;
        let Some(mut board) = random_position(rng, size, rule, n) else {
            continue;
        };
        // A proven result stays proven at greater depth, so the cheaper
        // search one ply shallower is enough to choose positions.
        let is_forced = negamax(&mut board, depths.end() - 1, 0).abs() >= MATE_BOUND;
        if forced && !is_forced {
            continue;
        }
        for depth in depths.clone() {
            failures.extend(check(engine, &mut board, depth));
        }
        decided += is_forced as usize;
        checked += 1;
    }
    (failures, decided)
}

/// The same stones have different continuations when the board dimensions
/// or candidate range change. Reusing an engine must match a fresh search.
fn check_search_reset(previous: &Board, mut next: Board) {
    let rule = next.rule();
    let mut engine = Engine::new(1);
    let limits = Limits::depth(2);
    engine.search(previous, &limits, |_| {});
    let reused = engine.search(&next, &limits, |_| {});
    engine.clear();
    let fresh = engine.search(&next, &limits, |_| {});
    if search::params_for(rule).border_candidates != 0 {
        next.expand_border_candidates();
    }
    assert_eq!(fresh.value, negamax(&mut next, 2, 0));
    assert_eq!(reused.value, fresh.value, "{rule}");
    assert_eq!(reused.best_move, fresh.best_move, "{rule}");
    assert_eq!(reused.pv, fresh.pv, "{rule}");
    assert_eq!(reused.nodes, fresh.nodes, "{rule}");
}

fn check_board_changes() {
    // The same stones can have different reply sets when the first
    // moves are close to the edge. Search the wider position first.
    let corner = Pos::new(0, 0);
    let edge = Pos::new(6, 0);
    let center = Pos::new(4, 4);
    let [wide, narrow] = [[corner, edge, center], [center, edge, corner]].map(|moves| {
        let mut board = Board::with_candidates(9, Rule::Freestyle, CandidateRange::Square1Line2);
        for pos in moves {
            board.play(pos);
        }
        board
    });
    assert_eq!(wide.hash(), narrow.hash());
    check_search_reset(&wide, narrow);

    for rule in Rule::ALL {
        let mut large = Board::with_rule(20, rule);
        let mut small = Board::with_rule(15, rule);
        let stone = Pos::new(13, 0);
        large.play(stone);
        small.play(stone);
        check_search_reset(&large, small);

        let mut wide = Board::with_candidates(9, rule, CandidateRange::Square3);
        let mut narrow = Board::with_candidates(9, rule, CandidateRange::Square1Line2);
        let center = Pos::new(4, 4);
        wide.play(center);
        narrow.play(center);
        check_search_reset(&wide, narrow);
    }
}

#[test]
fn full_width_search_matches_negamax() {
    search::set_params(Params::parse(NO_SELECTIVITY).unwrap()).unwrap();
    check_board_changes();
    // A fixed seed keeps CI deterministic; set TENGEN_SEED to fuzz more.
    let seed = std::env::var("TENGEN_SEED").map_or(2026, |s| s.parse().expect("TENGEN_SEED is a number"));
    let mut rng = Lcg(seed);
    let mut engine = Engine::new(16);
    let mut failures = Vec::new();
    // Open middlegames on the full board.
    failures.extend(run(&mut engine, &mut rng, (15, Rule::Freestyle), 6..20, 1..=3, 8, false).0);
    // Crowded small boards: few moves, so depth 4 is cheap and positions
    // transpose inside one iteration (transposition-table cutoffs at
    // interior nodes). Some are chosen for a forced win or loss, so mate
    // scores reach the root.
    let mut decided = 0;
    for rule in Rule::ALL {
        for forced in [false, true] {
            let (f, d) = run(&mut engine, &mut rng, (7, rule), 18..34, 1..=4, 10, forced);
            failures.extend(f);
            decided += d;
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(decided >= 10, "only {decided} positions with a forced result");
}
