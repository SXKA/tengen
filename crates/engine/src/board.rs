//! Board representation with incrementally updated line patterns.
//!
//! Stones are kept as one bitmask per color, direction and line, padded by 5
//! bits on each side so the window around any cell is a single shift.
//! Every empty cell caches, for both colors, its pattern in each direction,
//! the order-independent pattern code of those four, and their combination
//! (`Pattern4`). Placing or removing a stone only touches the cells within a
//! window's reach (4 in freestyle, 5 otherwise) along the 4 lines through
//! it.
//!
//! Under renju rules the cached combination of a cell where Black may not
//! play is [`Pattern4::Forbidden`]. Overlines and double fours are exact;
//! double threes are candidates until [`Board::is_forbidden`] checks that
//! both threes can really become straight fours.

use crate::eval;
use crate::pattern::{LINE_FORBIDDEN, LineTable, Pattern, Pattern4, PatternCode, Patterns, Tables};
use crate::rule::Rule;

/// Largest supported board side.
pub const MAX_SIZE: usize = 20;
/// Bits of padding on each side of a line mask: half the widest window.
const PAD: usize = 5;
/// Row stride of [`Pos`]; a power of two so coordinates are shifts.
const STRIDE: usize = 32;
/// Number of cell slots, including the unused columns past the stride.
pub const CELLS: usize = STRIDE * MAX_SIZE;
/// Rows of off-board cells above and below the board in [`Board`]'s cell
/// array, so that walking up to 5 steps from any cell never leaves it (a
/// step left from column 0 lands at the end of the row above, hence one row
/// more than 5).
const PAD_ROWS: usize = 6;
/// Cell array length, padding included.
const SLOTS: usize = STRIDE * (MAX_SIZE + 2 * PAD_ROWS);

/// Index of `pos` in the padded cell array.
#[inline]
fn slot(pos: Pos) -> usize {
    pos.index() + STRIDE * PAD_ROWS
}
/// Lines per direction (diagonals have `2 * size - 1`).
const LINES: usize = 2 * MAX_SIZE - 1;
/// Step between neighbouring cells for each direction, in [`Pos`] units.
const DELTA: [isize; 4] = [1, STRIDE as isize, STRIDE as isize + 1, 1 - STRIDE as isize];

/// A player.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Color {
    Black = 0,
    White = 1,
}

impl Color {
    /// The other player.
    #[inline]
    pub fn opponent(self) -> Color {
        match self {
            Color::Black => Color::White,
            Color::White => Color::Black,
        }
    }

    #[inline]
    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// A cell on the board, packed as `y * 32 + x`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pos(u16);

impl Pos {
    /// Placeholder for "no move", e.g. in empty table entries.
    pub const NONE: Pos = Pos(u16::MAX);

    /// The cell at column `x` and row `y`.
    #[inline]
    pub fn new(x: usize, y: usize) -> Pos {
        debug_assert!(x < MAX_SIZE && y < MAX_SIZE);
        Pos((y * STRIDE + x) as u16)
    }

    /// Column, starting at 0.
    #[inline]
    pub fn x(self) -> usize {
        self.0 as usize % STRIDE
    }

    /// Row, starting at 0.
    #[inline]
    pub fn y(self) -> usize {
        self.0 as usize / STRIDE
    }

    /// Index into per-cell arrays of length [`CELLS`].
    #[inline]
    pub fn index(self) -> usize {
        self.0 as usize
    }

    /// Raw 16-bit value, for compact storage.
    #[inline]
    pub fn raw(self) -> u16 {
        self.0
    }

    /// Inverse of [`Pos::raw`].
    #[inline]
    pub fn from_raw(raw: u16) -> Pos {
        Pos(raw)
    }

    /// Chebyshev distance between two cells.
    pub fn distance(self, other: Pos) -> usize {
        self.x().abs_diff(other.x()).max(self.y().abs_diff(other.y()))
    }
}

/// Inclusive rectangle around the stones where candidate moves live.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x0: u8,
    pub y0: u8,
    pub x1: u8,
    pub y1: u8,
}

/// Candidate coverage that depends on the opening sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BorderExpansion {
    rows: [u32; MAX_SIZE],
    area: Area,
}

impl Area {
    fn empty() -> Area {
        Area {
            x0: u8::MAX,
            y0: u8::MAX,
            x1: 0,
            y1: 0,
        }
    }
}

/// Iterator over the cells of an [`Area`], row by row.
pub struct AreaCells {
    x: u8,
    y: u8,
    x0: u8,
    x1: u8,
    y1: u8,
}

impl Iterator for AreaCells {
    type Item = Pos;

    #[inline]
    fn next(&mut self) -> Option<Pos> {
        // An empty area has x0 > x1 and y0 > y1.
        if self.y > self.y1 || self.x > self.x1 {
            return None;
        }
        let pos = Pos::new(self.x as usize, self.y as usize);
        if self.x == self.x1 {
            self.x = self.x0;
            self.y += 1;
        } else {
            self.x += 1;
        }
        Some(pos)
    }
}

/// Iterator of [`Board::candidates`].
pub struct Candidates<'a> {
    cand: &'a [u32; MAX_SIZE],
    y: usize,
    y1: usize,
    xmask: u32,
    row: u32,
}

impl Iterator for Candidates<'_> {
    type Item = Pos;

    #[inline]
    fn next(&mut self) -> Option<Pos> {
        while self.row == 0 {
            if self.y >= self.y1 {
                return None;
            }
            self.y += 1;
            self.row = self.cand[self.y] & self.xmask;
        }
        let x = self.row.trailing_zeros() as usize;
        self.row &= self.row - 1;
        Some(Pos::new(x, self.y))
    }
}

/// Stone codes of [`Board::stones`].
const EMPTY: u8 = 0;
const BLACK: u8 = 1;
const WALL: u8 = 3;
/// Off the board: never empty, never updated.
const OFF: u8 = 4;

/// Pattern of a line-table entry (low four bits; see [`LINE_FORBIDDEN`]).
const PATTERN_OF: [Pattern; 16] = {
    let mut out = [Pattern::Dead; 16];
    let mut i = 0;
    while i < Pattern::COUNT {
        out[i] = Pattern::ALL[i];
        i += 1;
    }
    out
};

/// Cached patterns for one cell.
#[derive(Clone, Copy)]
struct Cell {
    /// Pattern code per color.
    pcode: [PatternCode; 2],
    /// Pattern combination per color.
    p4: [Pattern4; 2],
    /// Line pattern per color and direction.
    pattern: [Patterns; 2],
    /// Per color, one bit per direction whose line alone forbids the move
    /// (renju Black only).
    flags: [u8; 2],
}

impl Cell {
    fn black_fours(&self) -> usize {
        (0..4)
            .map(|dir| self.pattern[0].get(dir))
            .filter(|&p| p.is_block4() || p == Pattern::F4)
            .count()
    }
}

const EMPTY_CELL: Cell = Cell {
    pcode: [0; 2],
    p4: [Pattern4::None; 2],
    pattern: [Patterns::EMPTY; 2],
    flags: [0; 2],
};

/// Which empty cells near the stones are candidate moves, as Rapfi's
/// `candidate_range` (and two narrower ranges of Tengen's own): every cell
/// within `square` steps of a stone in both directions, plus those up to
/// `line` steps away along the eight lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateRange {
    /// The 3x3 square and two steps along the lines.
    Square1Line2,
    /// The 3x3 square and three steps along the lines.
    Square1Line3,
    /// The 5x5 square.
    Square2,
    /// The 5x5 square and three steps along the lines.
    Square2Line3,
    /// The 7x7 square.
    Square3,
    /// The 7x7 square and four steps along the lines.
    Square3Line4,
    /// The 9x9 square.
    Square4,
}

impl CandidateRange {
    /// Every range, in increasing size.
    pub const ALL: [CandidateRange; 7] = [
        CandidateRange::Square1Line2,
        CandidateRange::Square1Line3,
        CandidateRange::Square2,
        CandidateRange::Square2Line3,
        CandidateRange::Square3,
        CandidateRange::Square3Line4,
        CandidateRange::Square4,
    ];

    /// The name Rapfi's configuration uses, such as `square2_line3`.
    pub fn name(self) -> &'static str {
        match self {
            CandidateRange::Square1Line2 => "square1_line2",
            CandidateRange::Square1Line3 => "square1_line3",
            CandidateRange::Square2 => "square2",
            CandidateRange::Square2Line3 => "square2_line3",
            CandidateRange::Square3 => "square3",
            CandidateRange::Square3Line4 => "square3_line4",
            CandidateRange::Square4 => "square4",
        }
    }

    /// The range with this [`name`](CandidateRange::name).
    pub fn parse(text: &str) -> Option<CandidateRange> {
        CandidateRange::ALL.into_iter().find(|r| r.name() == text.trim())
    }

    /// Steps in the square, and along the lines.
    const fn reach(self) -> (i8, i8) {
        match self {
            CandidateRange::Square1Line2 => (1, 2),
            CandidateRange::Square1Line3 => (1, 3),
            CandidateRange::Square2 => (2, 2),
            CandidateRange::Square2Line3 => (2, 3),
            CandidateRange::Square3 => (3, 3),
            CandidateRange::Square3Line4 => (3, 4),
            CandidateRange::Square4 => (4, 4),
        }
    }

    /// Whether a stone makes the cell (dx, dy) away a candidate.
    pub const fn contains(self, dx: i8, dy: i8) -> bool {
        let (square, line) = self.reach();
        let (ax, ay) = (dx.unsigned_abs() as i8, dy.unsigned_abs() as i8);
        let on_line = ax == 0 || ay == 0 || ax == ay;
        !(dx == 0 && dy == 0) && ((ax <= square && ay <= square) || (on_line && ax <= line && ay <= line))
    }

    /// How far from a stone its candidates reach.
    fn radius(self) -> usize {
        let (square, line) = self.reach();
        square.max(line) as usize
    }

    /// The stencil as a bit mask per row offset -MAX_REACH..=MAX_REACH,
    /// bit dx + MAX_REACH.
    fn rows(self) -> &'static [u64; CAND_ROWS] {
        const fn stencil(range: CandidateRange) -> [u64; CAND_ROWS] {
            let mut rows = [0u64; CAND_ROWS];
            let mut dy = -MAX_REACH;
            while dy <= MAX_REACH {
                let mut dx = -MAX_REACH;
                while dx <= MAX_REACH {
                    if range.contains(dx, dy) {
                        rows[(dy + MAX_REACH) as usize] |= 1 << (dx + MAX_REACH);
                    }
                    dx += 1;
                }
                dy += 1;
            }
            rows
        }
        const TABLES: [[u64; CAND_ROWS]; 7] = [
            stencil(CandidateRange::Square1Line2),
            stencil(CandidateRange::Square1Line3),
            stencil(CandidateRange::Square2),
            stencil(CandidateRange::Square2Line3),
            stencil(CandidateRange::Square3),
            stencil(CandidateRange::Square3Line4),
            stencil(CandidateRange::Square4),
        ];
        &TABLES[self as usize]
    }
}

/// The farthest any [`CandidateRange`] reaches.
const MAX_REACH: i8 = 4;
/// Candidate rows a move can change.
const CAND_ROWS: usize = 2 * MAX_REACH as usize + 1;

static DEFAULT_RANGE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(CandidateRange::Square2 as u8);

