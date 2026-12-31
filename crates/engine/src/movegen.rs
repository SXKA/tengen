//! Move generation with forced-response detection.
//!
//! Before listing moves, the generator checks the threats on the board:
//!
//! * the side to move can make five: that move wins;
//! * the opponent can make five. We must stop every five with one move
//!   or lose. Under Caro rules one defence can stop two fives.
//! * the opponent can make an open four next move: only moves that stop it,
//!   or fours of our own that seize the initiative, are worth searching.
//!
//! Defences are found by trying every cell that could matter (along the
//! threatening lines) and keeping those after which the opponent has no open
//! four left. This is exact and cheap because the situation is rare.
//!
//! Under renju rules Black's forbidden moves are never generated, and a
//! five that can only be blocked on a forbidden point wins.

use crate::board::{Board, Color, Pos};
use crate::eval::{CellValues, PolicyContext};
use crate::pattern::{Pattern, Pattern4, Tables};
use crate::rule::Rule;

/// A move with an ordering score.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScoredMove {
    pub pos: Pos,
    pub score: i32,
}

/// What the position demands of the side to move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gen {
    /// Playing here makes five.
    Win(Pos),
    /// The opponent wins in this many plies whatever we do.
    Lost(u8),
    /// Search the listed moves; `forced` when they only answer a threat.
    Moves { forced: bool },
}

/// Ordering score of `pos` for the side `us`: what it builds plus what it
/// prevents, from the move-ordering tables of the evaluation weights, plus
/// the cross-table correction for the two together in `context` (from
/// [`cross_context`]).
#[inline(always)]
pub fn move_score(board: &Board, pos: Pos, us: Color, values: &CellValues, context: Option<PolicyContext>) -> i32 {
    let them = us.opponent();
    // Taking a cell where Black may not play takes nothing from Black.
    let forbidden = values.forbidden_order()
        && them == Color::Black
        && board.rule() == Rule::Renju
        && board.p4(pos, them) == Pattern4::Forbidden;
    let base = if forbidden {
        values.policy_own(board.pcode(pos, us))
    } else {
        values.policy(board.pcode(pos, us), board.pcode(pos, them))
    };
    match context {
        Some(context) => base + values.policy_cross(context, board.p4(pos, us), board.p4(pos, them)),
        None => base,
    }
}

/// What the position demands of the side to move, as Rapfi's classical
/// policy classifies it.
pub fn policy_context(board: &Board) -> PolicyContext {
    let us = board.side_to_move();
    let them = us.opponent();
    if board.p4_count(them, Pattern4::BFlex4) > 0 {
        return PolicyContext::OpponentFlexFour;
    }
    if board.p4_count(them, Pattern4::CBlock4Flex3) > 0 {
        return PolicyContext::OpponentFourThree;
    }
    let ours = board.p4_count_at_least(us, Pattern4::HFlex3) > 0;
    let theirs = board.p4_count_at_least(them, Pattern4::HFlex3) > 0;
    match (ours, theirs) {
        (true, true) => PolicyContext::MutualRace,
        (true, false) => PolicyContext::SelfAttacking,
        (false, true) => PolicyContext::OpponentAttacking,
        (false, false) => PolicyContext::Quiet,
    }
}

/// The context to score moves in, or `None` when the cross table has
/// nothing for it.
#[inline]
pub fn cross_context(board: &Board, values: &CellValues) -> Option<PolicyContext> {
    if !values.has_cross() {
        return None;
    }
    let context = policy_context(board);
    values.cross_active(context).then_some(context)
}

/// Fill `moves` for the side to move and report what the position demands.
///
/// `board` is only borrowed mutably to try defences; it is unchanged on
/// return.
pub fn generate(board: &mut Board, moves: &mut Vec<ScoredMove>) -> Gen {
    moves.clear();
    let us = board.side_to_move();
    let them = us.opponent();
    let values = board.values();
    let context = cross_context(board, values);

    if let Some(pos) = board.five_point(us) {
        return Gen::Win(pos);
    }
    match board.p4_count(them, Pattern4::AFive) {
        0 => {}
        _ if board.rule().is_caro() => {
            for pos in board.caro_five_blocks(them).into_iter().flatten() {
                moves.push(ScoredMove { pos, score: 0 });
            }
            return if moves.is_empty() {
                Gen::Lost(2)
            } else {
                Gen::Moves { forced: true }
            };
        }
        1 => {
            let pos = board.five_point(them).expect("counted five point");
            if forbids(board) && board.is_forbidden(pos) {
                return Gen::Lost(2);
            }
            moves.push(ScoredMove { pos, score: 0 });
            return Gen::Moves { forced: true };
        }
        _ => return Gen::Lost(2),
    }

    if board.p4_count(them, Pattern4::BFlex4) > 0 {
        generate_defences(board, moves, values, context);
        if moves.is_empty() {
            // Nothing stops the open four: it is played next move and one of
            // its two fives completes the move after.
            return Gen::Lost(4);
        }
        return Gen::Moves { forced: true };
    }

    // Restrict replies to a four-three only when a defence exists.
    // A counterattack can win even if the four-three remains.
    if board.p4_count(them, Pattern4::CBlock4Flex3) > 0 {
        generate_four_three_defences(board, moves, values, context);
        if !moves.is_empty() {
            return Gen::Moves { forced: true };
        }
    }

    for pos in board.candidates() {
        moves.push(ScoredMove {
            pos,
            score: move_score(board, pos, us, values, context),
        });
    }
    if forbids(board) {
        moves.retain(|m| board.p4(m.pos, us) != Pattern4::Forbidden || !board.is_forbidden(m.pos));
    }
    if moves.is_empty() {
        fallback(board, moves);
    }
    Gen::Moves { forced: false }
}

