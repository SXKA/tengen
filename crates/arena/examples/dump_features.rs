//! Dump, for every teacher-labelled position of `tengen-tune label` files,
//! what an offline fit of the evaluation tables needs: the teacher's value,
//! the game result and the evaluation (for the side to move), the blended
//! terms, the threat mask, and the pattern-code counts now and before the
//! last move (the side to move's minus the opponent's).
//!
//! ```text
//! cargo run --release -p tengen-arena --example dump_features -- labelled.txt > features.txt
//! cargo run --release -p tengen-arena --example dump_features -- --readout > readout.txt
//! ```
//!
//! Each line: `teacher result eval current previous threat mask ply |
//! code:count ... | code:count ...`. `--readout` prints the evaluation of
//! every raw value from -RAW_LIMIT to RAW_LIMIT instead.

use std::io::{BufRead, Write};

use tengen_arena::record::{Outcome, parse_game};
use tengen_engine::eval::{self, Features, RAW_LIMIT};
use tengen_engine::{Board, Color, Rule};

fn counts(board: &Board, negate: bool) -> String {
    let f = Features::of(board);
    f.pcode
        .iter()
        .map(|&(code, n)| format!(" {code}:{}", if negate { -n } else { n }))
        .collect()
}

fn main() {
    let arg = std::env::args().nth(1).expect("usage: dump_features LABELLED | --readout");
    let out = std::io::stdout();
    let mut out = std::io::BufWriter::new(out.lock());
    if arg == "--readout" {
        let board = Board::with_rule(15, Rule::Freestyle);
        for v in -RAW_LIMIT..=RAW_LIMIT {
            writeln!(out, "{v} {}", eval::read_raw(&board, v)).unwrap();
        }
        return;
    }
    let file = std::fs::File::open(&arg).expect("cannot open the labelled file");
    for line in std::io::BufReader::new(file).lines() {
        let line = line.expect("read error");
        let Some(game) = parse_game(&line) else { continue };
        let Some((_, rest)) = line.split_once(';') else { continue };
        let labels: std::collections::HashMap<usize, f64> = rest
            .split_whitespace()
            .filter_map(|w| {
                let mut parts = w.split(':');
                let ply = parts.next()?.parse().ok()?;
                let value = parts.next()?.parse().ok()?;
                Some((ply, value))
            })
            .collect();
        let mut board = game.board();
        for (ply, &pos) in game.moves.iter().enumerate() {
            let before = board.clone();
            board.play(pos);
            let Some(&teacher) = labels.get(&ply) else { continue };
            let us = board.side_to_move();
            let result = match game.outcome {
                Outcome::Draw => 0.5,
                Outcome::BlackWins => f64::from(us == Color::Black),
                Outcome::WhiteWins => f64::from(us == Color::White),
            };
            let (current, previous, threat) = eval::raw_terms(&board);
            write!(
                out,
                "{teacher} {result} {} {current} {previous} {threat} {} {} |{} |{}",
                eval::evaluate(&board),
                eval::threat_mask(&board, us),
                board.ply(),
                counts(&board, false),
                // Counted for the side to move then, the opponent now.
                counts(&before, true),
            )
            .unwrap();
            writeln!(out).unwrap();
        }
    }
}