/// The candidate range new boards get.
pub fn default_candidate_range() -> CandidateRange {
    CandidateRange::ALL[DEFAULT_RANGE.load(std::sync::atomic::Ordering::Relaxed) as usize]
}

/// Give new boards `range`.
pub fn set_default_candidate_range(range: CandidateRange) {
    DEFAULT_RANGE.store(range as u8, std::sync::atomic::Ordering::Relaxed);
}

/// Undo information for one move.
#[derive(Clone, Copy)]
struct Undo {
    pos: Pos,
    area: Area,
    /// Length of [`Board::journal`] before the move.
    journal_len: u32,
    value: [i32; 2],
    value_late: [i32; 2],
    p4_count: [[u16; Pattern4::COUNT]; 2],
    windows: [[i16; 6]; 2],
    /// Border expansion can change rows far from the last move, even
    /// after a pass. Keep the entire mask from before this ply.
    cand: [u32; MAX_SIZE],
}

/// Zobrist keys, derived deterministically so every board agrees.
struct Zobrist {
    stone: [[u64; CELLS]; 2],
    side: u64,
    /// Per rule, so positions under different rules never share entries.
    /// Freestyle's is zero.
    rule: [u64; Rule::COUNT],
    wall: [u64; CELLS],
}

fn zobrist() -> &'static Zobrist {
    static KEYS: std::sync::OnceLock<Box<Zobrist>> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        let mut state = 0x7465_6e67_656e_0001u64; // "tengen" seed
        let mut next = || {
            // splitmix64
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        let mut keys = Box::new(Zobrist {
            stone: [[0; CELLS]; 2],
            side: 0,
            rule: [0; Rule::COUNT],
            wall: [0; CELLS],
        });
        for key in keys.stone.iter_mut().flatten() {
            *key = next();
        }
        keys.side = next();
        for key in keys.rule.iter_mut().skip(1) {
            *key = next();
        }
        for key in keys.wall.iter_mut() {
            *key = next();
        }
        keys
    })
}

/// A Gomoku position with the move history that led to it.
#[derive(Clone)]
pub struct Board {
    size: usize,
    rule: Rule,
    /// Occupancy, including the off-board rim. The pattern journal only
    /// records neighbours that stay empty, so it need not save these bytes.
    /// 0 empty, 1 black, 2 white, 3 neutral stone, 4 off the board.
    stones: Box<[u8; SLOTS]>,
    /// Pattern state for each cell, indexed like stones.
    cells: Box<[Cell; SLOTS]>,
    /// Stones per color, direction and line, bit `pos + 5`.
    lines: [[[u32; LINES]; 4]; 2],
    /// Stones of neither color, the same way.
    walls: [[u32; LINES]; 4],
    /// Off-board bits per direction and line.
    edges: [[u32; LINES]; 4],
    /// Per-color 11-cell tables, or `None` for freestyle's 9-cell table.
    large: Option<[&'static LineTable; 2]>,
    /// Whether Black has forbidden moves.
    renju: bool,
    /// Evaluation tables for the rule.
    values: &'static eval::CellValues,
    walls_placed: usize,
    /// Passes (null moves) in `history`, which hold no stone.
    passes: usize,
    history: Vec<Undo>,
    /// Patterns before the moves in `history` changed them. Undo restores
    /// the patterns and clears the played stone separately.
    journal: Vec<(u16, Cell)>,
    area: Area,
    range: CandidateRange,
    /// Candidate cells ([`Board::is_candidate`]), one bit per column, by
    /// row: kept with each move so listing them skips the scan.
    cand: [u32; MAX_SIZE],
    hash: u64,
    /// Sum of [`eval::CellValues`] over empty cells, per color.
    value: [i32; 2],
    /// The same with the late-game table.
    value_late: [i32; 2],
    /// Number of empty cells with each combination, per color.
    p4_count: [[u16; Pattern4::COUNT]; 2],
    /// Five-cell windows on the board still open to each color (none of the
    /// opponent's stones or walls in them), by how many of its own stones
    /// they hold: room the color has left to make five.
    windows: [[i16; 6]; 2],
}

impl Board {
    /// An empty freestyle board with `size` rows and columns (5 to 20).
    pub fn new(size: usize) -> Board {
        Board::with_rule(size, Rule::Freestyle)
    }

    /// An empty board with `size` rows and columns (5 to 20) for `rule`,
    /// with the [default candidate range](default_candidate_range).
    pub fn with_rule(size: usize, rule: Rule) -> Board {
        Board::with_candidates(size, rule, default_candidate_range())
    }

    /// An empty board for `rule` whose candidate moves are `range`.
    pub fn with_candidates(size: usize, rule: Rule, range: CandidateRange) -> Board {
        assert!((5..=MAX_SIZE).contains(&size), "unsupported board size {size}");
        let large = LineTable::get(rule, true)
            .zip(LineTable::get(rule, false))
            .map(|(b, w)| [b, w]);
        let mut board = Board {
            size,
            rule,
            cells: Box::new([EMPTY_CELL; SLOTS]),
            stones: Box::new([OFF; SLOTS]),
            lines: [[[0; LINES]; 4]; 2],
            walls: [[0; LINES]; 4],
            edges: [[0; LINES]; 4],
            large,
            renju: rule == Rule::Renju,
            values: eval::CellValues::for_rule(rule),
            walls_placed: 0,
            passes: 0,
            history: Vec::with_capacity(size * size),
            journal: Vec::with_capacity(40 * size * size),
            area: Area::empty(),
            range,
            cand: [0; MAX_SIZE],
            hash: zobrist().rule[rule.index()],
            value: [0; 2],
            value_late: [0; 2],
            p4_count: [[0; Pattern4::COUNT]; 2],
            windows: [[0; 6]; 2],
        };
        for dir in 0..4 {
            for line in 0..LINES {
                let mut edge = 0u32;
                for bit in 0..32 {
                    if board.cell_at(dir, line, bit as isize - PAD as isize).is_none() {
                        edge |= 1 << bit;
                    }
                }
                board.edges[dir][line] = edge;
                // Every window on an empty board is open to both colors.
                for start in 0..=32 - 5 {
                    if edge & (0x1f << start) == 0 {
                        board.windows[0][0] += 1;
                        board.windows[1][0] += 1;
                    }
                }
            }
        }
        let tables = Tables::get();
        for y in 0..size {
            for x in 0..size {
                board.stones[slot(Pos::new(x, y))] = EMPTY;
                board.refresh_cell(Pos::new(x, y), tables);
            }
        }
        board.recount();
        board
    }

    /// Board side length.
    #[inline]
    pub fn size(&self) -> usize {
        self.size
    }

    /// The rules of the game on this board.
    #[inline]
    pub fn rule(&self) -> Rule {
        self.rule
    }

    /// The evaluation tables in use on this board.
    #[inline]
    pub fn values(&self) -> &'static eval::CellValues {
        self.values
    }

    /// Number of plies played, including passes.
    #[inline]
    pub fn ply(&self) -> usize {
        self.history.len()
    }

    /// Stones actually played, excluding search passes and walls.
    #[inline]
    pub(crate) fn stone_count(&self) -> usize {
        self.history.len() - self.passes
    }

    /// The player to move. Black moves first.
    #[inline]
    pub fn side_to_move(&self) -> Color {
        if self.history.len().is_multiple_of(2) {
            Color::Black
        } else {
            Color::White
        }
    }

    /// Zobrist hash of the position, including the side to move.
    #[inline]
    pub fn hash(&self) -> u64 {
        self.hash
    }

    /// [`Board::hash`] after the side to move plays `pos`.
    #[inline]
    pub fn hash_after(&self, pos: Pos) -> u64 {
        self.hash ^ zobrist().stone[self.side_to_move().index()][pos.index()] ^ zobrist().side
    }

    /// Whether `pos` is on the board.
    #[inline]
    pub fn contains(&self, pos: Pos) -> bool {
        pos.x() < self.size && pos.y() < self.size
    }

    /// The stone on `pos`, if it belongs to a player.
    #[inline]
    pub fn stone(&self, pos: Pos) -> Option<Color> {
        match self.stones[slot(pos)] {
            1 => Some(Color::Black),
            2 => Some(Color::White),
            _ => None,
        }
    }

    /// Whether `pos` holds a stone of neither player (see
    /// [`Board::place_wall`]).
    #[inline]
    pub fn is_wall(&self, pos: Pos) -> bool {
        self.contains(pos) && self.stones[slot(pos)] == WALL
    }

    /// Whether `pos` is on the board and empty.
    #[inline]
    pub fn is_empty(&self, pos: Pos) -> bool {
        self.contains(pos) && self.stones[slot(pos)] == EMPTY
    }

    /// Whether `pos` is empty and close enough to a stone to be worth playing.
    #[inline]
    pub fn is_candidate(&self, pos: Pos) -> bool {
        pos.y() < MAX_SIZE && (self.cand[pos.y()] >> pos.x()) & 1 == 1
    }

