//! The move generator answers threats with the moves that stop them,
//! found by trying only the cells along the threatening lines and by
//! working out the result without playing the move. Here every empty cell
//! is played and the threats recounted from scratch: no defence may be
//! missing, nothing listed may be illegal, and a verdict of loss must mean
//! that nothing stops the threat.

use std::collections::BTreeSet;

use tengen_engine::board::Board;
use tengen_engine::movegen::{self, Gen};
use tengen_engine::pattern::Pattern4;
use tengen_engine::{Color, Pos, Rule};

/// A small deterministic generator for random games.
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

/// A random game drawn from the best few moves of each list, stopping when
/// the verdict is a win or a loss, then a pass with probability one half
/// (so the opponent's threats stand unanswered).
fn random_position(rng: &mut Lcg, size: usize, rule: Rule) -> Board {
    let mut board = Board::with_rule(size, rule);
    let stones = 4 + rng.below(60);
    for _ in 0..stones {
        let mut list = Vec::new();
        if !matches!(movegen::generate(&mut board, &mut list), Gen::Moves { .. }) || list.is_empty() {
            break;
        }
        list.sort_by_key(|m| (-m.score, m.pos.index()));
        let pick = list[rng.below(list.len().min(4) as u64) as usize].pos;
        board.play(pick);
    }
    if rng.below(2) == 0 {
        board.pass();
    }
    board
}

fn empties(board: &Board) -> Vec<Pos> {
    let size = board.size();
    (0..size * size)
        .map(|i| Pos::new(i % size, i / size))
        .filter(|&p| board.is_empty(p))
        .collect()
}

/// Cells where `color` has a pattern of `at_least`, counted from scratch.
fn points(board: &Board, color: Color, at_least: Pattern4) -> Vec<Pos> {
    empties(board)
        .into_iter()
        .filter(|&p| board.p4(p, color) >= at_least)
        .collect()
}

/// Whether the side to move may play `pos`.
fn legal(board: &mut Board, pos: Pos) -> bool {
    board.is_empty(pos)
        && !(board.rule() == Rule::Renju && board.side_to_move() == Color::Black && board.is_forbidden(pos))
}

/// The cells after which `them` has no point of `threat` or better, by
/// playing each legal cell and recounting.
fn stoppers(board: &mut Board, threat: Pattern4) -> BTreeSet<Pos> {
    let them = board.side_to_move().opponent();
    let mut out = BTreeSet::new();
    for pos in empties(board) {
        if !legal(board, pos) {
            continue;
        }
        board.play(pos);
        if points(board, them, threat).is_empty() {
            out.insert(pos);
        }
        board.undo();
    }
    out
}

#[derive(Debug, Default)]
struct Coverage {
    win: usize,
    block_five: usize,
    lost_two: usize,
    open_four: usize,
    lost_four: usize,
    four_three: usize,
    open: usize,
}

