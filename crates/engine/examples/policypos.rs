//! Move-ordering score of every candidate for the side to move, for
//! positions read as "x,y x,y ..." lines (compare with Rapfi's policy).
use std::io::BufRead;
use tengen_engine::{
    Board, Pos, Rule,
    board::CandidateRange,
    movegen::{cross_context, move_score},
};

fn main() {
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let mut board = Board::with_candidates(15, Rule::Freestyle, CandidateRange::Square3Line4);
        for mv in line.split_whitespace() {
            let mut it = mv.split(',').map(|v| v.parse::<usize>().unwrap());
            board.play(Pos::new(it.next().unwrap(), it.next().unwrap()));
        }
        let us = board.side_to_move();
        let values = board.values();
        let context = cross_context(&board, values);
        let mut out = format!("POLICY ctx={:?}", tengen_engine::movegen::policy_context(&board));
        for y in 0..15 {
            for x in 0..15 {
                let pos = Pos::new(x, y);
                if board.is_candidate(pos) {
                    let base = values.policy(board.pcode(pos, us), board.pcode(pos, us.opponent()));
                    out += &format!(
                        " {},{},{},{},{:?},{:?}",
                        x,
                        y,
                        move_score(&board, pos, us, values, context),
                        base,
                        board.p4(pos, us),
                        board.p4(pos, us.opponent())
                    );
                }
            }
        }
        println!("{out}");
    }
}
