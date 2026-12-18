use tengen_engine::board::Board;
use tengen_engine::eval::{self, Value};
use tengen_engine::movegen::{self, Gen};
use tengen_engine::pattern::Pattern4;
use tengen_engine::search::{self, INFINITE, Params, mate_in, mated_in};
use tengen_engine::{Color, Engine, Limits, Pos, Rule};

/// Parameters that leave a full-width search: nothing is pruned, reduced or
/// extended, and quiescence only plays forced blocks. Every selective
/// feature is set explicitly, even where its default is already off, so a
/// tuned default cannot quietly turn one on. Aspiration windows start at
/// depth 2 so they are exercised.
const NO_SELECTIVITY: &str = "rfp_depth=0,razor_depth=0,futility_depth=0,trivial_depth=0,\
distract_depth=0,threat_four_depth=0,probcut_depth=99,nmp_depth=99,iir_depth=99,se_depth=99,\
lmr_depth=99,root_lmr_depth=99,lmp_base=1000,lmp_shallow_depth=0,fail_high_reduction=0,\
alpha_reduce_max=0,quick_win=0,threat_horizon=0,qsearch_plies=0,ext_single=0,ext_tt=0,ext_tt_pv=0,\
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
    if opp_fives >= 2 {
        return mated_in(ply + 2);
    }
    if board.is_full() {
        return 0;
    }
    if opp_fives == 1 {
        let block = board.five_point(them).expect("counted five point");
        if us == Color::Black && board.is_forbidden(block) {
            // Under renju Black may not block on a forbidden point.
            return mated_in(ply + 2);
        }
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

fn parse(s: &str) -> Vec<Pos> {
    s.split_whitespace()
        .map(|t| {
            let (x, y) = t.split_once(',').unwrap();
            Pos::new(x.parse().unwrap(), y.parse().unwrap())
        })
        .collect()
}

fn sv(engine: &mut Engine, board: &Board, d: i32) -> (Value, Option<Pos>) {
    engine.clear();
    let r = engine.search(board, &Limits::depth(d), |_| {});
    (r.value, r.best_move)
}

fn main() {
    search::set_params(Params::parse(NO_SELECTIVITY).unwrap()).unwrap();
    let args: Vec<String> = std::env::args().collect();
    let rule = match args[1].as_str() {
        "renju" => Rule::Renju,
        "standard" => Rule::Standard,
        _ => Rule::Freestyle,
    };
    let size: usize = args[2].parse().unwrap();
    let depth: i32 = args[3].parse().unwrap();
    let mut board = Board::with_rule(size, rule);
    for p in parse(&args[4]) {
        board.play(p);
    }
    let mut engine = Engine::new(16);
    let (v, b) = sv(&mut engine, &board, depth);
    println!(
        "root: search {v} best {:?} negamax {} stm {:?}",
        b.map(|p| (p.x(), p.y())),
        negamax(&mut board, depth, 0),
        board.side_to_move()
    );
    let mut list = Vec::new();
    let g = movegen::generate(&mut board, &mut list);
    println!("gen {:?} n {}", matches!(g, Gen::Moves { .. }), list.len());
    for m in list {
        board.play(m.pos);
        let nm = -negamax(&mut board, depth - 1, 1);
        let (cv, _) = if depth > 1 {
            sv(&mut engine, &board, depth - 1)
        } else {
            (0, None)
        };
        println!(
            "  {},{} negamax {nm} child-search {}{}",
            m.pos.x(),
            m.pos.y(),
            -cv,
            if depth > 1 && -cv != nm { "  <-- differs" } else { "" }
        );
        board.undo();
    }
}