fn check(board: &mut Board, coverage: &mut Coverage) -> Result<(), String> {
    let us = board.side_to_move();
    let them = us.opponent();
    let mut list = Vec::new();
    let verdict = movegen::generate(board, &mut list);
    let listed: BTreeSet<Pos> = list.iter().map(|m| m.pos).collect();
    if listed.len() != list.len() {
        return Err("a move is listed twice".into());
    }
    if let Some(&bad) = listed.iter().find(|&&p| !legal(board, p)) {
        return Err(format!("illegal move {bad:?} listed"));
    }
    let our_fives = points(board, us, Pattern4::AFive);
    let their_fives = points(board, them, Pattern4::AFive);
    let mut our_fours: BTreeSet<Pos> = points(board, us, Pattern4::EBlock4).into_iter().collect();
    match verdict {
        Gen::Win(p) => {
            coverage.win += 1;
            if !our_fives.contains(&p) {
                return Err(format!("win at {p:?} makes no five"));
            }
            return Ok(());
        }
        _ if !our_fives.is_empty() => return Err(format!("a five at {:?} is not taken", our_fives[0])),
        _ => {}
    }
    if !their_fives.is_empty() {
        // In Caro a block can stop several fives or seal a line at its end.
        let expected = stoppers(board, Pattern4::AFive);
        return match verdict {
            Gen::Lost(2) if expected.is_empty() => {
                coverage.lost_two += 1;
                Ok(())
            }
            Gen::Moves { forced: true } if !expected.is_empty() && listed == expected => {
                coverage.block_five += 1;
                Ok(())
            }
            _ => Err(format!(
                "five points {their_fives:?} need {expected:?}, got {verdict:?} {listed:?}"
            )),
        };
    }
    // A legal move marked as a tentative double three can still
    // make a four. Play it and look for the resulting five points.
    if board.rule() == Rule::Renju && us == Color::Black {
        for pos in empties(board) {
            if board.p4(pos, us) == Pattern4::Forbidden && legal(board, pos) {
                board.play(pos);
                if !points(board, us, Pattern4::AFive).is_empty() {
                    our_fours.insert(pos);
                }
                board.undo();
            }
        }
    }
    if !points(board, them, Pattern4::BFlex4).is_empty() {
        // Exactly our fours and the cells that leave no open-four point.
        let expected: BTreeSet<Pos> = stoppers(board, Pattern4::BFlex4).union(&our_fours).copied().collect();
        return match verdict {
            Gen::Lost(4) if expected.is_empty() => {
                coverage.lost_four += 1;
                Ok(())
            }
            Gen::Moves { forced: true } if listed == expected => {
                coverage.open_four += 1;
                Ok(())
            }
            _ => Err(format!(
                "open four: {verdict:?}, missing {:?}, extra {:?}",
                expected.difference(&listed).collect::<Vec<_>>(),
                listed.difference(&expected).collect::<Vec<_>>()
            )),
        };
    }
    if !points(board, them, Pattern4::CBlock4Flex3).is_empty() {
        // Every cell that leaves no four-three point must be listed, with
        // our fours; Rapfi's counter-defences may add more, and when no
        // cell defends every move is searched.
        let needed: BTreeSet<Pos> = stoppers(board, Pattern4::CBlock4Flex3)
            .union(&our_fours)
            .copied()
            .collect();
        coverage.four_three += 1;
        let missing: Vec<_> = needed.difference(&listed).collect();
        return match verdict {
            Gen::Moves { forced: true } if missing.is_empty() => Ok(()),
            Gen::Moves { forced: false } => Ok(()),
            _ => Err(format!("four-three: {verdict:?}, missing {missing:?}")),
        };
    }
    coverage.open += 1;
    match verdict {
        Gen::Moves { forced: false } if !list.is_empty() => Ok(()),
        _ => Err(format!("no threat, yet {verdict:?} with {} moves", list.len())),
    }
}

#[test]
fn defences_match_playing_every_cell() {
    // A fixed seed keeps CI deterministic; set TENGEN_SEED to fuzz more.
    let seed = std::env::var("TENGEN_SEED").map_or(5, |s| s.parse().expect("TENGEN_SEED is a number"));
    let mut rng = Lcg(seed);
    for (size, rule) in [
        (15, Rule::Freestyle),
        (15, Rule::Standard),
        (15, Rule::Renju),
        (15, Rule::Caro),
        (12, Rule::Freestyle),
        (15, Rule::FreestyleCaro),
    ] {
        let mut coverage = Coverage::default();
        for _ in 0..600 {
            let mut board = random_position(&mut rng, size, rule);
            if let Err(e) = check(&mut board, &mut coverage) {
                let moves: Vec<_> = board.moves().map(|p| (p.x(), p.y())).collect();
                panic!("{rule:?} {size}: {e}\nmoves {moves:?}");
            }
        }
        let c = &coverage;
        // Four-three points are rare where only exact fives count.
        assert!(
            c.win >= 5 && c.block_five >= 5 && c.open_four >= 5 && c.four_three >= 1 && c.open >= 5,
            "{rule:?} {size}: {c:?}"
        );
    }
}