/// Whether the side to move has forbidden moves.
#[inline]
fn forbids(board: &Board) -> bool {
    board.rule() == Rule::Renju && board.side_to_move() == Color::Black
}

/// Moves when no cell is near a stone: the center on an empty board, else
/// the legal cell closest to it.
pub(crate) fn fallback(board: &mut Board, moves: &mut Vec<ScoredMove>) {
    let center = board.center();
    let n = board.size();
    let mut cells: Vec<Pos> = (0..n * n).map(|i| Pos::new(i % n, i / n)).collect();
    cells.sort_by_key(|&p| (p.distance(center), p));
    if let Some(pos) = cells.into_iter().find(|&p| board.is_legal(p)) {
        moves.push(ScoredMove { pos, score: 0 });
    }
}

/// If any original threat survives, this block fails. Otherwise a White
/// stone can still free a different Black four by breaking a foul. Without
/// any such marked points the original list covers every possible threat.
#[inline(never)]
fn stops_black_threats(board: &Board, points: &[Pos], pos: Pos, threat: Pattern4) -> Option<bool> {
    for &f in points {
        if f != pos {
            let after = board.projected_p4(f, Color::Black, pos);
            if after == threat || after == Pattern4::BFlex4 {
                return Some(false);
            }
        }
    }
    (board.p4_count(Color::Black, Pattern4::Forbidden) == 0).then_some(true)
}

/// Whether a stone on `pos` stops every opposing threat of this kind or
/// stronger. Return `None` if the caller needs a full play and undo.
#[inline]
fn stops_all(board: &Board, points: &[Pos], them: Color, pos: Pos, threat: Pattern4) -> Option<bool> {
    if board.rule() == Rule::Renju && them == Color::Black {
        return stops_black_threats(board, points, pos, threat);
    }
    for &f in points {
        if f != pos && board.p4_if_opponent_at(f, them, pos)? >= threat {
            return Some(false);
        }
    }
    Some(true)
}

/// All our counter-fours in candidate order. The whole-board count bounds
/// the filtered list even with a narrow candidate range. Count each four
/// before deduplicating it against the direct defences.
#[inline]
fn counter_fours(board: &Board, us: Color) -> impl Iterator<Item = Pos> + '_ {
    let forbid = forbids(board);
    let limit = if board.rule() == Rule::Freestyle {
        board.p4_count_at_least(us, Pattern4::EBlock4) as usize
    } else {
        usize::MAX
    };
    board
        .candidates()
        .filter(move |&pos| board.p4(pos, us) >= Pattern4::EBlock4 || forbid && board.ambiguous_four(pos))
        .take(limit)
}

/// Find the opponent's open fours, double fours or four-threes in board order.
/// Each makes a four in a five-cell window with three stones already in it.
/// At most one intervening cell can be empty, so a stone is at most two
/// steps away along the line. Every candidate range covers those two steps.
fn threat_points(board: &Board, them: Color, threat: Pattern4) -> Vec<Pos> {
    let mut points = Vec::with_capacity(8);
    if board.rule() == Rule::Freestyle {
        let count = board.p4_count(them, threat) as usize;
        points.extend(board.candidates().filter(|&p| board.p4(p, them) == threat).take(count));
    } else {
        points.extend(
            board
                .area_cells()
                .filter(|&p| board.is_empty(p) && board.p4(p, them) == threat),
        );
    }
    points
}

