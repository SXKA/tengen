//! Static evaluation (side to move) of positions read as "x,y x,y ..." lines.
use std::io::BufRead;
use tengen_engine::{Board, Pos, Rule, eval::{evaluate, raw_value}};

fn main() {
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let mut board = Board::with_rule(15, Rule::Freestyle);
        for mv in line.split_whitespace() {
            let mut it = mv.split(',').map(|v| v.parse::<usize>().unwrap());
            board.play(Pos::new(it.next().unwrap(), it.next().unwrap()));
        }
        println!("{} {}", raw_value(&board), evaluate(&board));
    }
}
