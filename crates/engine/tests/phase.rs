//! Use a separate process because installing custom weights is global.
use tengen_engine::eval::{self, Features, Weights};
use tengen_engine::{Board, Pos, Rule};

#[test]
fn passes_leave_the_current_and_previous_game_phase_unchanged() {
    // Make the opening tables zero and average the current position
    // and its parent, both from the side to move's perspective.
    let mut weights = Weights::built_in(Rule::Freestyle);
    weights.pcode.fill(0);
    weights.threat.fill(0);
    weights.window.fill(0);
    for (i, w) in weights.pcode_late.iter_mut().enumerate() {
        *w = (i as i32 % 7 - 3) * 3;
    }
    weights.blend = vec![128, 128, 0];
    weights.readout = eval::READOUT_KNOTS.to_vec();
    weights.unit = 0;
    eval::install(&weights).unwrap();

    let mut board = Board::new(5);
    board.play(Pos::new(2, 2));
    let first = Features::of(&board).dot(&weights);
    assert_ne!(first, 0);
    assert_eq!(eval::evaluate(&board), first / 2);
    board.pass();
    assert_eq!(Features::of(&board).ply, 1);
    assert_eq!(eval::evaluate(&board), -first);
    board.pass();
    assert_eq!(Features::of(&board).dot(&weights), first);
    assert_eq!(eval::evaluate(&board), first);

    board.undo_pass();
    board.play(Pos::new(1, 1));
    let child = Features::of(&board);
    assert_eq!(child.ply, 2);
    assert_eq!(eval::evaluate(&board), (child.dot(&weights) + first) / 2);
    board.undo();
    board.undo_pass();
    assert_eq!(eval::evaluate(&board), first / 2);

    assert_eq!(board.ply(), 1);
    board.undo();
    let mut blocked = Board::new(5);
    blocked.place_wall(Pos::new(0, 0));
    blocked.pass();
    assert_eq!(blocked.ply(), 1);
    assert_eq!(Features::of(&blocked).ply, 0);
    blocked.play(Pos::new(2, 2));
    assert_eq!(Features::of(&blocked).ply, 1);
    blocked.undo();
    blocked.undo_pass();
    assert_eq!(blocked.ply(), 0);
    assert_eq!(Features::of(&blocked).ply, 0);
}