fn generate_defences(
    board: &mut Board,
    moves: &mut Vec<ScoredMove>,
    values: &CellValues,
    context: Option<PolicyContext>,
) {
    let us = board.side_to_move();
    let them = us.opponent();

    // Cells to try: every empty cell within reach of a threat point along
    // the lines that make it a threat.
    let mut tried = [0u64; crate::board::CELLS.div_ceil(64)];
    let mut try_cells = Vec::with_capacity(32);
    let mut mark = |pos: Pos, out: &mut Vec<Pos>| {
        let (i, b) = (pos.index() / 64, pos.index() % 64);
        if tried[i] & (1 << b) == 0 {
            tried[i] |= 1 << b;
            out.push(pos);
        }
    };
    let points = threat_points(board, them, Pattern4::BFlex4);
    // In Caro, closing a five can matter one cell beyond the run.
    let reach = if board.rule().is_caro() { 5 } else { 4 };
    for &point in &points {
        mark(point, &mut try_cells);
        for dir in 0..4 {
            if board.pattern(point, them, dir) < Pattern::B4 {
                continue;
            }
            for k in (-reach..=reach).filter(|&k| k != 0) {
                if let Some(q) = board.step(point, dir, k)
                    && board.is_empty(q)
                {
                    mark(q, &mut try_cells);
                }
            }
        }
    }

    for pos in counter_fours(board, us) {
        mark(pos, &mut try_cells);
    }

    let forbid = forbids(board);
    for &pos in &try_cells {
        if forbid && board.is_forbidden(pos) {
            continue;
        }
        let score = move_score(board, pos, us, values, context);
        if board.p4(pos, us) >= Pattern4::EBlock4 || forbid && board.ambiguous_four(pos) {
            moves.push(ScoredMove { pos, score });
            continue;
        }
        let stops = stops_all(board, &points, them, pos, Pattern4::BFlex4).unwrap_or_else(|| {
            board.play(pos);
            let stops = board.p4_count(them, Pattern4::BFlex4) == 0;
            board.undo();
            stops
        });
        if stops {
            moves.push(ScoredMove { pos, score });
        }
    }
}

/// Direct defences and counterattacks against an opponent's four-three.
fn generate_four_three_defences(
    board: &mut Board,
    moves: &mut Vec<ScoredMove>,
    values: &CellValues,
    context: Option<PolicyContext>,
) {
    let us = board.side_to_move();
    let them = us.opponent();

    let mut tried = [0u64; crate::board::CELLS.div_ceil(64)];
    let mut try_cells = Vec::with_capacity(32);
    let mut mark = |pos: Pos, out: &mut Vec<Pos>| {
        let (i, b) = (pos.index() / 64, pos.index() % 64);
        if tried[i] & (1 << b) == 0 {
            tried[i] |= 1 << b;
            out.push(pos);
        }
    };
    let points = threat_points(board, them, Pattern4::CBlock4Flex3);
    // In Caro, closing a five can matter one cell beyond the run.
    let reach = if board.rule().is_caro() { 5 } else { 4 };
    for &point in &points {
        mark(point, &mut try_cells);
        for dir in 0..4 {
            if board.pattern(point, them, dir) < Pattern::B3 {
                continue;
            }
            for k in (-reach..=reach).filter(|&k| k != 0) {
                if let Some(q) = board.step(point, dir, k)
                    && board.is_empty(q)
                {
                    mark(q, &mut try_cells);
                }
            }
        }
    }
    // Rapfi's counter-defences against a single four-three point: once its
    // four is blocked, a block that is also our four takes the tempo back.
    // If the block point already is our four, the four-three is no threat
    // and every move is searched; otherwise a three of ours through the
    // block point makes the forced block a four, so it defends too.
    let mut counters = Vec::new();
    if let [point] = points[..] {
        for dir in 0..4 {
            if !board.pattern(point, them, dir).is_block4() {
                continue;
            }
            board.pass();
            board.play(point);
            let blocks = if board.rule().is_caro() {
                board.caro_five_blocks(them)
            } else {
                let block = (-4..=4)
                    .filter_map(|k| board.step(point, dir, k))
                    .find(|&q| board.is_empty(q) && board.p4(q, them) == Pattern4::AFive);
                [block, None]
            };
            board.undo();
            board.undo_pass();
            for block in blocks.into_iter().flatten() {
                if board.p4(block, us) >= Pattern4::EBlock4 {
                    moves.clear();
                    return;
                }
                for d in 0..4 {
                    for side in [-1isize, 1] {
                        for k in 1..=4 {
                            let Some(q) = board.step(block, d, side * k) else {
                                break;
                            };
                            if board.stone(q) == Some(us) {
                                continue;
                            }
                            if board.is_empty(q) && board.pattern(q, us, d) >= Pattern::B3 {
                                mark(q, &mut try_cells);
                                counters.push(q);
                                continue;
                            }
                            break;
                        }
                    }
                }
            }
        }
    }
    for pos in counter_fours(board, us) {
        mark(pos, &mut try_cells);
    }

    let forbid = forbids(board);
    for &pos in &try_cells {
        if forbid && board.is_forbidden(pos) {
            continue;
        }
        let score = move_score(board, pos, us, values, context);
        if board.p4(pos, us) >= Pattern4::EBlock4 || forbid && board.ambiguous_four(pos) || counters.contains(&pos) {
            moves.push(ScoredMove { pos, score });
            continue;
        }
        let stops = stops_all(board, &points, them, pos, Pattern4::CBlock4Flex3).unwrap_or_else(|| {
            board.play(pos);
            let stops =
                board.p4_count(them, Pattern4::CBlock4Flex3) == 0 && board.p4_count(them, Pattern4::BFlex4) == 0;
            board.undo();
            stops
        });
        if stops {
            moves.push(ScoredMove { pos, score });
        }
    }
    // Only our fours and no defence: the caller searches every move.
    if moves
        .iter()
        .all(|m| board.p4(m.pos, us) >= Pattern4::EBlock4 || forbid && board.ambiguous_four(m.pos))
    {
        moves.clear();
    } else if board.rule() == Rule::Renju && us == Color::White && board.p4_count(them, Pattern4::Forbidden) != 0 {
        add_renju_forks(board, moves, values, context);
    } else if board.rule() == Rule::Standard && board.p4_count(us, Pattern4::FFlex3x2) != 0 {
        // A double three can leave the four-three intact yet win when
        // blocking its four creates two winning points of our own.
        for pos in board.area_cells() {
            if !board.is_empty(pos) || board.p4(pos, us) != Pattern4::FFlex3x2 || moves.iter().any(|m| m.pos == pos) {
                continue;
            }
            board.play(pos);
            let wins = standard_fork_wins(board, 2);
            board.undo();
            if wins {
                let score = move_score(board, pos, us, values, context);
                moves.push(ScoredMove { pos, score });
            }
        }
    }
}