    /// Moves played so far, oldest first.
    pub fn moves(&self) -> impl ExactSizeIterator<Item = Pos> + '_ {
        self.history.iter().map(|u| u.pos)
    }

    /// Cells holding a stone of neither player, row by row.
    pub fn walls(&self) -> impl Iterator<Item = Pos> + '_ {
        let n = self.size;
        (0..n * n)
            .map(move |i| Pos::new(i % n, i / n))
            .filter(|&p| self.is_wall(p))
    }

    /// The most recent move, if any.
    #[inline]
    pub fn last_move(&self) -> Option<Pos> {
        self.history.last().map(|u| u.pos)
    }

    /// The move `back` plies ago (0 is the last move).
    #[inline]
    pub fn recent_move(&self, back: usize) -> Option<Pos> {
        self.history.len().checked_sub(back + 1).map(|i| self.history[i].pos)
    }

    /// The stone `color` placed `back` of its own moves ago (0: its last
    /// move), or `None` if it had not moved that often or passed then.
    ///
    /// Naming the player avoids counting plies by hand: before a move the
    /// side to move's last stone is one ply back, after it two.
    #[inline]
    pub fn stone_of(&self, color: Color, back: usize) -> Option<Pos> {
        let first = if color == self.side_to_move() { 1 } else { 0 };
        self.recent_move(first + 2 * back).filter(|&p| p != Pos::NONE)
    }

    /// Number of empty cells, excluding walls in continuous games.
    #[inline]
    pub fn empty_count(&self) -> usize {
        self.size * self.size - self.stone_count() - self.walls_placed
    }

    /// Whether every cell is occupied.
    #[inline]
    pub fn is_full(&self) -> bool {
        self.stone_count() + self.walls_placed == self.size * self.size
    }

    /// Pattern a stone of `color` would form on `pos` along `dir`.
    #[inline]
    pub fn pattern(&self, pos: Pos, color: Color, dir: usize) -> Pattern {
        self.cells[slot(pos)].pattern[color.index()].get(dir)
    }

    /// What `color` would form on the empty `f` if its opponent also held
    /// the empty `q`, without playing it. Returns `None` for Renju Black,
    /// whose forbidden points can become new threats when White plays.
    #[inline]
    pub fn p4_if_opponent_at(&self, f: Pos, color: Color, q: Pos) -> Option<Pattern4> {
        if self.renju && color == Color::Black {
            return None;
        }
        Some(self.projected_p4(f, color, q))
    }

    /// Raw pattern at the empty point `f` after an opposing stone at `q`.
    /// For Renju Black this includes tentative fouls. A single projection
    /// cannot rule out a newly available threat on a different point.
    #[inline]
    pub(crate) fn projected_p4(&self, f: Pos, color: Color, q: Pos) -> Pattern4 {
        let reach = if self.large.is_some() { 5 } else { 4 };
        let dx = q.x() as i32 - f.x() as i32;
        let dy = q.y() as i32 - f.y() as i32;
        let d = dx.abs().max(dy.abs());
        let dir = if d == 0 || d > reach {
            None
        } else if dy == 0 {
            Some(0)
        } else if dx == 0 {
            Some(1)
        } else if dx == dy {
            Some(2)
        } else if dx == -dy {
            Some(3)
        } else {
            None
        };
        let Some(dir) = dir else {
            return self.p4(f, color);
        };
        let tables = Tables::get();
        let (line, at) = self.line_of(f, dir);
        let (_, at_q) = self.line_of(q, dir);
        let c = color.index();
        let own = self.lines[c][dir][line] >> at;
        let other = (self.lines[1 - c][dir][line] | 1u32 << (at_q + PAD)) >> at;
        let edge = self.edges[dir][line] >> at;
        let block = edge | (self.walls[dir][line] >> at);
        let cell = &self.cells[slot(f)];
        let mut patterns = cell.pattern[c];
        match self.large {
            None => {
                patterns.set(dir, tables.line(own >> 1, (other | block) >> 1));
                tables.pattern4(tables.packed_code(patterns))
            }
            Some(large) => {
                let entry = large[c].entry(own | edge, other | block);
                patterns.set(dir, PATTERN_OF[(entry & 0x0f) as usize]);
                let flags = (cell.flags[c] & !(1 << dir)) | ((entry & LINE_FORBIDDEN != 0) as u8) << dir;
                self.combine(c, tables.packed_code(patterns), flags, tables)
            }
        }
    }

    /// Pattern code of `pos` for `color`.
    #[inline]
    pub fn pcode(&self, pos: Pos, color: Color) -> PatternCode {
        self.cells[slot(pos)].pcode[color.index()]
    }

    /// What a stone of `color` would form on `pos` (empty cells only).
    ///
    /// Under renju rules, [`Pattern4::Forbidden`] for Black may still be a
    /// legal double three; see [`Board::is_forbidden`].
    #[inline]
    pub fn p4(&self, pos: Pos, color: Color) -> Pattern4 {
        self.cells[slot(pos)].p4[color.index()]
    }

    /// The direction in which a stone of `color` on `pos` would complete a
    /// winning line, if any.
    pub fn five_direction(&self, pos: Pos, color: Color) -> Option<usize> {
        (0..4).find(|&dir| self.pattern(pos, color, dir) == Pattern::F5)
    }

    /// A single four can be hidden by a tentative double three. Only
    /// Black in Renju can have this flag. Check legality before playing.
    pub(crate) fn ambiguous_four(&self, pos: Pos) -> bool {
        let cell = &self.cells[slot(pos)];
        cell.p4[Color::Black.index()] == Pattern4::Forbidden && cell.flags[0] == 0 && cell.black_fours() == 1
    }

    /// Whether either three is fake may change when White attacks.
    #[cold]
    pub(crate) fn has_ambiguous_four(&self) -> bool {
        self.p4_count(Color::Black, Pattern4::Forbidden) > 0 && self.candidates().any(|p| self.ambiguous_four(p))
    }

    /// Under renju, whether Black has empty cells left but may play on none
    /// of them: it must play a forbidden one, and loses.
    pub fn black_out_of_moves(&mut self) -> bool {
        if !self.renju {
            return false;
        }
        let empty = self.p4_count_at_least(Color::Black, Pattern4::None);
        if empty == 0 || self.p4_count(Color::Black, Pattern4::Forbidden) != empty {
            return false;
        }
        let n = self.size;
        let cells: Vec<Pos> = (0..n * n)
            .map(|i| Pos::new(i % n, i / n))
            .filter(|&p| self.is_empty(p))
            .collect();
        cells.into_iter().all(|p| self.is_forbidden(p))
    }

    /// Whether Black may not play on `pos` under renju rules: an overline,
    /// two fours or two real open threes at once, unless the move makes
    /// five. Always false under other rules, for occupied cells, and where
    /// [`Board::p4`] is not [`Pattern4::Forbidden`].
    ///
    /// A double three is real only if both threes can become straight fours
    /// by legal moves that do not also make five. Try each extension
    /// recursively and restore the board before returning.
    pub fn is_forbidden(&mut self, pos: Pos) -> bool {
        if !self.renju || !self.is_empty(pos) {
            return false;
        }
        let cell = self.cells[slot(pos)];
        if cell.p4[0] != Pattern4::Forbidden {
            return false;
        }
        if cell.flags[0] != 0 {
            return true;
        }
        if cell.black_fours() >= 2 {
            return true;
        }
        self.set_stone(pos, BLACK);
        let mut threes = 0;
        for dir in 0..4 {
            if cell.pattern[0].get(dir).is_flex3() && self.straight_four_follows(pos, dir) {
                threes += 1;
                if threes == 2 {
                    break;
                }
            }
        }
        self.set_stone(pos, EMPTY);
        threes >= 2
    }

    /// With a black stone on `pos`, whether Black can make a straight four
    /// through it along `dir` without also making five (RIF rule 3) or
    /// playing a forbidden move. The extension is next to the connected
    /// black stones on either side of `pos`.
    fn straight_four_follows(&mut self, pos: Pos, dir: usize) -> bool {
        for side in [-1isize, 1] {
            for k in 1..=4 {
                let Some(q) = self.step(pos, dir, side * k) else { break };
                match self.stones[slot(q)] {
                    BLACK => continue,
                    EMPTY => {
                        if self.pattern(q, Color::Black, dir) == Pattern::F4
                            && self.p4(q, Color::Black) != Pattern4::AFive
                            && !self.is_forbidden(q)
                        {
                            return true;
                        }
                        break;
                    }
                    _ => break,
                }
            }
        }
        false
    }

    /// Whether the side to move may play on `pos`: empty, and not forbidden.
    pub fn is_legal(&mut self, pos: Pos) -> bool {
        self.is_empty(pos) && !(self.side_to_move() == Color::Black && self.is_forbidden(pos))
    }

    /// Number of empty cells where `color` would form `p4`.
    #[inline]
    pub fn p4_count(&self, color: Color, p4: Pattern4) -> u32 {
        self.p4_count[color.index()][p4 as usize] as u32
    }

    /// Number of empty cells where `color` would form at least `p4`.
    pub fn p4_count_at_least(&self, color: Color, p4: Pattern4) -> u32 {
        self.p4_count[color.index()][p4 as usize..]
            .iter()
            .map(|&n| n as u32)
            .sum()
    }

    /// Sum of empty-cell values for `color` (see [`eval::CellValues`]).
    #[inline]
    pub fn pattern_value(&self, color: Color) -> i32 {
        self.value[color.index()]
    }

    /// Sums of empty-cell values for `color`, with the early- and the
    /// late-game table, before the last move (now if no move was played).
    #[inline]
    pub fn previous_pattern_values(&self, color: Color) -> (i32, i32) {
        match self.history.last() {
            Some(undo) => (undo.value[color.index()], undo.value_late[color.index()]),
            None => (self.value[color.index()], self.value_late[color.index()]),
        }
    }

    /// Sum of empty-cell values for `color` with the late-game table.
    #[inline]
    pub fn pattern_value_late(&self, color: Color) -> i32 {
        self.value_late[color.index()]
    }

    /// Which cells near the stones are candidates.
    pub fn candidate_range(&self) -> CandidateRange {
        self.range
    }

    /// Rectangle containing every candidate move.
    #[inline]
    pub fn area(&self) -> Area {
        self.area
    }

    /// Every cell of the candidate area, row by row. Empty when no stone has
    /// been played.
    pub fn area_cells(&self) -> AreaCells {
        let a = self.area;
        AreaCells {
            x: a.x0,
            y: a.y0,
            x0: a.x0,
            x1: a.x1,
            y1: a.y1,
        }
    }

    /// Candidate bits in an on-board row, one bit per column.
    #[inline]
    pub(crate) fn candidate_row(&self, y: usize) -> u32 {
        self.cand[y]
    }

    /// Empty cells near stones, row by row.
    pub fn candidates(&self) -> Candidates<'_> {
        let a = self.area;
        if a.y0 > a.y1 || a.x0 > a.x1 {
            return Candidates {
                cand: &self.cand,
                y: 1,
                y1: 0,
                xmask: 0,
                row: 0,
            };
        }
        let xmask = ((1u64 << (a.x1 as u32 + 1)) - (1u64 << a.x0)) as u32;
        Candidates {
            cand: &self.cand,
            y: a.y0 as usize,
            y1: a.y1 as usize,
            xmask,
            row: self.cand[a.y0 as usize] & xmask,
        }
    }

    /// After a stone on `pos`: every empty cell its candidate range covers
    /// is now a candidate, and `pos` no longer is.
    #[inline]
    fn add_candidates(&mut self, pos: Pos) {
        const R: isize = MAX_REACH as isize;
        let (px, py) = (pos.x(), pos.y() as isize);
        let full = (1u64 << self.size) - 1;
        for (i, &stencil) in self.range.rows().iter().enumerate() {
            if stencil == 0 {
                continue;
            }
            let y = py + i as isize - R;
            if !(0..self.size as isize).contains(&y) {
                continue;
            }
            let y = y as usize;
            let occupied = (self.lines[0][0][y] | self.lines[1][0][y] | self.walls[0][y]) as u64 >> PAD;
            let mask = ((stencil << px) >> R) & full & !occupied;
            self.cand[y] |= mask as u32;
        }
        self.cand[pos.y()] &= !(1u32 << px);
    }

    /// The cell `k` steps from `pos` along `dir`, if on the board.
    ///
    /// Directions: 0 horizontal, 1 vertical, 2 diagonal (down-right) and 3
    /// anti-diagonal (up-right).
    #[inline]
    pub fn step(&self, pos: Pos, dir: usize, k: isize) -> Option<Pos> {
        const DX: [isize; 4] = [1, 0, 1, 1];
        const DY: [isize; 4] = [0, 1, 1, -1];
        let n = self.size as isize;
        let x = pos.x() as isize + k * DX[dir];
        let y = pos.y() as isize + k * DY[dir];
        ((0..n).contains(&x) && (0..n).contains(&y)).then(|| Pos::new(x as usize, y as usize))
    }

    /// The first empty cell where `color` would make five, if any.
    pub fn five_point(&self, color: Color) -> Option<Pos> {
        let count = self.p4_count(color, Pattern4::AFive);
        if count == 0 {
            return None;
        }
        // A single five point was almost always made by one of the last two
        // moves: look along their lines before scanning the board.
        if count == 1 {
            for back in 0..2 {
                let Some(m) = self.recent_move(back) else { continue };
                for dir in 0..4 {
                    for k in (-4..=4).filter(|&k| k != 0) {
                        if let Some(p) = self.step(m, dir, k)
                            && self.is_empty(p)
                            && self.p4(p, color) == Pattern4::AFive
                        {
                            return Some(p);
                        }
                    }
                }
            }
        }
        self.area_cells()
            .find(|&p| self.is_empty(p) && self.p4(p, color) == Pattern4::AFive)
    }

    /// Replies that prevent all immediate wins by `color` under either
    /// Caro rule. The first winning line must be stopped by occupying
    /// its five point or by closing its only open end. Neither a board
    /// edge nor an overline in freestyle Caro can be closed this way.
    pub(crate) fn caro_five_blocks(&self, color: Color) -> [Option<Pos>; 2] {
        debug_assert!(self.rule.is_caro());
        let Some(five) = self.five_point(color) else {
            return [None; 2];
        };
        let dir = self.five_direction(five, color).expect("winning line");
        let mut blocks = [Some(five), None];
        for side in [-1, 1] {
            let end = (1..=5)
                .map_while(|k| self.step(five, dir, side * k))
                .find(|&q| self.stone(q) != Some(color));
            if let Some(q) = end
                && self.is_empty(q)
                && self.p4_if_opponent_at(five, color, q) != Some(Pattern4::AFive)
            {
                blocks[1] = Some(q);
                break;
            }
        }
        if self.p4_count(color, Pattern4::AFive) > 1 {
            // A new opposing stone cannot create another five point.
            for p in self.area_cells() {
                if p == five || !self.is_empty(p) || self.p4(p, color) != Pattern4::AFive {
                    continue;
                }
                for block in &mut blocks {
                    if let Some(q) = *block
                        && p != q
                        && self.p4_if_opponent_at(p, color, q) == Some(Pattern4::AFive)
                    {
                        *block = None;
                    }
                }
                if blocks == [None; 2] {
                    break;
                }
            }
        }
        blocks
    }

    /// The board center, the usual first move.
    pub fn center(&self) -> Pos {
        Pos::new(self.size / 2, self.size / 2)
    }

    /// What undoing the next move (or pass) restores.
    fn undo_record(&self, pos: Pos) -> Undo {
        Undo {
            pos,
            area: self.area,
            journal_len: self.journal.len() as u32,
            value: self.value,
            value_late: self.value_late,
            p4_count: self.p4_count,
            windows: self.windows,
            cand: self.cand,
        }
    }

    /// Place a stone for the side to move on an empty cell.
    pub fn play(&mut self, pos: Pos) {
        debug_assert!(self.is_empty(pos), "illegal move {pos:?}");
        let color = self.side_to_move();
        self.history.push(self.undo_record(pos));
        self.hash ^= zobrist().stone[color.index()][pos.index()] ^ zobrist().side;
        self.place::<true>(pos, color.index() as u8 + 1);
        self.extend_area(pos);
        self.add_candidates(pos);
    }

    /// Take back the last move: copy back the cells it changed and the
    /// totals from before it. The emptied cell's own patterns were left
    /// as they were while it was occupied, which is right again now.
    pub fn undo(&mut self) {
        let undo = self.history.pop().expect("no move to undo");
        let pos = undo.pos;
        let color = self.side_to_move();
        self.hash ^= zobrist().stone[color.index()][pos.index()] ^ zobrist().side;
        while self.journal.len() > undo.journal_len as usize {
            let (i, cell) = self.journal.pop().expect("journal entry");
            self.cells[i as usize] = cell;
        }
        for dir in 0..4 {
            let (line, at) = self.line_of(pos, dir);
            self.lines[color.index()][dir][line] ^= 1u32 << (at + PAD);
        }
        self.stones[slot(pos)] = EMPTY;
        self.value = undo.value;
        self.value_late = undo.value_late;
        self.p4_count = undo.p4_count;
        self.windows = undo.windows;
        self.area = undo.area;
        self.cand = undo.cand;
    }

    /// Put a stone of neither player on an empty cell. In a continuous game
    /// (Piskvork `INFO rule` bit 2) the stones of a completed five, and in
    /// renju a forbidden move, stay on the board but belong to nobody: they
    /// block lines for both sides. Not a move, and never taken back.
    pub fn place_wall(&mut self, pos: Pos) {
        debug_assert!(self.is_empty(pos), "wall on occupied {pos:?}");
        // A wall is permanent, even when it was inserted after a move.
        // Rebuild earlier undo snapshots with the wall in place. Preserve
        // any candidate expansion the caller made between moves.
        let mut replay = Vec::with_capacity(self.ply());
        while let Some(p) = self.last_move() {
            replay.push((p, self.area, self.cand));
            if p == Pos::NONE {
                self.undo_pass();
            } else {
                self.undo();
            }
        }
        self.hash ^= zobrist().wall[pos.index()];
        self.set_stone(pos, WALL);
        self.walls_placed += 1;
        self.cand[pos.y()] &= !(1u32 << pos.x());
        for (p, area, rows) in replay.into_iter().rev() {
            if p == Pos::NONE {
                self.pass();
            } else {
                self.play(p);
            }
            self.area = area;
            self.cand = rows;
            self.cand[pos.y()] &= !(1u32 << pos.x());
        }
    }

    /// Pass the turn without playing, for null-move style probes. Undo with
    /// [`Board::undo_pass`].
    pub fn pass(&mut self) {
        self.history.push(self.undo_record(Pos::NONE));
        self.passes += 1;
        self.hash ^= zobrist().side;
    }

    /// Undo a [`Board::pass`].
    pub fn undo_pass(&mut self) {
        let undo = self.history.pop().expect("no pass to undo");
        debug_assert_eq!(undo.pos, Pos::NONE);
        self.area = undo.area;
        self.cand = undo.cand;
        self.passes -= 1;
        self.hash ^= zobrist().side;
    }

    /// The cell at `pos` along line `line` of `dir`, if on the board.
    fn cell_at(&self, dir: usize, line: usize, pos: isize) -> Option<Pos> {
        let n = self.size as isize;
        let line = line as isize;
        let (x, y) = match dir {
            0 => (pos, line),
            1 => (line, pos),
            2 => (pos + line - (n - 1), pos),
            _ => (pos, line - pos),
        };
        (0..n).contains(&x).then_some(())?;
        (0..n).contains(&y).then_some(())?;
        Some(Pos::new(x as usize, y as usize))
    }

    /// Line index and position along the line of `pos` in direction `dir`.
    #[inline]
    fn line_of(&self, pos: Pos, dir: usize) -> (usize, usize) {
        let (x, y) = (pos.x(), pos.y());
        match dir {
            0 => (y, x),
            1 => (x, y),
            2 => (x + self.size - 1 - y, y),
            _ => (x + y, x),
        }
    }

    /// Line-table entries of an empty `pos` along `dir`, per color.
    #[inline]
    fn entries(&self, pos: Pos, dir: usize, tables: &Tables) -> [u8; 2] {
        let (line, at) = self.line_of(pos, dir);
        let black = self.lines[0][dir][line] >> at;
        let white = self.lines[1][dir][line] >> at;
        let edge = self.edges[dir][line] >> at;
        let block = edge | (self.walls[dir][line] >> at);
        match self.large {
            None => [
                tables.line(black >> 1, (white | block) >> 1) as u8,
                tables.line(white >> 1, (black | block) >> 1) as u8,
            ],
            Some([b, w]) => [
                b.entry(black | edge, white | block),
                w.entry(white | edge, black | block),
            ],
        }
    }

    /// Recompute the patterns and flags of an empty `pos` from the masks.
    #[inline]
    fn compute_patterns(&self, pos: Pos, tables: &Tables) -> ([[Pattern; 4]; 2], [u8; 2]) {
        let entries = [0, 1, 2, 3].map(|dir| self.entries(pos, dir, tables));
        let mut flags = [0u8; 2];
        let patterns = [0, 1].map(|c| {
            entries
                .map(|e| e[c])
                .iter()
                .enumerate()
                .fold([Pattern::Dead; 4], |mut out, (dir, &entry)| {
                    out[dir] = PATTERN_OF[(entry & 0x0f) as usize];
                    flags[c] |= ((entry & LINE_FORBIDDEN != 0) as u8) << dir;
                    out
                })
        });
        (patterns, flags)
    }

    /// Combination of color `c`'s pattern code and line flags at a cell.
    #[inline]
    fn combine(&self, c: usize, code: PatternCode, flags: u8, tables: &Tables) -> Pattern4 {
        let p4 = tables.pattern4(code);
        if !self.renju || c != 0 || p4 == Pattern4::AFive {
            p4
        } else if flags != 0 {
            Pattern4::Forbidden
        } else {
            tables.pattern4_renju(code)
        }
    }

    /// Early and late value of an empty cell for color index `c`, with
    /// code `code` and combination `p4` there: under renju, a cell where
    /// Black may not play can take [`eval::CellValues::forbidden_value`].
    #[inline]
    fn cell_value(&self, c: usize, code: PatternCode, p4: Pattern4, values: &eval::CellValues) -> (i32, i32) {
        match values.forbidden_value() {
            Some(v) if self.renju && c == Color::Black.index() && p4 == Pattern4::Forbidden => (v, v),
            _ => (values.value(code), values.value_late(code)),
        }
    }

    /// Remove an empty cell's contribution to the running totals.
    #[inline]
    fn detach(&mut self, pos: Pos, values: &eval::CellValues) {
        let cell = self.cells[slot(pos)];
        if self.stones[slot(pos)] == EMPTY {
            for c in 0..2 {
                let (early, late) = self.cell_value(c, cell.pcode[c], cell.p4[c], values);
                self.value[c] -= early;
                self.value_late[c] -= late;
                self.p4_count[c][cell.p4[c] as usize] -= 1;
            }
        }
    }

    /// Add an empty cell's contribution to the running totals.
    #[inline]
    fn attach(&mut self, pos: Pos, values: &eval::CellValues) {
        let cell = self.cells[slot(pos)];
        if self.stones[slot(pos)] == EMPTY {
            for c in 0..2 {
                let (early, late) = self.cell_value(c, cell.pcode[c], cell.p4[c], values);
                self.value[c] += early;
                self.value_late[c] += late;
                self.p4_count[c][cell.p4[c] as usize] += 1;
            }
        }
    }

    /// Recompute the cached patterns of `pos` (no totals).
    #[inline]
    fn refresh_cell(&mut self, pos: Pos, tables: &Tables) {
        let (patterns, flags) = self.compute_patterns(pos, tables);
        let pcode = patterns.map(|p| tables.pcode(p));
        let p4 = [0, 1].map(|c| self.combine(c, pcode[c], flags[c], tables));
        let cell = &mut self.cells[slot(pos)];
        cell.pattern = patterns.map(Patterns::new);
        cell.flags = flags;
        cell.pcode = pcode;
        cell.p4 = p4;
    }

    /// Recompute the running totals from scratch.
    fn recount(&mut self) {
        let values = self.values;
        self.value = [0; 2];
        self.value_late = [0; 2];
        self.p4_count = [[0; Pattern4::COUNT]; 2];
        for y in 0..self.size {
            for x in 0..self.size {
                self.attach(Pos::new(x, y), values);
            }
        }
    }

    /// Put a stone (code 1 to 3) on an empty cell, or empty an occupied one
    /// (code 0), and update every cell whose patterns depend on it.
    fn set_stone(&mut self, pos: Pos, stone: u8) {
        self.place::<false>(pos, stone);
    }

    /// Add `sign` times the windows through `pos` to the open-window counts:
    /// called with -1 before a stone changes and +1 after.
    #[inline]
    fn count_windows(&mut self, pos: Pos, sign: i16) {
        for dir in 0..4 {
            let (line, at) = self.line_of(pos, dir);
            let edge = self.edges[dir][line];
            let black = self.lines[0][dir][line];
            let white = self.lines[1][dir][line];
            let wall = self.walls[dir][line];
            for start in at + PAD - 4..=at + PAD {
                let mask = 0x1f << start;
                if edge & mask != 0 {
                    continue;
                }
                let (b, w, x) = ((black & mask).count_ones(), (white & mask).count_ones(), wall & mask);
                if w == 0 && x == 0 {
                    self.windows[0][b as usize] += sign;
                }
                if b == 0 && x == 0 {
                    self.windows[1][w as usize] += sign;
                }
            }
        }
    }

    /// Five-cell windows still open to `color`, by how many of its stones
    /// they hold (0 to 5). Kept up to date only while the evaluation weighs
    /// windows (see [`eval::CellValues::has_window`]); otherwise use
    /// [`Board::count_open_windows`].
    #[inline]
    pub fn open_windows(&self, color: Color) -> &[i16; 6] {
        &self.windows[color.index()]
    }

    /// Open windows of both colors counted from scratch, by color index.
    pub fn count_open_windows(&self) -> [[i16; 6]; 2] {
        let mut out = [[0i16; 6]; 2];
        for dir in 0..4 {
            for line in 0..LINES {
                let edge = self.edges[dir][line];
                let black = self.lines[0][dir][line];
                let white = self.lines[1][dir][line];
                let wall = self.walls[dir][line];
                for start in 0..=32 - 5 {
                    let mask = 0x1f << start;
                    if edge & mask != 0 || wall & mask != 0 {
                        continue;
                    }
                    let (b, w) = ((black & mask).count_ones(), (white & mask).count_ones());
                    if w == 0 {
                        out[0][b as usize] += 1;
                    }
                    if b == 0 {
                        out[1][w as usize] += 1;
                    }
                }
            }
        }
        out
    }

    /// [`Board::set_stone`], saving every changed cell to the journal first
    /// when `JOURNAL`.
    #[inline]
    fn place<const JOURNAL: bool>(&mut self, pos: Pos, stone: u8) {
        let tables = Tables::get();
        let values = self.values;
        let old = self.stones[slot(pos)];
        debug_assert!((old == EMPTY) != (stone == EMPTY), "{pos:?}: {old} -> {stone}");
        if old == EMPTY {
            self.detach(pos, values);
        }
        let windows = values.has_window();
        if windows {
            self.count_windows(pos, -1);
        }
        for dir in 0..4 {
            let (line, at) = self.line_of(pos, dir);
            let bit = 1u32 << (at + PAD);
            match old | stone {
                BLACK => self.lines[0][dir][line] ^= bit,
                WALL => self.walls[dir][line] ^= bit,
                _ => self.lines[1][dir][line] ^= bit,
            }
        }
        self.stones[slot(pos)] = stone;
        if windows {
            self.count_windows(pos, 1);
        }
        // An occupied cell's patterns are never read and go stale; bring them
        // up to date when it is emptied again.
        if stone == EMPTY {
            self.refresh_cell(pos, tables);
            self.attach(pos, values);
        }

        // Only the patterns along the line through `pos` change.
        // Skip microcoded PEXT on older AMD CPUs with SSE4a but no VAES.
        #[cfg(all(target_arch = "x86_64", feature = "bmi2"))]
        if std::is_x86_feature_detected!("bmi2")
            && (!std::is_x86_feature_detected!("sse4a") || std::is_x86_feature_detected!("vaes"))
        {
            // SAFETY: the current CPU reports BMI2 support above.
            return unsafe { self.update_extracted::<JOURNAL>(pos, tables, values) };
        }
        match self.large {
            None => self.update_lines::<JOURNAL>(pos, tables, values, None, |a, b, k| {
                crate::pattern::table_index(a >> k, b >> k)
            }),
            Some(lines) => self.update_large_lines::<JOURNAL>(pos, tables, values, lines),
        }
    }

    // Keep the two table formats separate throughout the loop. Each pair
    // of full-length planes is constant for all neighbours on that line.
    #[cfg(all(target_arch = "x86_64", feature = "bmi2"))]
    #[target_feature(enable = "bmi2")]
    fn update_extracted<const JOURNAL: bool>(&mut self, pos: Pos, tables: &Tables, values: &eval::CellValues) {
        match self.large {
            None => self.update_lines::<JOURNAL>(pos, tables, values, None, |a, b, k| extract_index::<false>(a, b, k)),
            Some(lines) => self.update_lines::<JOURNAL>(pos, tables, values, Some(lines), |a, b, k| {
                extract_index::<true>(a, b, k)
            }),
        }
    }

    // Keep the 11-cell loop separate from the freestyle path in play().
    #[inline(never)]
    fn update_large_lines<const JOURNAL: bool>(
        &mut self,
        pos: Pos,
        tables: &Tables,
        values: &eval::CellValues,
        lines: [&'static LineTable; 2],
    ) {
        self.update_lines::<JOURNAL>(pos, tables, values, Some(lines), |a, b, k| {
            crate::pattern::large_index(a >> k, b >> k)
        });
    }

    /// Update the empty cells within reach of `pos` along its four lines.
    /// Each caller supplies a fixed table format and index calculation.
    #[inline(always)]
    fn update_lines<const JOURNAL: bool>(
        &mut self,
        pos: Pos,
        tables: &Tables,
        values: &eval::CellValues,
        large: Option<[&'static LineTable; 2]>,
        index: impl Fn(u32, u32, usize) -> usize,
    ) {
        for (dir, delta) in DELTA.into_iter().enumerate() {
            let (line, at) = self.line_of(pos, dir);
            let black = self.lines[0][dir][line];
            let white = self.lines[1][dir][line];
            let edge = self.edges[dir][line];
            let block = edge | self.walls[dir][line];
            // Bit PAD is pos. Walk only empty neighbours on this line,
            // excluding pos even when a stone is being removed.
            let reach = if large.is_some() { 5 } else { 4 };
            let window = ((1u32 << (2 * reach + 1)) - 1) << (PAD - reach);
            let mask = window & !(1 << PAD);
            let mut empty = mask & !((black | white | block) >> at);
            while empty != 0 {
                let bit = empty.trailing_zeros() as usize;
                empty &= empty - 1;
                let offset = bit as isize - PAD as isize;
                let next = Pos((pos.index() as isize + offset * delta) as u16);
                if let Some([b, w]) = large {
                    // Each step along DELTA advances the coordinate on this
                    // line by one. Edges count in both planes, walls only
                    // in the blocked plane, just as in entries().
                    let shift = at + bit - PAD;
                    let new = [
                        b.entry_at(index(black | edge, white | block, shift)),
                        w.entry_at(index(white | edge, black | block, shift)),
                    ];
                    self.update_direction::<JOURNAL>(next, dir, tables, values, new);
                } else {
                    // An on-board neighbour is at least PAD bits from
                    // the start. Its freestyle window has radius four.
                    let shift = at + bit - reach;
                    let new = [
                        tables.line_at(index(black, white | block, shift)),
                        tables.line_at(index(white, black | block, shift)),
                    ];
                    self.update_direction_small::<JOURNAL>(next, dir, tables, values, new);
                }
            }
        }
    }

    /// [`Board::update_direction`] for the freestyle table, which has no
    /// flags and no forbidden moves.
    // Keep this leaf inside the hot loop, even when the compiler unrolls
    // the four directions after splitting off the 11-cell update.
    #[inline(always)]
    fn update_direction_small<const JOURNAL: bool>(
        &mut self,
        pos: Pos,
        dir: usize,
        tables: &Tables,
        values: &eval::CellValues,
        new: [Pattern; 2],
    ) {
        let i = slot(pos);
        let old = self.cells[i];
        if old.pattern[0].nibble(dir) == new[0] as u8 && old.pattern[1].nibble(dir) == new[1] as u8 {
            return;
        }
        if JOURNAL {
            self.journal.push((i as u16, old));
        }
        for (c, &pattern) in new.iter().enumerate() {
            let cell = &mut self.cells[i];
            if cell.pattern[c].nibble(dir) == pattern as u8 {
                continue;
            }
            cell.pattern[c].set(dir, pattern);
            let (old_code, old_p4) = (cell.pcode[c], cell.p4[c]);
            let code = tables.packed_code(cell.pattern[c]);
            let p4 = tables.pattern4(code);
            cell.pcode[c] = code;
            cell.p4[c] = p4;
            self.value[c] += values.value(code) - values.value(old_code);
            self.value_late[c] += values.value_late(code) - values.value_late(old_code);
            self.p4_count[c][old_p4 as usize] -= 1;
            self.p4_count[c][p4 as usize] += 1;
        }
    }

    /// Recompute the patterns of an empty `pos` along `dir`, and for each
    /// color whose pattern changed, its code, combination and the running
    /// totals. Often a distant stone changes nothing, and then nothing else
    /// is looked up.
    #[inline]
    fn update_direction<const JOURNAL: bool>(
        &mut self,
        pos: Pos,
        dir: usize,
        tables: &Tables,
        values: &eval::CellValues,
        new: [u8; 2],
    ) {
        if JOURNAL {
            let old = &self.cells[slot(pos)];
            let same = |c: usize| {
                old.pattern[c].nibble(dir) == new[c] & 0x0f
                    && old.flags[c] & (1 << dir) == ((new[c] & LINE_FORBIDDEN != 0) as u8) << dir
            };
            if same(0) && same(1) {
                return;
            }
            self.journal.push((slot(pos) as u16, *old));
        }
        for (c, &entry) in new.iter().enumerate() {
            let nibble = entry & 0x0f;
            let flag = ((entry & LINE_FORBIDDEN != 0) as u8) << dir;
            let cell = &mut self.cells[slot(pos)];
            if cell.pattern[c].nibble(dir) == nibble && cell.flags[c] & (1 << dir) == flag {
                continue;
            }
            cell.pattern[c].set_nibble(dir, nibble);
            cell.flags[c] = (cell.flags[c] & !(1 << dir)) | flag;
            let (old_code, old_p4, flags) = (cell.pcode[c], cell.p4[c], cell.flags[c]);
            let code = tables.packed_code(cell.pattern[c]);
            let p4 = self.combine(c, code, flags, tables);
            let cell = &mut self.cells[slot(pos)];
            cell.pcode[c] = code;
            cell.p4[c] = p4;
            let (early, late) = self.cell_value(c, code, p4, values);
            let (old_early, old_late) = self.cell_value(c, old_code, old_p4, values);
            self.value[c] += early - old_early;
            self.value_late[c] += late - old_late;
            self.p4_count[c][old_p4 as usize] -= 1;
            self.p4_count[c][p4 as usize] += 1;
        }
    }

    /// Coverage added by the initial sequence of stones near the edge.
    /// Include occupied cells here so playing a stone inside this region
    /// does not by itself change the search geometry.
    fn border_expansion(&self) -> Option<BorderExpansion> {
        let edge = self.size - 1;
        let mut area = Area::empty();
        let mut rows = [0; MAX_SIZE];
        for pos in self.moves() {
            if pos == Pos::NONE {
                break;
            }
            let (x, y) = (pos.x(), pos.y());
            let d = x.min(y).min(edge - x).min(edge - y);
            let r = match d {
                0 => 4,
                1 | 2 => 3,
                _ => break,
            };
            let (lo, hi) = (x.saturating_sub(r), (x + r).min(edge));
            let (top, bottom) = (y.saturating_sub(r), (y + r).min(edge));
            let row_mask = ((1u32 << (hi - lo + 1)) - 1) << lo;
            for row in &mut rows[top..=bottom] {
                *row |= row_mask;
            }
            area.x0 = area.x0.min(lo as u8);
            area.x1 = area.x1.max(hi as u8);
            area.y0 = area.y0.min(top as u8);
            area.y1 = area.y1.max(bottom as u8);
        }
        (area.y0 <= area.y1).then_some(BorderExpansion { rows, area })
    }

    /// Ordinary candidates follow from the stones and the range, but extra
    /// candidates from a border opening depend on the order of play.
    pub(crate) fn search_expansion(&self, automatic: bool) -> Option<BorderExpansion> {
        let expansion = self.border_expansion()?;
        if automatic {
            return Some(expansion);
        }
        // The caller might already have expanded this board. Subtract
        // ordinary candidates using the same stencil as add_candidates.
        // The padding allows radius MAX_REACH around even a corner.
        let mut ordinary = [0u64; MAX_SIZE + CAND_ROWS - 1];
        for p in self.moves().filter(|&p| p != Pos::NONE) {
            for (row, stencil) in ordinary[p.y()..].iter_mut().zip(self.range.rows()) {
                *row |= stencil << p.x();
            }
        }
        let rows = std::array::from_fn(|y| self.cand[y] & !((ordinary[y + MAX_REACH as usize] >> MAX_REACH) as u32));
        (rows != [0; MAX_SIZE]).then_some(BorderExpansion { rows, area: self.area })
    }

    /// As Rapfi before each search (`Opening::expandCandidate`): around the
    /// first stones of the game while they stand on the border (radius 4)
    /// or within two cells of it (radius 3), every empty cell becomes a
    /// candidate, so an opening played along an edge keeps central replies.
    /// Undoing the current move or pass also undoes its expansion.
    pub fn expand_border_candidates(&mut self) {
        let Some(BorderExpansion { rows, area }) = self.border_expansion() else {
            return;
        };
        for (y, row) in rows.into_iter().enumerate().take(self.size) {
            let occupied = (self.lines[0][0][y] | self.lines[1][0][y] | self.walls[0][y]) >> PAD;
            self.cand[y] |= row & !occupied;
        }
        self.area.x0 = self.area.x0.min(area.x0);
        self.area.y0 = self.area.y0.min(area.y0);
        self.area.x1 = self.area.x1.max(area.x1);
        self.area.y1 = self.area.y1.max(area.y1);
    }

    fn extend_area(&mut self, pos: Pos) {
        let r = self.range.radius();
        let max = self.size - 1;
        let (x, y) = (pos.x(), pos.y());
        let a = &mut self.area;
        a.x0 = a.x0.min(x.saturating_sub(r) as u8);
        a.y0 = a.y0.min(y.saturating_sub(r) as u8);
        a.x1 = a.x1.max((x + r).min(max) as u8);
        a.y1 = a.y1.max((y + r).min(max) as u8);
    }
}

impl std::fmt::Display for Board {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let last = self.last_move();
        write!(f, "  ")?;
        for x in 0..self.size {
            write!(f, " {}", (b'a' + x as u8) as char)?;
        }
        writeln!(f)?;
        for y in 0..self.size {
            write!(f, "{:2}", y + 1)?;
            for x in 0..self.size {
                let p = Pos::new(x, y);
                let mark = match self.stones[slot(p)] {
                    BLACK => 'X',
                    EMPTY => '.',
                    WALL => '#',
                    _ => 'O',
                };
                let sep = if Some(p) == last { '[' } else { ' ' };
                write!(f, "{sep}{mark}")?;
            }
            writeln!(f)?;
        }
        Ok(())
    }
}

