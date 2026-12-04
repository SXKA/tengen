//! Print the static evaluation (Black's view) of every position in a file.
use tengen_engine::{Board, Color, Pos, Rule};
fn main() {
    let path = std::env::args().nth(1).unwrap();
    for line in std::fs::read_to_string(path).unwrap().lines() {
        let mut board = Board::with_rule(15, Rule::Freestyle);
        for w in line.split_whitespace() {
            let (x, y) = w.split_once(',').unwrap();
            board.play(Pos::new(x.parse().unwrap(), y.parse().unwrap()));
        }
        let v = tengen_engine::eval::evaluate(&board);
        println!("{}", if board.side_to_move() == Color::Black { v } else { -v });
    }
}