/// A white three can win without stopping Black's four-three. A listed
/// defence may also be the point where White can make a straight four
/// and Black cannot legally block. Try the other threes on that line.
#[cold]
fn add_renju_forks(
    board: &mut Board,
    moves: &mut Vec<ScoredMove>,
    values: &CellValues,
    context: Option<PolicyContext>,
) {
    use Color::{Black, White};

    for i in 0..moves.len() {
        let pivot = moves[i].pos;
        if board.p4(pivot, Black) != Pattern4::Forbidden || board.p4(pivot, White) < Pattern4::HFlex3 {
            continue;
        }
        for dir in 0..4 {
            if !board.pattern(pivot, White, dir).is_flex3() {
                continue;
            }
            for k in -4..=4 {
                let Some(pos) = board.step(pivot, dir, k) else { continue };
                if !board.is_empty(pos)
                    || !board.pattern(pos, White, dir).is_flex3()
                    || board.p4(pos, White) >= Pattern4::EBlock4
                    || moves.iter().any(|m| m.pos == pos)
                {
                    continue;
                }
                board.play(pos);
                let wins = board.pattern(pivot, White, dir) == Pattern::F4
                    && board.is_forbidden(pivot)
                    && renju_fork_wins(board, pivot, dir);
                board.undo();
                if wins {
                    let score = move_score(board, pos, White, values, context);
                    moves.push(ScoredMove { pos, score });
                }
            }
        }
    }
}

/// Check every legal reply. Black could take an end of the straight
/// four or force a block elsewhere. Recheck fouls after the exchange.
fn renju_fork_wins(board: &mut Board, pivot: Pos, dir: usize) -> bool {
    use Color::{Black, White};

    let n = board.size();
    (0..n * n).all(|i| {
        let reply = Pos::new(i % n, i / n);
        if !board.is_legal(reply) {
            return true;
        }
        board.play(reply);
        let wins = (-4..=4).any(|k| {
            let Some(pos) = board.step(pivot, dir, k) else {
                return false;
            };
            if !board.is_empty(pos) || board.p4(pos, White) < Pattern4::EBlock4 {
                return false;
            }
            board.play(pos);
            let wins = board.p4_count(Black, Pattern4::AFive) == 0
                && (board.p4_count(White, Pattern4::AFive) > 1
                    || board.p4(pivot, White) == Pattern4::AFive && board.is_forbidden(pivot));
            board.undo();
            wins
        });
        board.undo();
        wins
    })
}

/// Prove a win after the fork or a forced block. In standard play only
/// the winning point itself can stop an exact five. A quiet defence or
/// an unresolved counter-four leaves the fork unproven.
fn standard_fork_wins(board: &mut Board, exchanges: u8) -> bool {
    debug_assert_eq!(board.rule(), Rule::Standard);
    let defender = board.side_to_move();
    let attacker = defender.opponent();
    if board.p4_count(defender, Pattern4::AFive) != 0 {
        return false;
    }
    match board.p4_count(attacker, Pattern4::AFive) {
        0 => {}
        1 => return false,
        _ => return true,
    }
    if board.p4_count(attacker, Pattern4::BFlex4) == 0 {
        return false;
    }

    // Use the full open-four defence list. If it is empty the attacker
    // wins in four plies, otherwise every counter-four must fail.
    let mut replies = Vec::new();
    let values = board.values();
    generate_defences(board, &mut replies, values, cross_context(board, values));
    replies.into_iter().all(|reply| {
        if exchanges == 0 || board.p4(reply.pos, defender) < Pattern4::EBlock4 {
            return false;
        }
        board.play(reply.pos);
        let wins = board.p4_count(defender, Pattern4::AFive) == 1
            && board.five_point(defender).is_some_and(|block| {
                board.play(block);
                let wins = standard_fork_wins(board, exchanges - 1);
                board.undo();
                wins
            });
        board.undo();
        wins
    })
}