/// Extract both planes with one shift and one parallel bit extract.
/// The short table keeps the center, while the wide one skips bit 5
/// in each half. The leftmost board cell uses shift 0 (wide) or 1
/// (short), and even on a 20x20 board the window ends before bit 32.
#[cfg(all(target_arch = "x86_64", feature = "bmi2"))]
#[inline]
#[target_feature(enable = "bmi2")]
fn extract_index<const WIDE: bool>(own: u32, blocked: u32, shift: usize) -> usize {
    use std::arch::x86_64::_pext_u64;
    let pair = u64::from(own) | (u64::from(blocked) << 32);
    // Make the index bounds explicit for the array accesses.
    if WIDE {
        _pext_u64(pair >> shift, 0x0000_07df_0000_07df) as usize & 0x0f_ffff
    } else {
        _pext_u64(pair >> shift, 0x0000_01ff_0000_01ff) as usize & 0x03_ffff
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #[cfg(all(target_arch = "x86_64", feature = "bmi2"))]
    #[test]
    fn extracted_indices_match_portable_windows() {
        if !std::is_x86_feature_detected!("bmi2") {
            return;
        }
        // Single and complementary bits cover both words, including the
        // center and all the bits outside each possible window.
        for at in 0..MAX_SIZE {
            for bit in 0..64 {
                for bits in [1_u64 << bit, !(1_u64 << bit)] {
                    let own = bits as u32;
                    let blocked = (bits >> 32) as u32;
                    // SAFETY: the test checked BMI2 support before the loop.
                    let (small, large) = unsafe {
                        (
                            extract_index::<false>(own, blocked, at + 1),
                            extract_index::<true>(own, blocked, at),
                        )
                    };
                    assert_eq!(small, crate::pattern::table_index(own >> (at + 1), blocked >> (at + 1)));
                    assert_eq!(large, crate::pattern::large_index(own >> at, blocked >> at));
                }
            }
        }
    }

    #[test]
    fn undo_restores_all_candidates_after_a_border_expansion() {
        let corner = Pos::new(0, 0);
        let extra = Pos::new(4, 0);
        let wall = Pos::new(1, 2);
        for rule in Rule::ALL {
            let mut board = Board::with_candidates(15, rule, CandidateRange::Square2);
            board.play(corner);
            let original = board.clone();
            board.play(Pos::new(8, 8));
            board.expand_border_candidates();
            board.expand_border_candidates();
            assert!(board.is_candidate(extra));
            board.undo();
            assert!(!board.is_candidate(extra));
            assert_eq!(board.cand, original.cand);
            assert_eq!(board.area(), original.area());

            board.pass();
            board.expand_border_candidates();
            board.place_wall(wall);
            board.undo_pass();
            let mut expected = original;
            expected.place_wall(wall);
            assert_eq!(board.area(), expected.area());
            assert_eq!(board.cand, expected.cand);
            assert_eq!(board.hash(), expected.hash());
        }
    }

    #[test]
    fn border_openings_widen_the_candidates() {
        let mut board = Board::with_rule(15, Rule::Freestyle);
        board.play(Pos::new(0, 7));
        board.play(Pos::new(1, 8));
        board.play(Pos::new(9, 9));
        assert!(!board.is_candidate(Pos::new(4, 7)));
        board.expand_border_candidates();
        // Radius 4 around the edge stone, 3 around the next one; the central
        // third stone ends the opening.
        assert!(board.is_candidate(Pos::new(4, 7)) && board.is_candidate(Pos::new(4, 11)));
        assert!(board.is_candidate(Pos::new(4, 5)) && !board.is_candidate(Pos::new(5, 7)));
        assert!(!board.is_candidate(Pos::new(0, 7)), "stones stay out");
        // A move and its undo keep the wider set.
        board.play(Pos::new(4, 7));
        board.undo();
        assert!(board.is_candidate(Pos::new(4, 7)) && board.is_candidate(Pos::new(4, 11)));
    }

    /// Open windows counted from scratch.
    fn recount_windows(board: &Board) -> [[i16; 6]; 2] {
        let n = board.size() as isize;
        let mut out = [[0i16; 6]; 2];
        let stone = |x: isize, y: isize| board.stone(Pos::new(x as usize, y as usize));
        for (dx, dy) in [(1, 0), (0, 1), (1, 1), (1, -1)] {
            for y in 0..n {
                for x in 0..n {
                    let (ex, ey) = (x + 4 * dx, y + 4 * dy);
                    if !(0..n).contains(&ex) || !(0..n).contains(&ey) {
                        continue;
                    }
                    let mut count = [0usize; 2];
                    for i in 0..5 {
                        if let Some(c) = stone(x + i * dx, y + i * dy) {
                            count[c.index()] += 1;
                        }
                    }
                    if count[1] == 0 {
                        out[0][count[0]] += 1;
                    }
                    if count[0] == 0 {
                        out[1][count[1]] += 1;
                    }
                }
            }
        }
        out
    }

    #[test]
    fn open_windows_follow_moves_and_undos() {
        let mut board = Board::new(15);
        assert_eq!(board.count_open_windows(), recount_windows(&board));
        let moves = [
            (7, 7),
            (8, 8),
            (7, 8),
            (0, 0),
            (14, 14),
            (6, 6),
            (7, 9),
            (0, 14),
            (7, 10),
            (3, 11),
        ];
        for &(x, y) in &moves {
            board.play(Pos::new(x, y));
            assert_eq!(board.count_open_windows(), recount_windows(&board));
        }
        for _ in 0..4 {
            board.undo();
            assert_eq!(board.count_open_windows(), recount_windows(&board));
        }
    }
    use super::*;

    /// Tiny deterministic generator for tests.
    pub(crate) struct Rng(u64);
    impl Rng {
        pub(crate) fn new(seed: u64) -> Rng {
            Rng(seed)
        }
        pub(crate) fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    #[test]
    fn renju_projection_matches_play() {
        let black = Color::Black;
        for range in CandidateRange::ALL {
            for walls in [false, true] {
                let mut b = Board::with_candidates(11, Rule::Renju, range);
                if walls {
                    b.place_wall(Pos::new(0, 8));
                    b.place_wall(Pos::new(5, 3));
                }
                for (x, y) in [(1, 4), (7, 8), (2, 4), (6, 2), (3, 4), (5, 5), (2, 2), (8, 8), (4, 6)] {
                    b.play(Pos::new(x, y));
                }
                assert_eq!(b.side_to_move(), Color::White);
                let empty: Vec<_> = (0..b.size())
                    .flat_map(|y| (0..b.size()).map(move |x| Pos::new(x, y)))
                    .filter(|&p| b.is_empty(p))
                    .collect();
                for &q in &empty {
                    let points = empty.iter().copied().filter(|&f| f != q);
                    let projected: Vec<_> = points
                        .clone()
                        .map(|f| {
                            assert_eq!(b.p4_if_opponent_at(f, black, q), None);
                            b.projected_p4(f, black, q)
                        })
                        .collect();
                    b.play(q);
                    for (f, p4) in points.zip(projected) {
                        assert_eq!(p4, b.p4(f, black), "f {f:?}, q {q:?}");
                    }
                    b.undo();
                }
            }
        }
    }

    #[test]
    fn p4_if_opponent_at_matches_playing_the_stone() {
        let mut rng = Rng::new(0x5eed_f00d);
        let mut checked = [0usize; 3];
        for (r, rule) in [Rule::Freestyle, Rule::Standard, Rule::Renju].into_iter().enumerate() {
            for _ in 0..30 {
                let mut board = Board::with_rule(15, rule);
                board.play(board.center());
                for _ in 0..(10 + rng.below(30)) {
                    let empty: Vec<Pos> = board.candidates().collect();
                    if empty.is_empty() || board.p4_count(board.side_to_move(), Pattern4::AFive) > 0 {
                        break;
                    }
                    let pos = empty[rng.below(empty.len())];
                    if board.side_to_move() == Color::Black && board.is_forbidden(pos) {
                        continue;
                    }
                    board.play(pos);
                    if board.p4_count(board.side_to_move().opponent(), Pattern4::AFive) > 0 {
                        break;
                    }
                }
                for them in [Color::Black, Color::White] {
                    // The stone on `q` is the opponent's of `them`.
                    let passed = board.side_to_move() == them;
                    if passed {
                        board.pass();
                    }
                    let cells: Vec<Pos> = board.candidates().collect();
                    for &q in &cells {
                        let before: Vec<Pattern4> = cells.iter().map(|&f| board.p4(f, them)).collect();
                        board.play(q);
                        let after: Vec<Pattern4> = cells.iter().map(|&f| board.p4(f, them)).collect();
                        board.undo();
                        for (k, &f) in cells.iter().enumerate() {
                            if f == q {
                                continue;
                            }
                            match board.p4_if_opponent_at(f, them, q) {
                                Some(p4) => {
                                    checked[r] += 1;
                                    assert_eq!(p4, after[k], "{rule:?} f {f:?} q {q:?}\n{board}");
                                    // Only taking away: no new threat appears.
                                    assert!(after[k] <= before[k], "{rule:?} f {f:?} q {q:?}\n{board}");
                                }
                                None => assert!(rule == Rule::Renju && them == Color::Black),
                            }
                        }
                    }
                    if passed {
                        board.undo_pass();
                    }
                }
            }
        }
        assert!(
            checked.iter().all(|&n| n > 100_000),
            "too few cells checked: {checked:?}"
        );
    }

    /// Rebuild a board from scratch by replaying its moves.
    fn replay(board: &Board) -> Board {
        let mut fresh = Board::with_rule(board.size(), board.rule());
        for pos in board.moves().collect::<Vec<_>>() {
            fresh.play(pos);
        }
        fresh
    }

    fn assert_consistent(board: &Board) {
        let mut fresh = Board::with_rule(board.size(), board.rule());
        // Place stones directly, then recompute everything from the masks.
        for (i, pos) in board.moves().enumerate() {
            let color = if i % 2 == 0 { Color::Black } else { Color::White };
            fresh.lines_set(pos, color);
        }
        fresh.walls = board.walls;
        for y in 0..board.size {
            for x in 0..board.size {
                let p = Pos::new(x, y);
                if board.is_empty(p) {
                    let t = Tables::get();
                    let (patterns, flags) = fresh.compute_patterns(p, t);
                    assert_eq!(patterns.map(Patterns::new), board.cells[slot(p)].pattern, "{p:?}");
                    assert_eq!(flags, board.cells[slot(p)].flags, "{p:?}");
                }
            }
        }
        for y in 0..board.size {
            for x in 0..board.size {
                let p = Pos::new(x, y);
                let near = board.moves().any(|m| {
                    let (dx, dy) = (p.x() as i8 - m.x() as i8, p.y() as i8 - m.y() as i8);
                    board.range.contains(dx, dy)
                });
                assert_eq!(board.is_candidate(p), board.is_empty(p) && near, "candidate {p:?}");
            }
        }
        let mut recount = board.clone();
        recount.recount();
        assert_eq!(recount.value, board.value);
        assert_eq!(recount.value_late, board.value_late);
        assert_eq!(recount.p4_count, board.p4_count);
        if board.walls_placed == 0 {
            assert_eq!(replay(board).hash, board.hash);
        }
    }

    impl Board {
        fn lines_set(&mut self, pos: Pos, color: Color) {
            for dir in 0..4 {
                let (line, at) = self.line_of(pos, dir);
                self.lines[color.index()][dir][line] |= 1 << (at + PAD);
            }
            self.stones[slot(pos)] = color.index() as u8 + 1;
        }
    }

    #[test]
    fn forbidden_cells_keep_their_own_value_through_play_and_undo() {
        let mut weights = eval::Weights::built_in(Rule::Renju);
        weights.forbidden_value = Some(-30);
        let values: &'static eval::CellValues = Box::leak(Box::new(eval::CellValues::new(&weights)));
        let mut rng = Rng(7);
        let mut seen = 0;
        for _ in 0..20 {
            let mut board = Board::with_rule(15, Rule::Renju);
            board.values = values;
            board.recount();
            for _ in 0..120 {
                let empties: Vec<Pos> = (0..225)
                    .map(|i| Pos::new(i % 15, i / 15))
                    .filter(|&p| board.is_empty(p))
                    .collect();
                board.play(empties[rng.below(empties.len())]);
                seen += board.p4_count[0][Pattern4::Forbidden as usize];
                if rng.below(4) == 0 {
                    board.undo();
                }
            }
            assert_consistent(&board);
        }
        // The games did make cells where Black may not play.
        assert!(seen > 0);
    }

    #[test]
    fn cloned_boards_keep_stones_separate_through_undo() {
        let wall = Pos::new(4, 3);
        let a = Pos::new(3, 3);
        let b = Pos::new(3, 4);
        for rule in Rule::ALL {
            let mut board = Board::with_rule(9, rule);
            board.place_wall(wall);
            board.play(a);
            let mut child = board.clone();
            child.play(b);
            assert!(board.is_empty(b));
            board.undo();
            assert!(board.is_empty(a));
            assert_eq!(child.stone(a), Some(Color::Black));
            assert_eq!(child.stone(b), Some(Color::White));
            child.undo();
            assert!(child.is_empty(b));
            assert!(child.is_wall(wall) && board.is_wall(wall));
            assert_consistent(&board);
            assert_consistent(&child);
        }
    }

    #[test]
    fn stone_of_names_each_players_moves() {
        let mut board = Board::new(15);
        let (a, b, c) = (Pos::new(7, 7), Pos::new(8, 8), Pos::new(6, 6));
        assert_eq!(board.stone_of(Color::Black, 0), None);
        board.play(a);
        // White to move: Black's last stone is the last move.
        assert_eq!(board.stone_of(Color::Black, 0), Some(a));
        assert_eq!(board.stone_of(Color::White, 0), None);
        board.play(b);
        board.play(c);
        // White to move again: Black's last is c, the one before a.
        assert_eq!(board.stone_of(Color::Black, 0), Some(c));
        assert_eq!(board.stone_of(Color::Black, 1), Some(a));
        assert_eq!(board.stone_of(Color::White, 0), Some(b));
        assert_eq!(board.stone_of(Color::White, 1), None);
        // A pass is no stone.
        board.pass();
        assert_eq!(board.stone_of(Color::White, 0), None);
        assert_eq!(board.stone_of(Color::White, 1), Some(b));
        assert_eq!(board.stone_of(Color::Black, 0), Some(c));
        // The side to move's own last entry a pass: White passed, Black
        // played, White to move again.
        board.play(Pos::new(9, 9));
        assert_eq!(board.stone_of(Color::White, 0), None);
        assert_eq!(board.stone_of(Color::White, 1), Some(b));
        assert_eq!(board.stone_of(Color::Black, 0), Some(Pos::new(9, 9)));
        board.undo();
        board.undo_pass();
        board.undo();
        assert_eq!(board.stone_of(Color::Black, 0), Some(a));
        assert_eq!(board.stone_of(Color::White, 0), Some(b));
    }

    #[test]
    fn random_play_and_undo_stay_consistent() {
        let mut rng = Rng::new(0x1234_5678);
        for (size, rule) in [
            (15, Rule::Freestyle),
            (20, Rule::Freestyle),
            (7, Rule::Freestyle),
            (15, Rule::Standard),
            (15, Rule::Renju),
            (20, Rule::Renju),
            (15, Rule::Caro),
            (9, Rule::FreestyleCaro),
        ] {
            let mut board = Board::with_rule(size, rule);
            let empty_hash = board.hash();
            for _ in 0..3 {
                let n = size * size * 2 / 3;
                for _ in 0..n {
                    let empties: Vec<Pos> = (0..size * size)
                        .map(|i| Pos::new(i % size, i / size))
                        .filter(|&p| board.is_empty(p))
                        .collect();
                    board.play(empties[rng.below(empties.len())]);
                }
                assert_consistent(&board);
                for _ in 0..n / 2 {
                    board.undo();
                }
                assert_consistent(&board);
                while board.ply() > 0 {
                    board.undo();
                }
                assert_eq!(board.hash(), empty_hash);
                assert_eq!(board.area(), Area::empty());
            }
        }
    }

    /// A board where Black and White have played these stones, in order,
    /// with filler moves along the bottom and right edges when one side has
    /// more.
    pub(crate) fn position(rule: Rule, black: &[(usize, usize)], white: &[(usize, usize)]) -> Board {
        let mut board = Board::with_rule(15, rule);
        // Far from the rows the tests use, and never four in a line.
        let mut fill = [14, 12]
            .into_iter()
            .flat_map(|y| (0..5).map(move |i| (3 * i, y)))
            .chain((0..4).map(|i| (14, 3 * i)));
        let n = black.len().max(white.len() + 1);
        for i in 0..n {
            let b = black.get(i).copied().unwrap_or_else(|| fill.next().unwrap());
            board.play(Pos::new(b.0, b.1));
            if i + 1 < n || white.len() >= n {
                let w = white.get(i).copied().unwrap_or_else(|| fill.next().unwrap());
                board.play(Pos::new(w.0, w.1));
            }
        }
        board
    }

    #[test]
    fn renju_overlines_and_double_fours_are_forbidden() {
        let overline = position(Rule::Renju, &[(3, 7), (4, 7), (5, 7), (7, 7), (8, 7)], &[]);
        let mut board = overline.clone();
        assert_eq!(board.p4(Pos::new(6, 7), Color::Black), Pattern4::Forbidden);
        assert!(board.is_forbidden(Pos::new(6, 7)));
        // White's overline wins.
        let white = position(Rule::Renju, &[(0, 7)], &[(3, 7), (4, 7), (5, 7), (7, 7), (8, 7)]);
        assert_eq!(white.p4(Pos::new(6, 7), Color::White), Pattern4::AFive);
        // Standard: the overline is no win, but not forbidden either.
        let mut standard = position(Rule::Standard, &[(3, 7), (4, 7), (5, 7), (7, 7), (8, 7)], &[]);
        assert!(standard.p4(Pos::new(6, 7), Color::Black) < Pattern4::EBlock4);
        assert!(!standard.is_forbidden(Pos::new(6, 7)));

        let mut double_four = position(Rule::Renju, &[(5, 7), (6, 7), (7, 7), (8, 4), (8, 5), (8, 6)], &[]);
        assert!(double_four.is_forbidden(Pos::new(8, 7)));
        // Two fours on one line.
        let mut in_line = position(Rule::Renju, &[(4, 7), (5, 7), (6, 7), (10, 7), (11, 7), (12, 7)], &[]);
        assert!(in_line.is_forbidden(Pos::new(8, 7)), "{in_line}");
        assert!(!in_line.is_forbidden(Pos::new(7, 7)));
    }

    #[test]
    fn renju_double_threes_must_be_real() {
        // Two open threes through (8, 7).
        let mut board = position(Rule::Renju, &[(6, 7), (7, 7), (8, 5), (8, 6)], &[]);
        assert_eq!(board.p4(Pos::new(8, 7), Color::Black), Pattern4::Forbidden);
        assert!(board.is_forbidden(Pos::new(8, 7)));
        // Only Black is bound by it.
        assert_eq!(board.side_to_move(), Color::White);
        assert!(board.is_legal(Pos::new(8, 7)));
        board.pass();
        assert!(!board.is_legal(Pos::new(8, 7)));
        board.undo_pass();
        // A four-three is allowed.
        let mut four_three = position(Rule::Renju, &[(5, 7), (6, 7), (7, 7), (8, 5), (8, 6)], &[(4, 7)]);
        assert_eq!(four_three.p4(Pos::new(8, 7), Color::Black), Pattern4::CBlock4Flex3);
        assert!(!four_three.is_forbidden(Pos::new(8, 7)));

        // The horizontal three through (7, 7) could only become a straight
        // four at (4, 7) or (8, 7), and both are overlines: it is no three.
        let black = [
            (5, 7),
            (6, 7),
            (7, 5),
            (7, 6),
            (4, 4),
            (4, 5),
            (4, 6),
            (4, 8),
            (4, 9),
            (8, 4),
            (8, 5),
            (8, 6),
            (8, 8),
            (8, 9),
        ];
        let mut fake = position(Rule::Renju, &black, &[]);
        assert!(fake.is_forbidden(Pos::new(4, 7)) && fake.is_forbidden(Pos::new(8, 7)));
        assert_eq!(fake.p4(Pos::new(7, 7), Color::Black), Pattern4::Forbidden);
        let before = fake.hash();
        assert!(!fake.is_forbidden(Pos::new(7, 7)), "{fake}");
        assert_eq!(fake.hash(), before);
        assert_consistent(&fake);
    }

    #[test]
    fn three_extension_must_not_also_make_five() {
        // I8 would be the only way to extend the broken three at H8
        // horizontally, but I8 also completes five vertically.
        let black = [(6, 7), (9, 7), (7, 6), (7, 9), (8, 5), (8, 6), (8, 8), (8, 9)];
        let mut board = position(Rule::Renju, &black, &[]);
        let center = Pos::new(7, 7);
        assert_eq!(board.p4(center, Color::Black), Pattern4::Forbidden);
        assert!(!board.is_forbidden(center));
        assert_consistent(&board);
    }

    #[test]
    fn three_extension_can_use_the_other_end() {
        // I8 still makes five, but now E8 also extends the horizontal three.
        let black = [(5, 7), (6, 7), (7, 6), (7, 9), (8, 5), (8, 6), (8, 8), (8, 9)];
        let mut board = position(Rule::Renju, &black, &[]);
        assert!(board.is_forbidden(Pos::new(7, 7)));
        assert_consistent(&board);
    }

    #[test]
    fn three_extension_checks_nested_threes_recursively() {
        // After H8, extending to I8 is legal. The apparent three on the
        // I-file would require I9, which also makes five from E5 to I9.
        // Both threes at H8 therefore count, even when blocking White.
        let black = [
            (4, 4),
            (5, 4),
            (5, 5),
            (6, 6),
            (6, 7),
            (7, 4),
            (7, 6),
            (8, 6),
            (8, 9),
            (9, 7),
            (2, 12),
        ];
        let white = [
            (3, 11),
            (4, 10),
            (5, 9),
            (6, 8),
            (0, 0),
            (14, 0),
            (0, 14),
            (14, 14),
            (2, 0),
            (11, 0),
        ];
        let mut board = position(Rule::Renju, &black, &white);
        board.play(Pos::new(0, 3));
        let center = Pos::new(7, 7);
        let before = board.hash();
        assert_eq!(board.p4(center, Color::White), Pattern4::AFive);
        assert!(board.is_forbidden(center));
        assert_eq!(board.hash(), before);
        assert_consistent(&board);
    }

    #[test]
    fn five_beats_a_forbidden_shape() {
        // (7, 7) makes five across and an overline down.
        let black = [(3, 7), (4, 7), (5, 7), (6, 7), (7, 4), (7, 5), (7, 6), (7, 8), (7, 9)];
        let mut board = position(Rule::Renju, &black, &[]);
        assert_eq!(board.p4(Pos::new(7, 7), Color::Black), Pattern4::AFive);
        assert!(!board.is_forbidden(Pos::new(7, 7)));
        assert_eq!(board.five_direction(Pos::new(7, 7), Color::Black), Some(0));
    }

    #[test]
    fn caro_fives_blocked_at_both_ends_do_not_win() {
        let mut board = position(Rule::Caro, &[(3, 7), (4, 7), (5, 7), (6, 7)], &[(2, 7), (8, 7)]);
        assert!(board.p4(Pos::new(7, 7), Color::Black) < Pattern4::AFive);
        // Against the edge the five wins.
        board = position(Rule::Caro, &[(0, 7), (1, 7), (2, 7), (3, 7)], &[(5, 7)]);
        assert_eq!(board.p4(Pos::new(4, 7), Color::Black), Pattern4::AFive);
        assert_eq!(board.five_point(Color::Black), Some(Pos::new(4, 7)));
        let free = position(Rule::Freestyle, &[(3, 7), (4, 7), (5, 7), (6, 7)], &[(2, 7), (8, 7)]);
        assert_eq!(free.p4(Pos::new(7, 7), Color::Black), Pattern4::AFive);
    }

    #[test]
    fn a_pass_fills_no_cell() {
        // A board with one empty cell is not full after a pass.
        let mut board = Board::new(15);
        let cells: Vec<Pos> = (0..15).flat_map(|x| (0..15).map(move |y| Pos::new(x, y))).collect();
        for &pos in &cells[..cells.len() - 1] {
            board.place_wall(pos);
        }
        assert!(!board.is_full());
        board.pass();
        assert!(!board.is_full());
        board.undo_pass();
        board.play(cells[cells.len() - 1]);
        assert!(board.is_full());
    }

    #[test]
    fn incremental_patterns_at_edges_with_walls() {
        for rule in Rule::ALL {
            for size in [5, 15, MAX_SIZE] {
                let hi = size - 1;
                let mut board = Board::with_rule(size, rule);
                board.place_wall(Pos::new(1, 1));
                board.place_wall(Pos::new(hi - 1, 1));
                for (x, y) in [(0, 0), (hi, hi), (hi, 0), (0, hi), (2, 2)] {
                    board.play(Pos::new(x, y));
                    assert_consistent(&board);
                }
                while board.ply() > 0 {
                    board.undo();
                    assert_consistent(&board);
                }
            }
        }
    }

    #[test]
    fn walls_survive_undo_of_earlier_moves() {
        let corner = Pos::new(0, 0);
        let center = Pos::new(4, 4);
        let wall = Pos::new(5, 4);
        for rule in Rule::ALL {
            let mut board = Board::with_candidates(9, rule, CandidateRange::Square1Line2);
            board.play(corner);
            board.expand_border_candidates();
            board.pass();
            board.play(center);
            board.place_wall(wall);
            assert_eq!(board.ply(), 3);
            board.undo();
            assert!(board.is_wall(wall));
            assert!(board.is_candidate(center));
            board.undo_pass();
            assert!(board.is_candidate(center));
            assert!(!board.is_candidate(wall));
            board.undo();
            assert!(board.is_wall(wall));
            assert_consistent(&board);

            let mut expected = Board::with_candidates(9, rule, board.candidate_range());
            expected.place_wall(wall);
            assert_eq!(board.hash(), expected.hash());
            assert_eq!(board.p4_count, expected.p4_count);
            board.play(center);
            assert_consistent(&board);
        }
    }

    #[test]
    fn walls_block_both_colors() {
        for rule in Rule::ALL {
            let mut board = position(rule, &[(3, 7), (4, 7), (5, 7)], &[(3, 9), (4, 9), (5, 9)]);
            assert_eq!(board.p4(Pos::new(6, 7), Color::Black), Pattern4::BFlex4, "{rule}");
            board.place_wall(Pos::new(2, 7));
            board.place_wall(Pos::new(6, 9));
            assert!(board.is_wall(Pos::new(2, 7)) && !board.is_empty(Pos::new(2, 7)));
            assert_eq!(board.stone(Pos::new(2, 7)), None);
            assert_eq!(board.p4(Pos::new(6, 7), Color::Black), Pattern4::EBlock4, "{rule}");
            assert!(board.p4(Pos::new(7, 9), Color::White) < Pattern4::EBlock4, "{rule}");
            assert_consistent(&board);
            assert!(board.to_string().contains('#'));
        }
    }

    #[test]
    fn edges_block_lines() {
        let mut board = Board::new(15);
        // Three stones against the left edge: the edge blocks one side, so
        // both (3, y) and (4, y) only make a four, never an open four.
        for x in 0..3 {
            board.play(Pos::new(x, 0));
            board.play(Pos::new(x, 5));
        }
        assert_eq!(board.pattern(Pos::new(3, 0), Color::Black, 0), Pattern::B4);
        assert_eq!(board.p4(Pos::new(3, 0), Color::Black), Pattern4::EBlock4);
        assert_eq!(board.p4(Pos::new(4, 0), Color::Black), Pattern4::EBlock4);
        assert_eq!(board.pattern(Pos::new(3, 5), Color::White, 0), Pattern::B4);
        assert_eq!(board.p4_count(Color::Black, Pattern4::EBlock4), 2);
        assert_eq!(board.p4_count_at_least(Color::Black, Pattern4::BFlex4), 0);
    }

    #[test]
    fn diagonals_wrap_correctly() {
        let mut board = Board::new(15);
        // A diagonal from (11,0) to (14,3) must not continue onto the next row.
        for i in 0..4 {
            board.play(Pos::new(11 + i, i));
            board.play(Pos::new(0, 14 - i));
        }
        // The diagonal is capped by the right edge after (14,3): only (10,-1)
        // would extend it, which is off the board, so there is no five point.
        assert_eq!(board.p4_count_at_least(Color::Black, Pattern4::AFive), 0);
        // White's vertical four on column 0 from row 11 to 14 has one five
        // point at (0,10).
        assert_eq!(board.p4(Pos::new(0, 10), Color::White), Pattern4::AFive);
        assert_eq!(board.p4_count(Color::White, Pattern4::AFive), 1);
        assert!(board.to_string().contains('['));
    }

    #[test]
    fn candidate_ranges_match_rapfi() {
        for (range, cells) in CandidateRange::ALL.into_iter().zip([16, 24, 24, 32, 48, 56, 80]) {
            let mut board = Board::with_candidates(15, Rule::Freestyle, range);
            board.play(Pos::new(7, 7));
            assert_eq!(board.candidates().count(), cells, "{}", range.name());
            assert_eq!(CandidateRange::parse(range.name()), Some(range));
            board.play(Pos::new(0, 0));
            board.undo();
            board.undo();
            assert_eq!(board.candidates().count(), 0, "{}", range.name());
        }
    }

    #[test]
    fn candidates_surround_stones() {
        let mut board = Board::with_candidates(15, Rule::Freestyle, CandidateRange::Square2Line3);
        assert_eq!(board.candidates().count(), 0);
        board.play(Pos::new(7, 7));
        assert_eq!(board.candidates().count(), 32);
        board.play(Pos::new(0, 0));
        // Corner stone adds the in-board part of its neighbourhood.
        assert!(board.is_candidate(Pos::new(2, 2)));
        assert!(board.is_candidate(Pos::new(3, 0)));
        assert!(!board.is_candidate(Pos::new(3, 1)));
        board.undo();
        assert!(!board.is_candidate(Pos::new(2, 2)));
    }
}
