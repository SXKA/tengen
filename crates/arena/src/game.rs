//! Playing one game between two brains.

use std::time::Instant;

use tengen_engine::pattern::Pattern4;
use tengen_engine::{Board, Color, Pos, Rule};

use crate::brain::Brain;
use crate::record::Outcome;

/// How games are played.
#[derive(Clone, Debug)]
pub struct Settings {
    pub size: usize,
    pub rule: Rule,
    /// Milliseconds per move.
    pub turn_ms: u64,
    /// Milliseconds per game and player; 0 for no game clock.
    pub match_ms: u64,
    /// Memory each brain may use, in MiB.
    pub memory_mb: u64,
    /// Milliseconds per move for the brain with this command, instead of
    /// `turn_ms`: time odds.
    pub turn_override: Option<(String, u64)>,
    /// Deepest iteration for both brains (`INFO MAX_DEPTH`, which Rapfi and
    /// Tengen read), for matches at equal depth; `None` for no limit.
    pub max_depth: Option<u32>,
}

impl Settings {
    /// Milliseconds per move for the brain run by `path`.
    pub fn turn_ms_for(&self, path: &str) -> u64 {
        match &self.turn_override {
            Some((command, ms)) if command == path => *ms,
            _ => self.turn_ms,
        }
    }
}

/// How one brain searched in a game: for each move, the milliseconds it
/// took and the last depth it reported (Tengen's `depth N-…`, Rapfi's
/// `Depth N-…`), if any.
#[derive(Clone, Debug, Default)]
pub struct Searches {
    pub moves: Vec<(f64, Option<u32>)>,
}