/// Score a forcing move using the same ordering in full and local VCF generation.
#[inline]
fn four_score(board: &Board, pos: Pos, us: Color, p4: Pattern4, context: Option<PolicyContext>) -> i32 {
    (p4 as i32) * 10_000 + move_score(board, pos, us, board.values(), context)
}

/// VCF with the default reach outside Renju. Intersect candidate rows with
/// the attacker's 5x5 square and the eight rays out to distance four.
/// Return false on ties so the caller can reproduce the full unstable sort.
pub(crate) fn try_local_fours(board: &Board, last: Pos, moves: &mut Vec<ScoredMove>) -> bool {
    debug_assert_ne!(board.rule(), Rule::Renju);
    moves.clear();
    let us = board.side_to_move();
    if board.p4_count_at_least(us, Pattern4::EBlock4) == 0 {
        return true;
    }
    let context = cross_context(board, board.values());
    // Indexed by absolute row offset. Bit 4 is the last stone's column.
    const ROWS: [u32; 5] = [0b111111111, 0b001111100, 0b001111100, 0b010010010, 0b100010001];
    for y in last.y().saturating_sub(4)..=(last.y() + 4).min(board.size() - 1) {
        let mask = (ROWS[y.abs_diff(last.y())] << last.x()) >> 4;
        let mut row = board.candidate_row(y) & mask;
        while row != 0 {
            let pos = Pos::new(row.trailing_zeros() as usize, y);
            row &= row - 1;
            let p4 = board.p4(pos, us);
            if p4 >= Pattern4::EBlock4 {
                moves.push(ScoredMove {
                    pos,
                    score: four_score(board, pos, us, p4, context),
                });
            }
        }
    }
    moves.sort_unstable_by_key(|m| std::cmp::Reverse(m.score));
    !moves.windows(2).any(|pair| pair[0].score == pair[1].score)
}

