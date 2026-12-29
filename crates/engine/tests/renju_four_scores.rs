//! Installing custom weights affects the entire process. Keep this test in
//! its own binary so other tests can still use the built-in weights.
use tengen_engine::eval::{self, Weights};
use tengen_engine::movegen::generate_fours;
use tengen_engine::pattern::Pattern4;
use tengen_engine::{Board, Color, Pos, Rule};

#[test]
fn renju_four_legality_is_independent_of_the_ordering_score() {
    let mut weights = Weights::built_in(Rule::Renju);
    weights.policy_own.fill(-130_000);
    weights.policy_opp.fill(0);
    weights.policy_cross.fill(0);
    eval::install(&Weights::parse(&weights.to_string()).unwrap()).unwrap();

    // H8 makes an open four. The last four black stones also make
    // the move a forbidden double three.
    let black = [(8, 7), (9, 7), (10, 7), (7, 8), (7, 9), (8, 8), (9, 9)];
    let h8 = Pos::new(7, 7);
    let mut moves = Vec::new();
    for count in [7, 3] {
        let mut board = Board::with_rule(15, Rule::Renju);
        for (i, &(x, y)) in black[..count].iter().enumerate() {
            let pos = Pos::new(x, y);
            assert!(board.is_legal(pos));
            board.play(pos);
            board.play(Pos::new(i * 2, 0));
        }
        assert_eq!(board.is_forbidden(h8), count == 7);
        generate_fours(&mut board, &mut moves);
        if count == 7 {
            assert!(moves.iter().all(|m| m.pos != h8));
        } else {
            assert_eq!(board.p4(h8, Color::Black), Pattern4::BFlex4);
            let four = moves.iter().find(|m| m.pos == h8).unwrap();
            assert_eq!(four.score, Pattern4::BFlex4 as i32 * 10_000 - 130_000);
        }
    }
}