/// The depth in the last `MESSAGE` that reports one.
pub fn reported_depth(messages: &[String]) -> Option<u32> {
    messages.iter().rev().find_map(|line| {
        let at = line.find("depth ").or_else(|| line.find("Depth "))? + "depth ".len();
        let digits: String = line[at..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

/// Decide terminal positions before requesting a move. When every empty
/// cell is forbidden, Black has already lost under the engine's renju
/// rules. Asking for a move would turn that loss into a protocol error.
fn terminal_outcome(board: &mut Board) -> Option<Outcome> {
    if board.is_full() {
        Some(Outcome::Draw)
    } else if board.side_to_move() == Color::Black && board.black_out_of_moves() {
        Some(Outcome::WhiteWins)
    } else {
        None
    }
}

/// Play one game. `black` moves first after the opening stones. Returns
/// the result, the moves (opening included) and the error that ended the
/// game, if one did (a crash, a timeout, an illegal move).
pub fn play_game(
    options: &Settings,
    black_path: &str,
    white_path: &str,
    opening: &[Pos],
) -> (Outcome, Vec<Pos>, Option<String>) {
    let (outcome, moves, error, _) = play_game_with_searches(options, black_path, white_path, opening);
    (outcome, moves, error)
}

/// [`play_game`], also returning how Black's and White's brains searched.
pub fn play_game_with_searches(
    options: &Settings,
    black_path: &str,
    white_path: &str,
    opening: &[Pos],
) -> (Outcome, Vec<Pos>, Option<String>, [Searches; 2]) {
    play_game_with_threads(options, black_path, white_path, opening, 1)
}

/// Like [`play_game_with_searches`], with one shared thread count for both colors.
pub fn play_game_with_threads(
    options: &Settings,
    black_path: &str,
    white_path: &str,
    opening: &[Pos],
    threads: usize,
) -> (Outcome, Vec<Pos>, Option<String>, [Searches; 2]) {
    let mut searches: [Searches; 2] = Default::default();
    let mut board = Board::with_rule(options.size, options.rule);
    for &pos in opening {
        board.play(pos);
    }
    // Brains in color order; who moves next is decided by the board.
    let spawn = |path: &str| {
        Brain::spawn_with_threads(
            path,
            options.size,
            options.rule,
            options.turn_ms_for(path),
            options.match_ms,
            options.memory_mb,
            threads,
        )
        .map(|mut brain| {
            if let Some(depth) = options.max_depth {
                brain.send(&format!("INFO MAX_DEPTH {depth}"));
            }
            brain
        })
    };
    let mut brains = match (spawn(black_path), spawn(white_path)) {
        (Ok(b), Ok(w)) => [b, w],
        (Err(e), _) | (_, Err(e)) => {
            return (
                Outcome::Draw,
                board.moves().collect(),
                Some(format!("spawn: {e}")),
                searches,
            );
        }
    };
    let mut seen = [false; 2];
    let mut time_left = [options.match_ms as f64; 2];
    let loses = |color: Color| match color {
        Color::Black => Outcome::WhiteWins,
        Color::White => Outcome::BlackWins,
    };

    let outcome = loop {
        if let Some(result) = terminal_outcome(&mut board) {
            break result;
        }
        let color = board.side_to_move();
        let side = color as usize;
        let brain = &mut brains[side];
        let started = Instant::now();
        if options.match_ms > 0 {
            brain.send(&format!("INFO time_left {}", time_left[side].max(0.0) as u64));
        }
        let reply = if seen[side] {
            brain.turn(board.last_move().expect("opponent moved"))
        } else {
            seen[side] = true;
            brain.board(&board, color)
        };
        let spent = started.elapsed().as_secs_f64() * 1000.0;
        time_left[side] -= spent;
        searches[side]
            .moves
            .push((spent, reported_depth(&brain.take_messages())));
        // Generous tolerance: CI machines are noisy.
        let turn_ms = options.turn_ms_for(if side == 0 { black_path } else { white_path });
        let turn_limit = turn_ms as f64 * 2.0 + 500.0;
        let pos = match reply {
            Ok(_) if spent > turn_limit => {
                let error = format!("{color:?} took {spent:.0} ms");
                return (loses(color), board.moves().collect(), Some(error), searches);
            }
            Ok(_) if options.match_ms > 0 && time_left[side] < -500.0 => {
                let error = format!("{color:?} lost on time");
                return (loses(color), board.moves().collect(), Some(error), searches);
            }
            Ok(pos) if board.is_empty(pos) => pos,
            Ok(pos) => {
                let error = format!("{color:?} played occupied {},{}", pos.x(), pos.y());
                return (loses(color), board.moves().collect(), Some(error), searches);
            }
            Err(e) => {
                let error = format!("{color:?}: {e}");
                return (loses(color), board.moves().collect(), Some(error), searches);
            }
        };
        if color == Color::Black && board.is_forbidden(pos) {
            let error = format!("Black played the forbidden {},{}", pos.x(), pos.y());
            return (loses(color), board.moves().collect(), Some(error), searches);
        }
        let five = board.p4(pos, color) == Pattern4::AFive;
        board.play(pos);
        if five {
            break match color {
                Color::Black => Outcome::BlackWins,
                Color::White => Outcome::WhiteWins,
            };
        }
    };
    for brain in brains.iter_mut() {
        brain.quit();
    }
    (outcome, board.moves().collect(), None, searches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_forbidden_cells_end_a_renju_game_before_the_next_turn() {
        // A legal 7x7 game ending with only (3,3) empty. It would
        // complete a black overline from (1,5) to (6,0).
        // Each pair of digits gives x and y, in play order.
        let moves = b"025645315106146610463541603450263612245304132321543032616300015242644365552240160344622015251105";
        let mut board = Board::with_rule(7, Rule::Renju);
        for xy in moves.chunks_exact(2) {
            let p = Pos::new((xy[0] - b'0') as usize, (xy[1] - b'0') as usize);
            assert_eq!(terminal_outcome(&mut board), None);
            assert!(board.is_legal(p));
            assert_ne!(board.p4(p, board.side_to_move()), Pattern4::AFive);
            board.play(p);
        }
        let last = Pos::new(3, 3);
        assert!(board.is_forbidden(last));
        assert_eq!(terminal_outcome(&mut board), Some(Outcome::WhiteWins));
        board.pass();
        assert_eq!(terminal_outcome(&mut board), None);
        board.play(last);
        assert_eq!(terminal_outcome(&mut board), Some(Outcome::Draw));
    }

    #[test]
    fn a_forbidden_point_with_legal_alternatives_does_not_end_play() {
        let mut board = Board::with_rule(15, Rule::Renju);
        for (x, y) in [(6, 7), (0, 0), (7, 7), (0, 1), (8, 5), (0, 2), (8, 6), (0, 3)] {
            board.play(Pos::new(x, y));
        }
        assert!(board.is_forbidden(Pos::new(8, 7)));
        assert_eq!(terminal_outcome(&mut board), None);
    }
}