/// Fill `moves` with every move that makes a four (or five) for the side to
/// move, strongest first. Used by the threat-space quiescence search.
///
/// Under renju rules this includes Black's fours that look like double
/// threes but are legal because one of the threes is not real.
pub fn generate_fours(board: &mut Board, moves: &mut Vec<ScoredMove>) {
    moves.clear();
    let us = board.side_to_move();
    let forbid = forbids(board);
    if !forbid && board.p4_count_at_least(us, Pattern4::EBlock4) == 0 {
        return;
    }
    let values = board.values();
    let context = cross_context(board, values);
    let tables = Tables::get();
    let mut check_fouls = false;
    for pos in board.candidates() {
        let p4 = board.p4(pos, us);
        if p4 >= Pattern4::EBlock4 {
            let score = four_score(board, pos, us, p4, context);
            moves.push(ScoredMove { pos, score });
        } else if forbid && board.ambiguous_four(pos) {
            // Check legality once the candidate iterator releases the board.
            // Even a legal four may score zero or less with custom weights.
            check_fouls = true;
            let plain = tables.pattern4(board.pcode(pos, us));
            moves.push(ScoredMove {
                pos,
                score: four_score(board, pos, us, plain, context),
            });
        }
    }
    if check_fouls {
        moves.retain(|m| board.p4(m.pos, us) != Pattern4::Forbidden || !board.is_forbidden(m.pos));
    }
    moves.sort_unstable_by_key(|m| std::cmp::Reverse(m.score));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board_with(moves: &[(usize, usize)]) -> Board {
        let mut board = Board::new(15);
        for &(x, y) in moves {
            board.play(Pos::new(x, y));
        }
        board
    }

    fn generated(board: &mut Board) -> (Gen, Vec<Pos>) {
        let mut moves = Vec::new();
        let kind = generate(board, &mut moves);
        let mut cells: Vec<Pos> = moves.iter().map(|m| m.pos).collect();
        cells.sort();
        (kind, cells)
    }

    fn renju_fork() -> Board {
        let mut board = Board::with_rule(15, Rule::Renju);
        for (x, y) in [
            (5, 11),
            (5, 9),
            (4, 10),
            (5, 12),
            (4, 12),
            (7, 13),
            (7, 12),
            (4, 13),
            (5, 13),
            (1, 10),
            (2, 11),
            (6, 13),
            (6, 11),
            (3, 7),
            (4, 8),
        ] {
            let pos = Pos::new(x, y);
            assert!(board.is_legal(pos));
            board.play(pos);
        }
        board
    }

    #[test]
    fn renju_keeps_the_winning_three() {
        let mut board = renju_fork();
        let before = (board.hash(), board.ply());
        let (kind, moves) = generated(&mut board);
        assert_eq!(kind, Gen::Moves { forced: true });
        assert_eq!((board.hash(), board.ply()), before);
        assert!(moves.contains(&Pos::new(4, 11)));
        assert!(moves.contains(&Pos::new(3, 10)));
    }

    #[test]
    fn renju_counter_four_refutes_the_fork() {
        let mut board = renju_fork();
        board.play(Pos::new(0, 0));
        board.play(Pos::new(9, 11));
        // The same pivot is forbidden, but Black has a counter-four at (8, 11).
        let (kind, moves) = generated(&mut board);
        assert_eq!(kind, Gen::Moves { forced: true });
        assert!(moves.contains(&Pos::new(4, 11)));
        assert!(!moves.contains(&Pos::new(3, 10)));
    }

    #[test]
    fn empty_board_plays_center() {
        let mut board = Board::new(15);
        assert_eq!(
            generated(&mut board),
            (Gen::Moves { forced: false }, vec![Pos::new(7, 7)])
        );
    }

    #[test]
    fn open_four_against_us_is_lost() {
        // Black's (3..=6, 7) is an open four; White to move.
        let mut board = board_with(&[(3, 7), (3, 0), (4, 7), (5, 0), (5, 7), (7, 0), (6, 7)]);
        assert_eq!(generated(&mut board).0, Gen::Lost(2));
        // With an extra White stone far away, Black is to move and wins.
        board.play(Pos::new(13, 13));
        let (kind, _) = generated(&mut board);
        assert!(
            matches!(kind, Gen::Win(p) if p == Pos::new(2, 7) || p == Pos::new(7, 7)),
            "{kind:?}"
        );
    }

    #[test]
    fn caro_defends_two_fives_with_one_stone() {
        for rule in [Rule::Caro, Rule::FreestyleCaro] {
            let mut board = Board::with_rule(15, rule);
            for (x, y) in [
                (11, 13),
                (8, 12),
                (7, 10),
                (7, 9),
                (8, 9),
                (6, 11),
                (6, 10),
                (5, 10),
                (7, 12),
                (4, 11),
                (7, 8),
                (3, 11),
                (5, 11),
                (3, 12),
                (2, 13),
                (3, 10),
                (3, 13),
                (4, 12),
                (4, 13),
                (5, 13),
                (2, 10),
                (5, 12),
                (1, 13),
                (0, 13),
            ] {
                board.play(Pos::new(x, y));
            }
            // Black need not lose in four. After one defence and White's
            // reply the only way to stop both fives is to take (1, 12).
            let (kind, cells) = generated(&mut board);
            assert!(matches!(kind, Gen::Moves { .. }));
            assert!(cells.contains(&Pos::new(1, 8)));
            board.play(Pos::new(1, 8));
            board.play(Pos::new(2, 12));
            assert_eq!(board.p4_count(Color::White, Pattern4::AFive), 2);
            let block = Pos::new(1, 12);
            assert_eq!(generated(&mut board), (Gen::Moves { forced: true }, vec![block]));
            board.play(block);
            assert!(board.five_point(Color::White).is_none());
        }
    }

    #[test]
    fn caro_an_end_cap_can_be_five_steps_from_the_threat() {
        for rule in [Rule::Caro, Rule::FreestyleCaro] {
            let mut board = Board::with_rule(15, rule);
            for (x, y) in [(0, 0), (5, 7), (0, 2), (6, 7), (0, 4), (7, 7)] {
                board.play(Pos::new(x, y));
            }
            // White has two open-four points, so limit it to the one
            // at (8, 7) by closing the left one with a neutral stone.
            board.place_wall(Pos::new(2, 7));
            assert_eq!(board.p4(Pos::new(8, 7), Color::White), Pattern4::BFlex4);
            let (kind, cells) = generated(&mut board);
            assert_eq!(kind, Gen::Moves { forced: true });
            assert!(cells.contains(&Pos::new(3, 7)));
        }
    }

    #[test]
    fn standard_defences_include_a_winning_double_three() {
        // After White plays move 20, Black can win through either
        // four-three even though the fork itself does not stop both.
        let mut b = Board::with_rule(15, Rule::Standard);
        for (x, y) in [
            (4, 4),
            (6, 6),
            (8, 7),
            (7, 7),
            (7, 4),
            (7, 6),
            (5, 6),
            (7, 9),
            (7, 8),
            (8, 8),
            (9, 9),
            (6, 7),
            (6, 4),
            (5, 4),
            (4, 7),
            (6, 5),
            (5, 8),
            (10, 6),
            (9, 7),
            (9, 5),
        ] {
            b.play(Pos::new(x, y));
        }
        let fork = Pos::new(6, 9);
        assert_eq!(b.p4_count(Color::White, Pattern4::CBlock4Flex3), 2);
        assert_eq!(b.p4(fork, Color::Black), Pattern4::FFlex3x2);
        let before = b.hash();
        let (kind, cells) = generated(&mut b);
        assert_eq!(b.hash(), before);
        assert_eq!(b.side_to_move(), Color::Black);
        assert_eq!(kind, Gen::Moves { forced: true });
        for pos in [Pos::new(8, 6), Pos::new(6, 8), Pos::new(10, 4), fork] {
            assert!(cells.contains(&pos), "missing {pos:?} in {cells:?}");
        }
        assert_eq!(cells.len(), 4);

        // The forced block after White's counter-four gives Black two fives.
        b.play(fork);
        b.play(Pos::new(8, 6));
        assert_eq!(b.five_point(Color::White), Some(Pos::new(9, 6)));
        b.play(Pos::new(9, 6));
        assert_eq!(b.p4_count(Color::Black, Pattern4::AFive), 2);
        assert_eq!(generated(&mut b).0, Gen::Lost(2));
    }

    #[test]
    fn standard_double_three_must_survive_counterfours() {
        let fork = Pos::new(6, 9);
        let stones = [
            (4, 4),
            (6, 6),
            (8, 7),
            (7, 7),
            (7, 8),
            (7, 6),
            (6, 4),
            (6, 7),
            (4, 7),
            (6, 5),
            (5, 8),
            (10, 6),
            (9, 7),
            (9, 5),
        ];
        for reverse in [false, true] {
            let mut b = Board::with_rule(15, Rule::Standard);
            if reverse {
                // A distant first move swaps the colours in the same shape.
                b.play(Pos::new(14, 14));
            }
            for (x, y) in stones {
                b.play(Pos::new(x, y));
            }
            let us = b.side_to_move();
            assert_eq!(b.p4(fork, us), Pattern4::FFlex3x2);
            let (kind, cells) = generated(&mut b);
            assert_eq!(kind, Gen::Moves { forced: true });
            assert!(cells.contains(&fork));
            if !reverse {
                // Another White stone enables a counterattack.
                b.play(Pos::new(0, 0));
                b.play(Pos::new(6, 2));
                assert_eq!(b.p4(fork, us), Pattern4::FFlex3x2);
                let (kind, cells) = generated(&mut b);
                assert_eq!(kind, Gen::Moves { forced: true });
                assert!(!cells.contains(&fork));
                b.undo();
                b.undo();
                assert!(generated(&mut b).1.contains(&fork));
            }
        }
    }

    #[test]
    fn caro_counter_at_a_five_endpoint_refutes_a_four_three() {
        for rule in [Rule::Caro, Rule::FreestyleCaro] {
            let mut b = Board::with_rule(15, rule);
            for (x, y) in [
                (2, 7),
                (3, 7),
                (8, 4),
                (4, 7),
                (8, 5),
                (6, 7),
                (8, 6),
                (7, 5),
                (0, 0),
                (7, 6),
            ] {
                b.play(Pos::new(x, y));
            }
            // If White tries (7, 7), (8, 7) seals the row and makes
            // Black an open four. Other moves need not defend now.
            assert_eq!(b.p4(Pos::new(7, 7), Color::White), Pattern4::CBlock4Flex3);
            assert_eq!(b.p4(Pos::new(8, 7), Color::Black), Pattern4::BFlex4);
            let (kind, cells) = generated(&mut b);
            assert_eq!(kind, Gen::Moves { forced: false });
            assert!(cells.contains(&Pos::new(8, 7)));
        }
    }

    #[test]
    fn blocks_a_single_five_point() {
        // White's (3..=6, 0) is blocked on the left by Black's (2, 0).
        let mut board = board_with(&[(2, 0), (3, 0), (7, 7), (4, 0), (9, 9), (5, 0), (11, 11), (6, 0)]);
        assert_eq!(
            generated(&mut board),
            (Gen::Moves { forced: true }, vec![Pos::new(7, 0)])
        );
    }

    #[test]
    fn renju_white_blocks_can_release_black_threats() {
        use Color::{Black, White};
        use Pattern4::{BFlex4, CBlock4Flex3, Forbidden};

        // White stops every original threat but frees a different one.
        let check = |moves: &[(usize, usize)], threat, block, freed, after| {
            let mut b = Board::with_rule(15, Rule::Renju);
            for &(x, y) in moves {
                let pos = Pos::new(x, y);
                assert!(b.is_legal(pos));
                b.play(pos);
            }
            assert_eq!(b.side_to_move(), White);
            let points = threat_points(&b, Black, threat);
            assert!(!points.is_empty());
            assert_eq!(b.p4(freed, Black), Forbidden);
            assert_eq!(stops_all(&b, &points, Black, block, threat), None);
            b.play(block);
            assert!(points.iter().all(|&p| p == block || b.p4(p, Black) < threat));
            assert_eq!(b.p4(freed, Black), after);
            b.undo();
            assert_eq!(b.p4(freed, Black), Forbidden);
        };
        check(
            &[
                (0, 6),
                (4, 8),
                (0, 8),
                (5, 7),
                (3, 6),
                (5, 6),
                (4, 5),
                (0, 4),
                (0, 7),
                (1, 7),
                (2, 7),
            ],
            BFlex4,
            Pos::new(1, 8),
            Pos::new(0, 9),
            BFlex4,
        );
        check(
            &[
                (7, 4),
                (6, 3),
                (8, 5),
                (6, 8),
                (9, 7),
                (7, 9),
                (9, 8),
                (3, 6),
                (8, 8),
                (2, 7),
                (10, 7),
                (10, 4),
                (9, 5),
            ],
            CBlock4Flex3,
            Pos::new(11, 8),
            Pos::new(9, 6),
            BFlex4,
        );
        check(
            &[
                (10, 6),
                (7, 6),
                (10, 8),
                (8, 10),
                (9, 9),
                (12, 8),
                (11, 7),
                (10, 9),
                (8, 6),
                (9, 7),
                (10, 4),
                (9, 5),
                (9, 6),
                (9, 10),
                (11, 5),
            ],
            CBlock4Flex3,
            Pos::new(11, 6),
            Pos::new(12, 6),
            CBlock4Flex3,
        );

        // With no forbidden points, both answers are conclusive.
        let mut b = Board::with_rule(15, Rule::Renju);
        for (x, y) in [(6, 5), (12, 12), (7, 5), (12, 2), (8, 5)] {
            b.play(Pos::new(x, y));
        }
        let points = threat_points(&b, Black, BFlex4);
        assert_eq!(points.len(), 2);
        assert_eq!(b.p4_count(Black, Forbidden), 0);
        assert_eq!(stops_all(&b, &points, Black, Pos::new(4, 5), BFlex4), Some(false));
        assert_eq!(stops_all(&b, &points, Black, Pos::new(5, 5), BFlex4), Some(true));
    }

    #[test]
    fn defends_open_three() {
        // White's open three (6..=8, 5) with plenty of room; Black to move.
        let mut board = board_with(&[(7, 7), (6, 5), (12, 12), (7, 5), (12, 2), (8, 5)]);
        let (kind, cells) = generated(&mut board);
        assert_eq!(kind, Gen::Moves { forced: true });
        // With room on both sides only the adjacent ends stop the open four.
        assert_eq!(cells, vec![Pos::new(5, 5), Pos::new(9, 5)]);
    }

    #[test]
    fn a_double_four_can_be_two_steps_from_the_nearest_stone() {
        use crate::board::CandidateRange;
        let mut board = Board::with_candidates(15, Rule::Freestyle, CandidateRange::Square1Line2);
        // At the corner both fours have a gap next to the new stone.
        for (x, y) in [(2, 0), (0, 2), (3, 0), (0, 3), (4, 0), (0, 4)] {
            board.play(Pos::new(x, y));
            board.pass();
        }
        let points = threat_points(&board, Color::Black, Pattern4::BFlex4);
        assert!(points.contains(&Pos::new(0, 0)));
        let expected: Vec<_> = board
            .area_cells()
            .filter(|&p| board.is_empty(p) && board.p4(p, Color::Black) == Pattern4::BFlex4)
            .collect();
        assert_eq!(points, expected);
    }

    #[test]
    fn counter_fours_include_later_moves_after_a_shared_defence() {
        // Black can block White's open three and make a four at (5, 5).
        let mut board = board_with(&[(5, 6), (6, 5), (5, 7), (7, 5), (5, 8), (8, 5)]);
        let shared = Pos::new(5, 5);
        let later = Pos::new(5, 9);
        let (kind, cells) = generated(&mut board);
        assert_eq!(kind, Gen::Moves { forced: true });
        assert_eq!(cells.iter().filter(|&&p| p == shared).count(), 1);
        assert!(cells.contains(&later));
    }

    #[test]
    fn split_three_has_three_defences() {
        // White's split three (5, 5), (6, 5), (8, 5): the gap and both ends.
        let mut board = board_with(&[(7, 7), (5, 5), (12, 12), (6, 5), (12, 2), (8, 5)]);
        let (kind, cells) = generated(&mut board);
        assert_eq!(kind, Gen::Moves { forced: true });
        assert_eq!(cells, vec![Pos::new(4, 5), Pos::new(7, 5), Pos::new(9, 5)]);
    }

    #[test]
    fn two_open_threes_are_lost() {
        let mut board = board_with(&[
            (0, 14),
            (6, 5),
            (14, 14),
            (7, 5),
            (14, 0),
            (8, 5),
            (0, 0),
            (6, 9),
            (7, 14),
            (7, 9),
            (7, 0),
            (8, 9),
        ]);
        assert_eq!(generated(&mut board).0, Gen::Lost(4));
    }

    #[test]
    fn fours_are_listed_strongest_first() {
        let mut board = board_with(&[(5, 7), (0, 0), (6, 7), (0, 2), (7, 7), (0, 4)]);
        let mut moves = Vec::new();
        generate_fours(&mut board, &mut moves);
        // The open three makes open fours at (4, 7) and (8, 7) and split
        // fours at (3, 7) and (9, 7).
        let first: Vec<Pos> = moves.iter().take(2).map(|m| m.pos).collect();
        assert!(first.contains(&Pos::new(4, 7)) && first.contains(&Pos::new(8, 7)));
        assert_eq!(moves.len(), 4);
        board.play(Pos::new(4, 7));
        assert_eq!(board.p4_count(Color::Black, Pattern4::AFive), 2);
    }
}
