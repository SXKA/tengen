//! Iterative-deepening principal variation search.
//!
//! * Alpha-beta with PVS, aspiration windows and a shared transposition table.
//! * Quiescence is a threat-space search: the side to move may stand pat or
//!   play fours, the defender must answer each four, so victories by
//!   continuous fours (VCF) are found at the leaves.
//! * Forced replies (blocking a five) are extended, so forcing sequences do
//!   not eat into the nominal depth.
//! * Pruning: reverse futility, razoring through the threat search, late
//!   move pruning and late move reductions, all skipped when the opponent
//!   threatens an open four.
//! * Lazy SMP: helper threads search the same tree with their own boards and
//!   histories, sharing only the table and the stop flag.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use crate::board::{Board, CELLS, CandidateRange, Color, Pos};
use crate::eval::{self, Value};
use crate::movegen::{self, Gen, ScoredMove};
use crate::pattern::Pattern4;
use crate::rule::Rule;
use crate::tt::{Bound, TranspositionTable, TtEntry};

/// One ply of search depth, in the hundredths `Worker::search` counts.
const PLY: i32 = 100;

/// Score of a win on the next ply.
pub const MATE: Value = 30_000;
/// Scores at or beyond this are wins or losses.
pub const MATE_BOUND: Value = MATE - 1_000;
/// Larger than any score.
pub const INFINITE: Value = MATE + 1;
/// Deepest ply the search will reach.
pub const MAX_PLY: usize = 160;
/// Deepest nominal depth of iterative deepening.
pub const MAX_DEPTH: i32 = 100;

/// Score of winning `ply` plies from the root.
#[inline]
pub fn mate_in(ply: usize) -> Value {
    MATE - ply as Value
}

/// Score of losing `ply` plies from the root.
#[inline]
pub fn mated_in(ply: usize) -> Value {
    -MATE + ply as Value
}

/// Store mate scores relative to the node, not the root.
fn value_to_tt(v: Value, ply: usize) -> Value {
    if v >= MATE_BOUND {
        v + ply as Value
    } else if v <= -MATE_BOUND {
        v - ply as Value
    } else {
        v
    }
}

/// Whether `pos` is within two cells of `last`, or four along one of its
/// lines (Rapfi's RANGE_SQUARE2_LINE4).
#[inline]
fn near_last(pos: Pos, last: Pos, square: i32, line: i32) -> bool {
    let dx = (pos.x() as i32 - last.x() as i32).abs();
    let dy = (pos.y() as i32 - last.y() as i32).abs();
    let d = dx.max(dy);
    d <= square || (d <= line && (dx == 0 || dy == 0 || dx == dy))
}

/// Under renju, whether White's four at `pos` cannot be blocked: it is open,
/// or Black's only block is a cell where Black may not play.
fn unblockable_four(board: &mut Board, pos: Pos) -> bool {
    if board.p4(pos, Color::White) == Pattern4::BFlex4 {
        return true;
    }
    board.play(pos);
    let wins = board
        .five_point(Color::White)
        .is_some_and(|block| board.is_forbidden(block));
    board.undo();
    wins
}

/// After `pos` was played: whether it is farther than `reach` from the
/// opponent's last stone and from the mover's previous one (Rapfi's useless
/// defence).
fn useless_far(board: &Board, pos: Pos, reach: i32) -> (bool, bool) {
    let mover = board.side_to_move().opponent();
    let far = |m: Option<Pos>| m.is_none_or(|m| chebyshev(pos, m) > reach);
    (far(board.stone_of(mover.opponent(), 0)), far(board.stone_of(mover, 1)))
}

/// Chebyshev distance between two cells.
#[inline]
fn chebyshev(a: Pos, b: Pos) -> i32 {
    (a.x() as i32 - b.x() as i32)
        .abs()
        .max((a.y() as i32 - b.y() as i32).abs())
}

/// Read a stored score at a node `ply` plies from the root: mate scores
/// back relative to the root.
fn value_from_tt(v: Value, ply: usize) -> Value {
    if v >= MATE_BOUND {
        v - ply as Value
    } else if v <= -MATE_BOUND {
        v + ply as Value
    } else {
        v
    }
}

/// Milliseconds since an arbitrary epoch.
pub type Clock = fn() -> f64;

/// The default clock: `std::time::Instant`, or a stopped clock on wasm,
/// where the host must supply one with [`Engine::set_clock`].
pub fn default_clock() -> f64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
        EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.0
    }
    #[cfg(target_arch = "wasm32")]
    {
        0.0
    }
}

/// When to stop searching. Unset limits do not apply; with none set the
/// search runs until stopped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limits {
    /// Maximum nominal depth.
    pub depth: Option<i32>,
    /// Stop after about this many nodes.
    pub nodes: Option<u64>,
    /// Do not start a new iteration after this many milliseconds.
    pub soft_ms: Option<f64>,
    /// Abort after this many milliseconds.
    pub hard_ms: Option<f64>,
    /// Treat `soft_ms` as Rapfi's optimum time: stop earlier when the best
    /// move is stable, later when it keeps changing or the value falls.
    pub dynamic: bool,
}

impl Limits {
    /// Search to a fixed depth.
    pub fn depth(depth: i32) -> Limits {
        Limits {
            depth: Some(depth),
            ..Limits::default()
        }
    }

    /// Use about `ms` milliseconds, never more.
    pub fn movetime(ms: f64) -> Limits {
        Limits {
            soft_ms: Some(ms * scaled(params().time_movetime_soft, 1000.0)),
            hard_ms: Some(ms),
            ..Limits::default()
        }
    }

    /// Budget a move from a game clock: `time_left_ms` for the rest of the
    /// game and at most `turn_ms` for this move (0 for no per-move cap), as
    /// Rapfi does: at most a seventh of the clock, and when the clock is
    /// short an optimum of a 22nd of it, less as the game goes on.
    pub fn for_clock(time_left_ms: f64, turn_ms: f64, empty_cells: usize, ply: usize) -> Limits {
        let p = params();
        let moves_to_go = empty_cells.max(1) as f64;
        let mut hard = time_left_ms / moves_to_go.min(p.time_moves_hard as f64);
        if turn_ms > 0.0 {
            hard = hard.min(turn_ms);
        }
        // When the game clock could pay for a full turn on every remaining
        // move, there is nothing to save time for: keep deepening until
        // most of the turn is used. An unfinished iteration still counts
        // when it finds a better move.
        let ample = turn_ms > 0.0 && turn_ms * moves_to_go.min(p.time_ample_moves as f64) < time_left_ms;
        // In fast games with ample time a fixed 30 ms reserve would
        // cost nearly a third of a 100 ms turn. Keep 15% for scheduling
        // and protocol overhead, with at least 5 ms on very short turns.
        // Preserve the usual half-turn floor and the match-clock budget.
        let mut reserve = p.time_overhead_ms as f64;
        if ample {
            reserve = reserve.min((hard * 0.15).max(5.0));
        }
        let hard = (hard - reserve)
            .max(hard * scaled(p.time_overhead_floor, 1000.0))
            .max(1.0);
        let mut optimum = hard * scaled(p.time_optimum, 1000.0);
        if !ample {
            let by_match = time_left_ms / moves_to_go.min(p.time_match_moves as f64);
            let by_turn = hard / scaled(p.time_turn_div, 100.0) * move_importance(ply);
            optimum = optimum.min(by_match).min(by_turn);
        }
        Limits {
            soft_ms: Some(optimum),
            hard_ms: Some(hard),
            dynamic: !ample,
            ..Limits::default()
        }
    }
}

/// Rapfi's weight of a move by game ply: early moves get a little more.
fn move_importance(ply: usize) -> f64 {
    let p = params();
    let ply = ply as f64;
    let center = p.time_importance_center as f64;
    let width = p.time_importance_width as f64;
    let basic = (1.0 + ((ply - center) / width).exp()).powf(-scaled(p.time_importance_power, 1000.0));
    let opening = scaled(p.time_importance_opening, 1000.0) * (-scaled(p.time_importance_decay, 1000.0) * ply).exp();
    (basic + opening).max(scaled(p.time_importance_min, 1000.0))
}

/// Progress report after each completed iteration.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub depth: i32,
    pub seldepth: usize,
    pub value: Value,
    pub nodes: u64,
    pub elapsed_ms: f64,
    pub hashfull: u32,
    pub pv: Vec<Pos>,
}

impl Info {
    /// Nodes per second.
    pub fn nps(&self) -> u64 {
        (self.nodes as f64 / (self.elapsed_ms / 1000.0).max(1e-3)) as u64
    }

    /// Moves (not plies) to a forced win (positive) or loss (negative).
    pub fn mate(&self) -> Option<i32> {
        mate_moves(self.value)
    }
}

/// Moves (not plies) to a forced win or loss for a mate score.
pub fn mate_moves(value: Value) -> Option<i32> {
    if value >= MATE_BOUND {
        Some((MATE - value + 1) / 2)
    } else if value <= -MATE_BOUND {
        Some(-(MATE + value) / 2)
    } else {
        None
    }
}

/// Outcome of a search.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchResult {
    /// The move to play; `None` only when the board is full.
    pub best_move: Option<Pos>,
    pub value: Value,
    pub depth: i32,
    pub nodes: u64,
    pub pv: Vec<Pos>,
}

/// A search engine: the shared table plus settings. Positions are passed to
/// each [`Engine::search`] call.
pub struct Engine {
    tt: Arc<TranspositionTable>,
    threads: usize,
    clock: Clock,
    stop: Arc<AtomicBool>,
    /// Rapfi's time reduction from the last move's best-move stability,
    /// and that move's value, carried to the next move of the game.
    time_reduction: f64,
    last_value: Option<Value>,
    last_geometry: Option<(usize, CandidateRange)>,
}

impl Engine {
    /// An engine with a `hash_mb` megabyte table and one thread.
    pub fn new(hash_mb: usize) -> Engine {
        Engine {
            tt: Arc::new(TranspositionTable::new(hash_mb)),
            threads: 1,
            clock: default_clock,
            stop: Arc::new(AtomicBool::new(false)),
            time_reduction: 1.0,
            last_value: None,
            last_geometry: None,
        }
    }

    /// Search threads. Native builds need the `threads` feature; WebAssembly
    /// builds with atomics need the host to run [`pool::helper`] in as many
    /// extra threads.
    pub fn set_threads(&mut self, threads: usize) {
        self.threads = threads.clamp(1, 256);
    }

    /// Search threads in use.
    pub fn threads(&self) -> usize {
        self.threads
    }

    /// Resize the table, dropping its contents.
    /// The table's size in megabytes.
    pub fn hash_megabytes(&self) -> usize {
        self.tt.megabytes()
    }

    pub fn set_hash(&mut self, megabytes: usize) {
        if megabytes != self.tt.megabytes() {
            self.tt = Arc::new(TranspositionTable::new(megabytes));
        }
    }

    /// Supply the clock used for time limits.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    /// Forget previous searches (new game).
    pub fn clear(&mut self) {
        self.tt.clear();
        self.time_reduction = 1.0;
        self.last_value = None;
        self.last_geometry = None;
    }

    /// A flag that stops the running search when set.
    pub fn stop_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// Find the best move for the side to move. `on_info` is called after
    /// every completed iteration.
    pub fn search(&mut self, board: &Board, limits: &Limits, mut on_info: impl FnMut(&Info)) -> SearchResult {
        self.stop.store(false, Relaxed);
        // Neither board size nor candidate range is part of the hash.
        // Both can change which continuations an exact score covers.
        let geometry = (board.size(), board.candidate_range());
        if self.last_geometry.is_some_and(|previous| previous != geometry) {
            self.clear();
        }
        self.last_geometry = Some(geometry);
        self.tt.new_search();
        let shared = Arc::new(Shared {
            tt: Arc::clone(&self.tt),
            stop: Arc::clone(&self.stop),
            nodes: AtomicU64::new(0),
            clock: self.clock,
            start: (self.clock)(),
            limits: limits.clone(),
            prev_time: (self.time_reduction, self.last_value),
            next_time: AtomicU64::new(1f64.to_bits()),
        });

        #[cfg(feature = "threads")]
        let result = std::thread::scope(|scope| {
            let helpers: Vec<_> = (1..self.threads)
                .map(|id| {
                    let shared = &shared;
                    let board = board.clone();
                    std::thread::Builder::new()
                        .stack_size(16 << 20)
                        .spawn_scoped(scope, move || Worker::new(shared, id, board).think(&mut |_| {}))
                        .expect("spawn search thread")
                })
                .collect();
            let result = Worker::new(&shared, 0, board.clone()).think(&mut on_info);
            shared.stop.store(true, Relaxed);
            for helper in helpers {
                let _ = helper.join();
            }
            result
        });

        #[cfg(all(not(feature = "threads"), target_arch = "wasm32", target_feature = "atomics"))]
        let result = {
            if self.threads > 1 {
                pool::start(&shared, board, self.threads);
            }
            let result = Worker::new(&shared, 0, board.clone()).think(&mut on_info);
            shared.stop.store(true, Relaxed);
            if self.threads > 1 {
                pool::finish();
            }
            result
        };

        #[cfg(all(
            not(feature = "threads"),
            not(all(target_arch = "wasm32", target_feature = "atomics"))
        ))]
        let result = Worker::new(&shared, 0, board.clone()).think(&mut on_info);

        if shared.limits.dynamic {
            self.time_reduction = f64::from_bits(shared.next_time.load(Relaxed));
            self.last_value = Some(result.value);
        }
        SearchResult {
            nodes: shared.nodes.load(Relaxed),
            ..result
        }
    }
}

/// Helper threads started by the host, for WebAssembly with shared memory,
/// where `std::thread::spawn` is unavailable. Each extra thread runs
/// [`pool::helper`] forever; searches hand them work through a shared slot.
#[cfg(all(target_arch = "wasm32", target_feature = "atomics"))]
pub mod pool {
    use std::sync::{Arc, Condvar, Mutex};

    use super::{Shared, Worker};
    use crate::board::Board;

    struct Job {
        shared: Arc<Shared>,
        board: Board,
        generation: u64,
        threads: usize,
    }

    struct State {
        job: Option<Arc<Job>>,
        generation: u64,
        /// Helpers currently working on the job.
        active: usize,
    }

    static STATE: Mutex<State> = Mutex::new(State {
        job: None,
        generation: 0,
        active: 0,
    });
    static WAKE: Condvar = Condvar::new();

    /// Body of helper thread `id` (1 or more). Never returns.
    pub fn helper(id: usize) -> ! {
        let mut seen = 0;
        loop {
            let job = {
                let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(job) = &state.job
                        && job.generation != seen
                    {
                        seen = job.generation;
                        if id < job.threads {
                            let job = Arc::clone(job);
                            state.active += 1;
                            break job;
                        }
                    }
                    state = WAKE.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            };
            Worker::new(&job.shared, id, job.board.clone()).think(&mut |_| {});
            drop(job);
            STATE.lock().unwrap_or_else(|e| e.into_inner()).active -= 1;
            WAKE.notify_all();
        }
    }

    /// Hand a search to the helpers.
    pub(super) fn start(shared: &Arc<Shared>, board: &Board, threads: usize) {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        state.generation += 1;
        let generation = state.generation;
        state.job = Some(Arc::new(Job {
            shared: Arc::clone(shared),
            board: board.clone(),
            generation,
            threads,
        }));
        drop(state);
        WAKE.notify_all();
    }

    /// Wait until every helper has left the (stopped) search.
    pub(super) fn finish() {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        while state.active > 0 {
            state = WAKE.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.job = None;
    }
}

/// State shared by every thread of one search.
struct Shared {
    tt: Arc<TranspositionTable>,
    stop: Arc<AtomicBool>,
    nodes: AtomicU64,
    clock: Clock,
    start: f64,
    limits: Limits,
    /// Rapfi's time reduction and best value from the previous move, and
    /// (set by the main thread) the new reduction, as `f64` bits.
    prev_time: (f64, Option<Value>),
    next_time: AtomicU64,
}

impl Shared {
    fn elapsed(&self) -> f64 {
        (self.clock)() - self.start
    }
}

#[derive(Clone, Debug)]
struct RootMove {
    pos: Pos,
    value: Value,
    pv: Vec<Pos>,
}

/// Keep the usual search value and, for PV confirmation only, what
/// remains after charging the margins of reverse futility cutoffs.
/// Both scores follow the same moves. Table entries keep only the first.
#[derive(Clone, Copy)]
struct ScoutScore {
    value: Value,
    guarded: Value,
}

impl ScoutScore {
    fn plain(value: Value) -> Self {
        Self { value, guarded: value }
    }

    fn needs_pv(self, rule: Rule, alpha: Value, beta: Value) -> bool {
        self.value > alpha
            && (self.value < beta
                || rule == Rule::Freestyle
                    && self.guarded < beta
                    && self.guarded > alpha
                    && alpha > -MATE_BOUND
                    && self.value < MATE_BOUND)
    }
}

impl std::ops::Neg for ScoutScore {
    type Output = Self;

    fn neg(self) -> Self {
        Self {
            value: -self.value,
            guarded: -self.guarded,
        }
    }
}

/// Late move reduction table under `rule`, indexed by depth and move
/// number.
fn reductions(rule: Rule) -> &'static [[u8; 64]; 64] {
    static TABLE: [OnceLock<[[u8; 64]; 64]>; Rule::COUNT] = [const { OnceLock::new() }; Rule::COUNT];
    TABLE[rule.index()].get_or_init(|| {
        let p = params_for(rule);
        let (base, scale) = (p.lmr_base as f64 / 100.0, p.lmr_scale as f64 / 100.0);
        let mut t = [[0; 64]; 64];
        for (d, row) in t.iter_mut().enumerate().skip(1) {
            for (m, r) in row.iter_mut().enumerate().skip(1) {
                *r = (base + scale * (d as f64).ln() * (m as f64).ln()).max(0.0) as u8;
            }
        }
        t
    })
}

/// The late move reduction table under `rule` in hundredths of a ply,
/// unrounded.
fn reductions_frac(rule: Rule) -> &'static [[i32; 64]; 64] {
    static TABLE: [OnceLock<[[i32; 64]; 64]>; Rule::COUNT] = [const { OnceLock::new() }; Rule::COUNT];
    TABLE[rule.index()].get_or_init(|| {
        let p = params_for(rule);
        let (base, scale) = (p.lmr_base as f64, p.lmr_scale as f64);
        let mut t = [[0; 64]; 64];
        for (d, row) in t.iter_mut().enumerate().skip(1) {
            for (m, r) in row.iter_mut().enumerate().skip(1) {
                *r = (base + scale * (d as f64).ln() * (m as f64).ln()).max(0.0) as i32;
            }
        }
        t
    })
}

/// What late move reduction weighs about a move searched after the first.
#[derive(Clone, Copy, Debug, Default)]
struct LateMove {
    /// The reduction table's entry for the depth and move number, in plies.
    table: i32,
    /// The same entry unrounded, in hundredths of a ply.
    table_frac: i32,
    cut_node: bool,
    /// A killer that is not a threat, outside a threat (`lmr_killer_cut`).
    killer: bool,
    tt_pv: bool,
    improving: bool,
    /// The move's history statistic, before `lmr_stat_bias`.
    stat: i32,
    /// Makes a three or better, or answers a threat.
    threat: bool,
    /// Continues the attack of our move two plies back (`lmr_continuous`).
    continuous: bool,
    /// In freestyle, both sides could make at least an open three here.
    dual_threat: bool,
    /// For a useless move: far from the opponent's last stone, far from our
    /// own (`useless_far`).
    far: (bool, bool),
    /// The depth the move would be searched to without reduction, in
    /// hundredths of a ply.
    new_fdepth: i32,
}

impl Params {
    /// The late move reduction of `m`, in hundredths of a ply: never so
    /// much that less than one ply is left.
    fn lmr(&self, m: &LateMove) -> i32 {
        let mut r = m.table;
        r += (m.cut_node && !m.killer) as i32 * self.lmr_cut_node;
        r -= m.tt_pv as i32 * self.lmr_tt_pv + m.improving as i32 * self.lmr_improving;
        r -= (m.stat - self.lmr_stat_bias) / self.lmr_history.max(1);
        r -= m.threat as i32 * self.lmr_threat;
        r -= m.continuous as i32 * self.lmr_continuous;
        r += self.useless_far_opponent * m.far.0 as i32 + self.useless_far_own * m.far.1 as i32;
        // In hundredths: the table unrounded when lmr_frac is on, the
        // adjustments whole plies.
        r = if self.lmr_frac != 0 {
            m.table_frac - self.lmr_frac_bias + (r - m.table) * PLY
        } else {
            r * PLY
        };
        // Down to one ply (none left if the move is already at one).
        let r = r.min(m.new_fdepth - PLY).max(self.lmr_min.clamp(-PLY, 0));
        // Spend one more ply on contested attacking points, but keep
        // at least a ply of reduction. Test the actual, capped depth.
        if m.dual_threat && r >= 2 * PLY { r - PLY } else { r }
    }

    /// The depth to search again a move whose reduced search by `r` beat
    /// alpha by `over_alpha` and the best value so far by `over_best`:
    /// deeper when it beat alpha by a margin, a ply shallower when it
    /// barely beat the best (Rapfi's and Stockfish's re-searches). The best
    /// value never exceeds alpha, so `over_best >= over_alpha > 0`.
    fn lmr_research(&self, over_alpha: Value, over_best: Value, r: i32, new_fdepth: i32, may_extend: bool) -> i32 {
        debug_assert!(over_best >= over_alpha && over_alpha > 0);
        let mut full = new_fdepth;
        if self.lmr_deeper != 0 && may_extend {
            let deeper = self.lmr_deeper + self.lmr_deeper_slope * r / PLY;
            if over_alpha > deeper {
                full += PLY;
                if self.lmr_deeper2 != 0 && over_alpha > deeper + self.lmr_deeper2 + self.lmr_deeper2_slope * r / PLY {
                    full += PLY;
                }
            }
        }
        if over_best < self.lmr_shallower * new_fdepth / PLY {
            full -= PLY;
        }
        full
    }

    /// Reverse futility: how far above beta the static evaluation must be
    /// to return it at `depth`; less when `improving`, more per ply at a
    /// cut node with no table entry (`no_tt_cut`).
    fn rfp_margin(&self, depth: i32, improving: bool, no_tt_cut: bool) -> Value {
        let per_ply = self.rfp_margin - self.rfp_no_tt * no_tt_cut as i32;
        (per_ply * (depth - self.rfp_offset) - self.rfp_improving * improving as i32).max(0)
    }

    /// Razoring: how far below alpha the static evaluation must be at
    /// `depth` to trust quiescence.
    fn razor_margin(&self, depth: i32) -> Value {
        self.razor_base + self.razor_margin * depth
    }

    /// Futility pruning: what a quiet move with ordering score `score` may
    /// add to the static evaluation at `depth`.
    fn futility_margin(&self, depth: i32, score: i32) -> Value {
        self.futility_base
            + self.futility_margin * depth
            + score.min(self.futility_score_cap) / self.futility_score_div.max(1)
    }

    /// Late move pruning: how many moves are searched at `depth` (Rapfi's
    /// move-count pruning, growing as depth^(lmp_power / 100) so it prunes
    /// at every depth), half when not `improving`, fewer at shallow depth
    /// unless `in_threat`, where a third block may be the only one.
    fn lmp_limit(&self, depth: i32, improving: bool, in_threat: bool) -> i32 {
        let mut limit =
            (self.lmp_base + (depth.max(0) as f64).powf(self.lmp_power as f64 / 100.0) as i32) / (2 - improving as i32);
        if depth <= self.lmp_shallow_depth && !in_threat {
            limit = (limit - self.lmp_shallow_less).max(1);
        }
        limit
    }
}

/// A unique leader can be searched before sorting. Leave the list intact
/// so a later unstable sort breaks ties exactly as it would have before.
fn unique_leader(list: &[ScoredMove]) -> Option<ScoredMove> {
    let mut moves = list.iter().copied();
    let mut best = moves.next()?;
    let mut tied = false;
    for m in moves {
        if m.score >= best.score {
            tied = m.score == best.score;
            best = m;
        }
    }
    (!tied).then_some(best)
}

/// Keep the first four moves and one more score to catch a tie at the
/// boundary. Never rearrange the input, since a tie needs the original sort.
fn leading_moves(list: &[ScoredMove]) -> [ScoredMove; 5] {
    let mut top = [ScoredMove {
        pos: Pos::NONE,
        score: i32::MIN,
    }; 5];
    for &m in list {
        if m.score <= top[4].score {
            continue;
        }
        let mut i = 4;
        while i > 0 && m.score > top[i - 1].score {
            top[i] = top[i - 1];
            i -= 1;
        }
        top[i] = m;
    }
    top
}

/// Allow just the first move past the limit if it denies an open four
/// or double four. Leave the last ply's pruning intact.
fn keep_boundary_block(rule: Rule, depth: i32, move_count: i32, limit: i32, opponent: Pattern4) -> bool {
    rule == Rule::Freestyle && depth >= 2 && move_count == limit + 1 && opponent == Pattern4::BFlex4
}

/// Defines [`Params`]: each field with its documentation and default.
macro_rules! params {
    ($($(#[$doc:meta])* $name:ident = $default:expr,)*) => {
        /// Search constants that self-play tuning may change (see
        /// `tengen-spsa`). The defaults are the values the engine plays with.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Params {
            $($(#[$doc])* pub $name: i32,)*
        }

        impl Default for Params {
            fn default() -> Params {
                Params { $($name: $default,)* }
            }
        }

        impl Params {
            /// Every parameter with its name, for parsing and printing.
            fn fields(&mut self) -> Vec<(&'static str, &mut i32)> {
                vec![$((stringify!($name), &mut self.$name),)*]
            }
        }
    };
}

params! {
    /// Reverse futility pruning: deepest depth (99 for any).
    rfp_depth = 99,
    /// Reverse futility pruning: margin per ply.
    rfp_margin = 118,
    /// Reverse futility pruning: how much less margin an improving position
    /// needs.
    rfp_improving = 123,
    /// Reverse futility pruning: the margin counts this many plies fewer
    /// (Rapfi: 1, no margin at depth 1).
    rfp_offset = 1,
    /// Reverse futility pruning: margin per ply taken off at a cut node with
    /// no table entry (Rapfi: 27 in Tengen's units).
    rfp_no_tt = 31,
    /// Trivial-move pruning: up to this depth, as in Rapfi, a move making no
    /// pattern for either side is skipped once a move has been searched
    /// (0 for none).
    trivial_depth = 2,
    /// Counter-four pruning: against an open three, up to this depth, a four
    /// that does not block it only pushes the threat past the horizon and
    /// is skipped once a move has been searched (0 for none).
    threat_four_depth = 0,
    /// Counter-four pruning: fours at least this strong (a `Pattern4` index:
    /// 10 four-plus, 11 four-three) are kept.
    threat_four_keep = 11,
    /// ProbCut: from this depth on (99 for none), if one of our best
    /// `probcut_moves` attacks (a three or a four) stays `probcut_margin`
    /// above beta in a search `probcut_reduction` plies shallower, the
    /// node fails high.
    probcut_depth = 99,
    /// See `probcut_depth`.
    probcut_margin = 300,
    /// See `probcut_depth`.
    probcut_reduction = 4,
    /// See `probcut_depth`.
    probcut_moves = 3,
    /// Renju: White's four whose only block is forbidden to Black wins at
    /// once; 1 scores White to move with one as a win, 2 also treats Black
    /// to move as under threat (0 off).
    renju_forbidden_four = 2,
    /// Static wins in five plies (a four-three or a double open three the
    /// opponent cannot interrupt), as in Rapfi: 1 to detect them, 2 to also
    /// check renju four-threes as Rapfi does (Black's too, a block Black
    /// may in fact play, a three whose open four Black may not play).
    quick_win = 2,
    /// Fractional depth: 1 for late move reductions in hundredths of a ply,
    /// unrounded, so that fractions add up along a line as in Rapfi.
    lmr_frac = 0,
    /// Fractional depth: hundredths taken off a fractional reduction
    /// (50 keeps the mean of rounding down).
    lmr_frac_bias = 0,
    /// Late move reductions: the weight of quiet history in the history
    /// term, of 1024 (Rapfi's statScore: 778).
    lmr_quiet_weight = 1024,
    /// Late move reductions: the weight of attack history, of 1024 (Rapfi:
    /// 1024).
    lmr_attack_weight = 0,
    /// Late move reductions: taken off the history term (Rapfi: 3323 of
    /// its range, 5092 of Tengen's).
    lmr_stat_bias = 0,
    /// Late move reductions: at least this many hundredths (below 0 lets a
    /// late move be searched deeper, as in Rapfi: -100).
    lmr_min = 0,
    /// 1 to leave killers out of the cut-node reduction, as Rapfi does.
    lmr_killer_cut = 1,
    /// Late move reductions: plies less for a continued attack, a three or
    /// four (or a two-two within four cells of our last move) right after
    /// our own three or four (Rapfi: 0.41).
    lmr_continuous = 1,
    /// Quiescence table entries: how many VCF depths (a depth every two
    /// quiescence plies, as Rapfi's VCF depth) deeper in a line an entry may
    /// come from and still answer. Plain fours are only cut from the fifth
    /// quiescence ply (`qsearch_plain_fours`), so VCF depths 0 and -1 try
    /// the same fours, and 1 lets the start of a line use entries made a
    /// depth in, which Rapfi's rule (0) searches again; deeper in, it also
    /// takes entries from the first depth with cut fours. +18.5 +- 8.7 Elo
    /// at 1 s over 0; any entry (as before #176) +6.5 +- 8.8.
    qsearch_tt_slack = 1,
    /// After a reduced search beats alpha, the re-search is a ply deeper if
    /// it beat alpha by more than this plus `lmr_deeper_slope` per ply of
    /// reduction (0: never; Rapfi: 37 and 17).
    lmr_deeper = 38,
    /// See `lmr_deeper`.
    lmr_deeper_slope = 13,
    /// Another ply deeper above `lmr_deeper` plus this plus
    /// `lmr_deeper2_slope` per ply of reduction (0: never; Rapfi: 546, 46).
    lmr_deeper2 = 564,
    /// See `lmr_deeper2`.
    lmr_deeper2_slope = 45,
    /// The re-search is a ply shallower if the reduced search beat the best
    /// value by less than this per ply of depth (0: never; Rapfi: 2).
    lmr_shallower = 2,
    /// A node facing a threat takes the parent's evaluation negated, so the
    /// node two plies later compares with it, as in Rapfi (1), rather than
    /// counting as improving whatever its evaluation (0).
    threat_eval = 1,
    /// Rapfi's internal iterative reduction (1): on the PV only, 0.45 ply
    /// without a table move, and with one 0.19 of the plies the table entry
    /// is short of, up to 3.6; none at cut nodes. 0: Tengen's, a whole ply
    /// at PV and cut nodes without a table move.
    iir_rapfi = 1,
    /// Fractional depth: the extension of a single reply, in hundredths
    /// (Rapfi 110).
    ext_single = 100,
    /// Fractional depth: hundredths the table move is extended at a PV node
    /// when not tested for singularity (Rapfi 16).
    ext_tt_pv = 0,
    /// Fractional depth: the same off the PV (Rapfi 8).
    ext_tt = 0,
    /// Fractional depth: hundredths more if that move is a four within 4
    /// cells of our last move (Rapfi 27).
    ext_near_four = 0,
    /// Fractional depth: the same within 6 cells (Rapfi 5).
    ext_near_four_far = 0,
    /// 1 to prune on the table value instead of the static evaluation when
    /// its bound says the position is better (or worse) than evaluated, as
    /// Rapfi does: reverse futility, razoring, null move and ProbCut then
    /// act on a search-backed estimate.
    tt_eval = 0,
    /// Null move pruning: from this depth on (99 for none). Rapfi prunes
    /// from depth 6 in freestyle (15 standard, 11 renju). Freestyle against
    /// Rapfi classical with `nmp_frac` 1: at 3 s balanced +9.7 against -13.2
    /// (1000 games each), Gomocup -42 against about -37; at 1 s balanced
    /// -8.9 against -8.1 (2000 / 3000 games), Gomocup -11.1 against -5.2.
    nmp_depth = 6,
    /// Null move pruning: the static evaluation must be above beta by
    /// `max(nmp_margin_base - nmp_margin_slope * depth, nmp_margin_min)`
    /// (Rapfi's freestyle margins in Tengen's units).
    nmp_margin_base = 780,
    /// See `nmp_margin_base`.
    nmp_margin_slope = 41,
    /// See `nmp_margin_base`.
    nmp_margin_min = 470,
    /// Null move pruning: the null move is searched
    /// `(nmp_reduction_base + nmp_reduction_scale * depth) / 100` plies
    /// shallower (Rapfi: 3.70 + 0.141 depth).
    nmp_reduction_base = 370,
    /// See `nmp_reduction_base`.
    nmp_reduction_scale = 14,
    /// Null move pruning: the reduction in fractions of a ply from the
    /// fractional depth, as Rapfi (1), or whole plies rounded down (0).
    nmp_frac = 1,
    /// Razoring: deepest depth.
    razor_depth = 3,
    /// Razoring: base margin.
    razor_base = 164,
    /// Razoring: margin per ply.
    razor_margin = 107,
    /// Razoring: 1 to razor only when the quiescence search confirms the
    /// node fails low, 0 to return its value either way (Rapfi).
    razor_verify = 1,
    /// Futility pruning of quiet moves: deepest depth.
    futility_depth = 3,
    /// Futility pruning of quiet moves: base margin.
    futility_base = 118,
    /// Futility pruning of quiet moves: margin per ply.
    futility_margin = 114,
    /// Late move pruning starts after `(lmp_base + depth^(lmp_power / 100))
    /// / (2 - improving)` moves.
    lmp_base = 3,
    /// Late move reductions: `(lmr_base + lmr_scale * ln d * ln m) / 100`.
    lmr_base = 130,
    /// See `lmr_base`.
    lmr_scale = 104,
    /// Late move reductions: history points per ply less.
    lmr_history = 5494,
    /// Late move reductions: plies more at cut nodes.
    lmr_cut_node = 1,
    /// Late move reductions: plies less at nodes that were on the PV.
    lmr_tt_pv = 1,
    /// Late move reductions: plies less when the position improves.
    lmr_improving = 0,
    /// Late move reductions: plies less for our threes and forced replies.
    lmr_threat = 0,
    /// Late move reductions also for our fours (1), as in Rapfi, or never
    /// (0); never for the block of a five.
    lmr_four = 1,
    /// Internal iterative reduction: plies less without a table move.
    iir_reduction = 1,
    /// Fail-high reduction: plies less for a quiet move when the static
    /// evaluation is far above beta at a cut node.
    fail_high_reduction = 1,
    /// Fail-high reduction: static evaluation above beta by this much per
    /// ply.
    fail_high_margin = 19,
    /// First aspiration window half-width.
    aspiration = 18,
    /// Aspiration windows from this depth on.
    aspiration_depth = 4,
    /// A full window once the aspiration half-width exceeds this.
    aspiration_max = 1000,
    /// Root late move reductions: from this depth, and from this move on.
    root_lmr_depth = 3,
    /// See `root_lmr_depth`.
    root_lmr_moves = 3,
    /// Internal iterative reduction: from this depth on.
    iir_depth = 4,
    /// Move ordering: bonus of a killer move. The four ordering weights are
    /// Rapfi's (no killer bonus; history worth +-80 attacking, +-43 quiet;
    /// counter 38 in Rapfi's units). Against Rapfi classical, 2000 games a
    /// book at 1 s, over 13, 54, 115 and 272: freestyle (with `subply_lmp`)
    /// +3.8 balanced, +25.1 Gomocup; standard -1.0, +20.8; renju +16.0,
    /// +9.7.
    killer_bonus = 0,
    /// Move ordering: bonus of the counter move.
    counter_bonus = 38,
    /// Move ordering: attack history divided by this.
    attack_history_div = 210,
    /// Move ordering: quiet history divided by this.
    history_div = 391,
    /// Late move pruning: exponent of the depth, in hundredths.
    lmp_power = 130,
    /// Late move pruning: up to this depth (0 for none), the limit is
    /// `lmp_shallow_less` moves lower (at least one move), except against
    /// a threat.
    lmp_shallow_depth = 0,
    /// See `lmp_shallow_depth`.
    lmp_shallow_less = 0,
    /// Late move pruning also against an open three (1) or not (0); never
    /// against a four, which leaves one move.
    lmp_threat = 1,
    /// Against an open three, moves making at least this pattern of ours
    /// (a `Pattern4` index: 11 a four-three, 10 a four with more) are never
    /// pruned by move count. At 14 only the freestyle block exception remains.
    lmp_threat_keep = 14,
    /// Against an open four, moves that block nothing far from both last
    /// moves are pruned up to this depth.
    distract_depth = 4,
    /// Futility pruning: a move's ordering score counts up to this much.
    futility_score_cap = 422,
    /// Futility pruning: a move's ordering score divided by this.
    futility_score_div = 4,
    /// Singular extension: from this depth on.
    se_depth = 7,
    /// Singular extension: the table entry at most this much shallower.
    se_tt_depth = 2,
    /// Singular extension: margin below the table value, hundredths per
    /// ply (Rapfi: 0.85 of its units per ply, 146 hundredths of ours).
    se_margin = 146,
    /// Singular extension: more margin, hundredths per ply, at nodes that
    /// were on the PV (Rapfi: one of its units, 172 hundredths of ours).
    se_former_pv = 172,
    /// Singular extension: the exclusion search reduced by this many
    /// hundredths of the depth.
    se_reduction = 58,
    /// Double extension: margin below the singular beta, less
    /// `min(depth * se_double_scale / 100, se_double_cap)` (Rapfi: 29, 0.71
    /// and 4 of its units, converted).
    se_double_base = 50,
    /// See `se_double_base`.
    se_double_scale = 122,
    /// See `se_double_base`.
    se_double_cap = 7,
    /// At most this many double extensions on a line.
    se_double_max = 11,
    /// Late move reductions: from this depth on.
    lmr_depth = 3,
    /// Useless defences: reduced more when farther than this from a last
    /// move.
    useless_distance = 4,
    /// Useless defences: plies more when far from the opponent's last move.
    useless_far_opponent = 1,
    /// Useless defences: plies more when far from our own last move.
    useless_far_own = 0,
    /// History bonus: this times depth squared.
    history_bonus = 45,
    /// History bonus: at most this.
    history_bonus_max = 13959,
    /// History bonus: plus this times depth (Rapfi's form is
    /// 29 d^2 + 99 d - 164 of 10692, which is 44, 152 and -251 of 16384).
    history_bonus_lin = 155,
    /// History bonus: plus this.
    history_bonus_const = -213,
    /// 1 to take history from every searched attack that did not cut off,
    /// whatever the best move, as Rapfi does (0: only when an attack cuts).
    history_attack_malus = 1,
    /// 1 to teach history at a TT cutoff: a bonus to a quiet TT move that
    /// fails high, a malus to one that fails low (Rapfi's updateTTMoveStats).
    tt_move_history = 1,
    /// Once alpha is raised, the rest a ply shallower above this depth.
    alpha_reduce_min = 2,
    /// See `alpha_reduce_min`: below this depth.
    alpha_reduce_max = 12,
    /// Quiescence: at most this many plies.
    qsearch_plies = 24,
    /// Quiescence: after this many plies (at least 4), plain fours only
    /// after two fours that each made more.
    qsearch_plain_fours = 4,
    /// Quiescence: fours within this many cells of the attacker's last
    /// move in any direction (Rapfi's RANGE_SQUARE2_LINE4)...
    qsearch_near_square = 2,
    /// ...or this many along a line.
    qsearch_near_line = 4,
    /// Quiescence under renju: White also keeps fours far from its last
    /// move when Black's only block is forbidden or there is none, which
    /// win at once (0 off).
    qsearch_forbidden_fours = 1,
    /// Distraction pruning: farther than this from the opponent's last
    /// move.
    distract_opponent = 4,
    /// Distraction pruning: farther than this from our own last move.
    distract_own = 4,
    /// Distraction pruning in renju: farther than this from our own last
    /// move.
    distract_own_renju = 5,
    /// Extensions only within this many times the root depth in plies.
    extension_plies = 2,
    /// Facing an open three with no depth left: a ply of search (1), or
    /// quiescence and its evaluation as in Rapfi (0).
    threat_horizon = 0,
    /// With less than a ply left, prune by move count after the first move
    /// as Rapfi does (1), or as at depth 1 (0). Against Rapfi classical in
    /// freestyle (2000 games a book at 1 s): +6.9 on the balanced openings,
    /// +12.5 on the Gomocup ones.
    subply_lmp = 1,
    /// Widen the candidates around opening stones on or near the border at
    /// the start of each search, as Rapfi does (1), or not (0). Freestyle
    /// against Rapfi classical, Gomocup openings starting on the edge (17%
    /// of them): -62 without, -21 with (1 s); other openings unaffected.
    border_candidates = 1,
    /// A stopped iteration's leader replaces the previous best whatever its
    /// value, as Rapfi plays it (1), or only if it beats the previous
    /// iteration's value (0). Freestyle against Rapfi classical, 2000 games
    /// a book at 1 s: balanced +1.9, Gomocup +16.6; Gomocup at 3 s even.
    /// Renju, 2000 balanced and 3000 Gomocup games at 1 s: +41 and +20
    /// against +43 and -6 before. Standard keeps 0 (+5.5).
    partial_rapfi = 1,
    /// Histories saturate at this.
    history_max = 16899,
    /// Root late move reductions: the table's value less this.
    root_lmr_less = 1,
    /// Transposition table: an entry is kept against a non-exact one this
    /// many plies shallower from the same search.
    tt_keep_depth = 2,
    /// Transposition table: each search of age costs a victim this many
    /// plies of worth.
    tt_age_weight = 4,
    /// Time: a fixed move time stops deepening after this many thousandths
    /// of it.
    time_movetime_soft = 500,
    /// Time: with a single legal move, stop deepening after this many
    /// thousandths of the time to stop at (0: at once).
    time_only_move = 1000,
    /// Time: at most the clock over this many moves for one move.
    time_moves_hard = 7,
    /// Time: milliseconds left for process and protocol overhead...
    time_overhead_ms = 30,
    /// ...but at least this many thousandths of the turn kept.
    time_overhead_floor = 500,
    /// Time: the clock is ample when it pays a full turn for this many
    /// moves.
    time_ample_moves = 64,
    /// Time: the optimum is at most this many thousandths of the turn...
    time_optimum = 900,
    /// ...and of the clock over this many moves...
    time_match_moves = 16,
    /// ...and of the turn over this many hundredths, times the move's
    /// importance.
    time_turn_div = 170,
    /// Move importance by ply: `(1 + exp((ply - center) / width))^-power`
    /// (power in thousandths)...
    time_importance_center = 50,
    /// See `time_importance_center`.
    time_importance_width = 8,
    /// See `time_importance_center`.
    time_importance_power = 80,
    /// ...plus `opening * exp(-decay * ply)`, both in thousandths...
    time_importance_opening = 100,
    /// See `time_importance_opening`.
    time_importance_decay = 40,
    /// ...and at least this many thousandths.
    time_importance_min = 10,
    /// Time: more when the value falls: `falling_base + falling_slope *
    /// drop`, in thousandths and ten-thousandths, clamped to thousandths
    /// `falling_min..=falling_max`.
    time_falling_base = 544,
    /// See `time_falling_base`.
    time_falling_slope = 32,
    /// See `time_falling_base`.
    time_falling_min = 500,
    /// See `time_falling_base`.
    time_falling_max = 1500,
    /// Time: less, by ten-thousandths per ply, the longer the best move
    /// has held.
    time_stability = 125,
    /// Time: the previous move's reduction carries over to this power, in
    /// thousandths.
    time_reduction_power = 528,
    /// Time: more, in hundredths per change, when the best move changes.
    time_instability = 200,
    /// Time: at most the hard limit over `base + slope * depth^power`, all
    /// in hundredths.
    time_turn_base = 125,
    /// See `time_turn_base`.
    time_turn_slope = 2,
    /// See `time_turn_base`.
    time_turn_power = 140,
    /// Time: best-move changes decay to this many thousandths each
    /// iteration.
    time_changes_decay = 500,
}

/// A history entry `h` moved by `bonus` under gravity: the closer it is to
/// `max` in the bonus's direction, the less it moves, so it stays within
/// `max` either way. The bonus is clamped to `max` (at least 1) and the
/// product taken wide, so extreme parameters neither overflow nor run away.
fn gravity(h: i32, bonus: i32, max: i32) -> i32 {
    let max = i64::from(max.max(1));
    let (h, bonus) = (i64::from(h), i64::from(bonus).clamp(-max, max));
    (h + bonus - h * bonus.abs() / max) as i32
}

/// A parameter in units of 1 / `scale`.
#[inline]
fn scaled(value: i32, scale: f64) -> f64 {
    value as f64 / scale
}

impl Params {
    /// The defaults with `name=value` changes, comma-separated.
    pub fn parse(text: &str) -> Result<Params, String> {
        let mut params = Params::default();
        for item in text.split(',').map(str::trim).filter(|i| !i.is_empty()) {
            let (name, value) = item.split_once('=').ok_or(format!("{item}: expected name=value"))?;
            let value: f64 = value.trim().parse().map_err(|e| format!("{item}: {e}"))?;
            let mut fields = params.fields();
            let slot = fields
                .iter_mut()
                .find(|(n, _)| *n == name.trim())
                .ok_or(format!("unknown parameter {name}"))?;
            *slot.1 = value.round() as i32;
        }
        Ok(params)
    }

    /// Names and values, as `parse` reads them.
    pub fn to_text(mut self) -> String {
        let fields = self.fields();
        fields
            .iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect::<Vec<_>>()
            .join(",")
    }
}

static PARAMS: OnceLock<Params> = OnceLock::new();
/// Set when [`set_params`] chose the parameters for every rule. `PARAMS`
/// alone cannot tell: [`params`] fills it with the defaults on first use.
static EXPLICIT: OnceLock<()> = OnceLock::new();
/// The text [`set_params_text`] was given, applied over each rule's own
/// values.
static PARAMS_TEXT: OnceLock<String> = OnceLock::new();
/// The parameters per rule, made on first use.
static RULE_PARAMS: [OnceLock<Params>; Rule::COUNT] = [const { OnceLock::new() }; Rule::COUNT];

/// Each rule's own values, over the defaults (as Rapfi keeps its search
/// parameters per rule). Empty: every rule plays with the defaults.
const RULE_OVERRIDES: [&str; Rule::COUNT] = [
    "",
    // Against Rapfi classical in standard (1000 games a book at 1 s),
    // Tengen's own IIR and threat-node evaluations scored +24.0 over the
    // defaults on the balanced openings and -0.7 on the Gomocup ones
    // (+11.7 over both); in standard self-play at 1 s, +6.4 +- 9.0.
    "threat_eval=0,iir_rapfi=0,subply_lmp=0,border_candidates=0,partial_rapfi=0,nmp_depth=99",
    // SPSA in renju self-play (8 chains, 19200 game pairs at 300 ms); then
    // SPSA against Rapfi classical on the Gomocup renju openings moved the
    // move-count pruning (Rapfi's table by default) to prune less deep
    // (lmp_power 130 -> 139) and the history's share in reductions up.
    "rfp_margin=105,rfp_improving=129,rfp_no_tt=35,razor_base=163,razor_margin=110,futility_base=134,\
     futility_margin=108,futility_score_cap=431,fail_high_margin=16,lmr_base=121,lmr_scale=98,\
     lmr_history=6300,se_reduction=60,lmp_power=139,subply_lmp=0,border_candidates=0,nmp_depth=99",
    "",
    "",
];

/// The search parameters in use, before any rule's own values.
#[inline]
pub fn params() -> &'static Params {
    PARAMS.get_or_init(Params::default)
}

/// The search parameters in use under `rule`: the defaults with the rule's
/// own values over them, and over those the text given to
/// [`set_params_text`]. After [`set_params`], its parameters under every
/// rule.
pub fn params_for(rule: Rule) -> &'static Params {
    RULE_PARAMS[rule.index()].get_or_init(|| rule_params(rule, &RULE_OVERRIDES))
}

/// The parameters under `rule` with `overrides` as the rules' own values.
fn rule_params(rule: Rule, overrides: &[&str; Rule::COUNT]) -> Params {
    let text = match PARAMS_TEXT.get() {
        Some(text) => text.as_str(),
        None if EXPLICIT.get().is_some() => return *params(),
        None => "",
    };
    over_rule(overrides[rule.index()], text).expect("rule parameters are valid")
}

/// The defaults with a rule's own values `rule` over them and `text` over
/// both.
fn over_rule(rule: &str, text: &str) -> Result<Params, String> {
    Params::parse(&format!("{rule},{text}"))
}

/// Use `params` for the rest of the process, under every rule. Must come
/// before the first search; fails afterwards.
pub fn set_params(params: Params) -> Result<(), String> {
    if RULE_PARAMS.iter().any(|p| p.get().is_some()) {
        return Err("search parameters are already in use".to_string());
    }
    PARAMS
        .set(params)
        .map_err(|_| "search parameters are already in use".to_string())?;
    EXPLICIT
        .set(())
        .map_err(|_| "search parameters are already in use".to_string())
}

/// Use the parameters `text` names (as [`Params::parse`] reads them) for the
/// rest of the process, over each rule's own values. Must come before the
/// first search; fails afterwards.
pub fn set_params_text(text: &str) -> Result<(), String> {
    let params = Params::parse(text)?;
    set_params(params)?;
    PARAMS_TEXT
        .set(text.to_string())
        .map_err(|_| "search parameters are already in use".to_string())
}

// Check often enough to spend only a fraction of a short turn's reserve
// between clock reads, even in a tactical sequence.
const NODE_CHECK: u64 = 256;

/// One search thread.
struct Worker<'a> {
    shared: &'a Shared,
    id: usize,
    board: Board,
    nodes: u64,
    flushed: u64,
    seldepth: usize,
    root_depth: i32,
    history: Box<[[i32; CELLS]; 2]>,
    /// History of attacking moves (an open three or more for the mover),
    /// kept apart from quiet moves as in Rapfi.
    attack_history: Box<[[i32; CELLS]; 2]>,
    /// Rapfi's counter moves: by the color and cell of the opponent's last
    /// move, the reply that last refuted it and the combination it made.
    counters: Box<[[(Pos, Pattern4); CELLS]; 2]>,
    killers: Vec<[Pos; 2]>,
    /// Root moves that beat the first one, since the time check last read it.
    best_changes: u32,
    /// The mover's combination at each quiescence move.
    q_p4: Vec<Pattern4>,
    /// The mover's combination at each move of the main search.
    move_p4: Vec<Pattern4>,
    /// Move left out at each ply by a singular-extension search.
    excluded: Vec<Pos>,
    /// Double extensions taken on the path to each ply.
    double_ext: Vec<i32>,
    evals: Vec<Value>,
    /// The search parameters, copied for quick access.
    p: Params,
    pv: Vec<Vec<Pos>>,
    lists: Vec<Vec<ScoredMove>>,
    root_moves: Vec<RootMove>,
}

impl<'a> Worker<'a> {
    fn new(shared: &'a Shared, id: usize, mut board: Board) -> Worker<'a> {
        let plies = MAX_PLY + 4;
        let p = *params_for(board.rule());
        if p.border_candidates != 0 {
            board.expand_border_candidates();
        }
        Worker {
            shared,
            id,
            board,
            nodes: 0,
            flushed: 0,
            seldepth: 0,
            root_depth: 0,
            history: Box::new([[0; CELLS]; 2]),
            attack_history: Box::new([[0; CELLS]; 2]),
            counters: Box::new([[(Pos::NONE, Pattern4::None); CELLS]; 2]),
            killers: vec![[Pos::NONE; 2]; plies],
            best_changes: 0,
            q_p4: vec![Pattern4::None; plies],
            move_p4: vec![Pattern4::None; plies],
            excluded: vec![Pos::NONE; plies],
            double_ext: vec![0; plies],
            p,
            evals: vec![0; plies],
            pv: (0..plies).map(|_| Vec::with_capacity(32)).collect(),
            lists: (0..plies).map(|_| Vec::with_capacity(128)).collect(),
            root_moves: Vec::new(),
        }
    }

    fn is_main(&self) -> bool {
        self.id == 0
    }

    #[inline]
    fn stopped(&self) -> bool {
        self.shared.stop.load(Relaxed)
    }

    fn total_nodes(&self) -> u64 {
        self.shared.nodes.load(Relaxed) + (self.nodes - self.flushed)
    }

    /// Account nodes and enforce the hard limits.
    fn poll(&mut self) {
        self.shared.nodes.fetch_add(self.nodes - self.flushed, Relaxed);
        self.flushed = self.nodes;
        if !self.is_main() {
            return;
        }
        let limits = &self.shared.limits;
        let over_time = limits.hard_ms.is_some_and(|h| self.shared.elapsed() >= h);
        let over_nodes = limits.nodes.is_some_and(|n| self.shared.nodes.load(Relaxed) >= n);
        if over_time || over_nodes {
            self.shared.stop.store(true, Relaxed);
        }
    }

    /// Iterative deepening at the root.
    fn think(&mut self, on_info: &mut dyn FnMut(&Info)) -> SearchResult {
        // The root's evaluation, which nodes two plies down compare with to
        // tell whether they improve (Rapfi evaluates the root too).
        self.evals[0] = eval::evaluate(&self.board);
        let mut list = Vec::new();
        let forced_loss = match movegen::generate(&mut self.board, &mut list) {
            Gen::Win(pos) => {
                return SearchResult {
                    best_move: Some(pos),
                    value: mate_in(1),
                    depth: 1,
                    nodes: 1,
                    pv: vec![pos],
                };
            }
            Gen::Lost(plies) => {
                // Every move loses; pick the most stubborn-looking one.
                let us = self.board.side_to_move();
                let values = self.board.values();
                list = self
                    .board
                    .candidates()
                    .map(|pos| ScoredMove {
                        pos,
                        score: movegen::move_score(&self.board, pos, us, values, None),
                    })
                    .collect();
                list.retain(|m| self.board.is_legal(m.pos));
                Some(plies)
            }
            Gen::Moves { .. } => None,
        };
        if list.is_empty() {
            // Black left only forbidden cells must still play one, and
            // loses; a full board has no move at all.
            let n = self.board.size();
            let forced = (0..n * n)
                .map(|i| Pos::new(i % n, i / n))
                .find(|&p| self.board.is_empty(p));
            return SearchResult {
                best_move: forced,
                value: if forced.is_some() { mated_in(1) } else { 0 },
                depth: 0,
                nodes: 0,
                pv: forced.into_iter().collect(),
            };
        }
        list.sort_by_key(|m| std::cmp::Reverse(m.score));
        if let Some(plies) = forced_loss {
            let pos = list[0].pos;
            return SearchResult {
                best_move: Some(pos),
                value: mated_in(plies as usize),
                depth: 1,
                nodes: 1,
                pv: vec![pos],
            };
        }
        self.root_moves = list
            .iter()
            .map(|m| RootMove {
                pos: m.pos,
                value: -INFINITE,
                pv: vec![m.pos],
            })
            .collect();

        let limits = self.shared.limits.clone();
        let max_depth = limits.depth.unwrap_or(MAX_DEPTH).clamp(1, MAX_DEPTH);
        let mut completed = 0;
        let mut value: Value = 0;
        let mut best = self.root_moves[0].clone();
        // Rapfi's time control: how much the best move has changed lately,
        // and the depth at which it last changed.
        let mut total_changes = 0.0f64;
        let mut last_change_depth = 0;
        let mut last_best = Pos::NONE;
        let mut time_reduction = 1.0f64;

        for depth in 1..=max_depth {
            // Helpers skip ahead on odd ids so threads spread over depths.
            let search_depth = if self.is_main() {
                depth
            } else {
                depth + (self.id as i32 & 1)
            };
            self.root_depth = search_depth;
            self.seldepth = 0;
            total_changes *= scaled(self.p.time_changes_decay, 1000.0);

            // At least one point, so the window widens on a fail.
            let mut delta = self.p.aspiration.max(1);
            let (mut alpha, mut beta) = if depth >= self.p.aspiration_depth && value.abs() < MATE_BOUND {
                (value - delta, value + delta)
            } else {
                (-INFINITE, INFINITE)
            };
            let v = loop {
                let v = self.search_root(alpha, beta, search_depth);
                self.root_moves.sort_by_key(|m| std::cmp::Reverse(m.value));
                // A full window cannot widen, whatever the value.
                if self.stopped() || (alpha <= -INFINITE && beta >= INFINITE) {
                    break v;
                }
                if v <= alpha {
                    beta = (alpha + beta) / 2;
                    alpha = (v - delta).max(-INFINITE);
                } else if v >= beta {
                    beta = (v + delta).min(INFINITE);
                } else {
                    break v;
                }
                delta += delta;
                if delta > self.p.aspiration_max {
                    (alpha, beta) = (-INFINITE, INFINITE);
                }
            };

            if self.stopped() {
                // A partial iteration counts if its first move, the previous
                // best, was searched and another move now leads. Rapfi plays
                // that leader even over a previous best that just failed low
                // (`partial_rapfi`); in self-play at 300 ms that rule tested
                // -14.2 +- 8.5, but against Rapfi at 1 s it gains in freestyle
                // and renju (see the param); standard keeps requiring the
                // leader to beat the previous iteration's value.
                if self.root_moves[0].value > -INFINITE
                    && self.root_moves[0].pos != best.pos
                    && (self.p.partial_rapfi != 0 || self.root_moves[0].value > value)
                {
                    best = self.root_moves[0].clone();
                    value = best.value;
                }
                break;
            }
            value = v;
            best = self.root_moves[0].clone();
            completed = search_depth;

            if !self.is_main() {
                continue;
            }
            let elapsed = self.shared.elapsed();
            on_info(&Info {
                depth: search_depth,
                seldepth: self.seldepth.max(search_depth as usize),
                value,
                nodes: self.total_nodes(),
                elapsed_ms: elapsed,
                hashfull: self.shared.tt.hashfull(),
                pv: best.pv.clone(),
            });
            let proven = value.abs() >= MATE_BOUND && depth as Value >= (MATE - value.abs()) + 2;
            if best.pos != last_best {
                last_best = best.pos;
                last_change_depth = search_depth;
            }
            total_changes += std::mem::take(&mut self.best_changes) as f64;
            let timed = match limits.soft_ms {
                Some(optimum) if limits.dynamic => {
                    let (prev_reduction, prev_value) = self.shared.prev_time;
                    // More time when the value is falling, less when it holds.
                    let dropped = prev_value.map_or(f64::INFINITY, |p| (p - value) as f64);
                    let p = &self.p;
                    let falling = (scaled(p.time_falling_slope, 10000.0) * dropped
                        + scaled(p.time_falling_base, 1000.0))
                    .max(scaled(p.time_falling_min, 1000.0))
                    .min(scaled(p.time_falling_max, 1000.0));
                    // Less time the longer the best move has stayed the same.
                    time_reduction =
                        1.0 + scaled(p.time_stability, 10000.0) * (search_depth - last_change_depth) as f64;
                    let reduction = prev_reduction.powf(scaled(p.time_reduction_power, 1000.0)) / time_reduction;
                    let instability = 1.0 + scaled(p.time_instability, 100.0) * total_changes;
                    let hard = limits.hard_ms.unwrap_or(f64::INFINITY);
                    let max_turn = hard
                        / (scaled(p.time_turn_base, 100.0)
                            + scaled(p.time_turn_slope, 100.0)
                                * (search_depth as f64).powf(scaled(p.time_turn_power, 100.0)));
                    elapsed >= (optimum * instability * reduction * falling).min(max_turn)
                }
                Some(optimum) => elapsed >= optimum,
                None => false,
            };
            // A single legal reply needs no choosing, but searching it on
            // fills the table for the moves that follow (Rapfi does).
            let only_move = self.root_moves.len() == 1
                && limits
                    .soft_ms
                    .or(limits.hard_ms)
                    .is_some_and(|ms| elapsed >= ms * scaled(self.p.time_only_move, 1000.0));
            if proven || timed || only_move {
                break;
            }
        }
        if self.is_main() {
            self.shared.stop.store(true, Relaxed);
            self.shared.next_time.store(time_reduction.to_bits(), Relaxed);
        }
        self.poll();
        SearchResult {
            best_move: Some(best.pos),
            value,
            depth: completed,
            nodes: self.nodes,
            pv: best.pv,
        }
    }

    fn search_root(&mut self, mut alpha: Value, beta: Value, depth: i32) -> Value {
        let mut best = -INFINITE;
        for i in 0..self.root_moves.len() {
            let pos = self.root_moves[i].pos;
            let us = self.board.side_to_move();
            let tactical =
                self.board.p4(pos, us) >= Pattern4::HFlex3 || self.board.p4(pos, us.opponent()) >= Pattern4::HFlex3;
            self.nodes += 1;
            self.move_p4[0] = self.board.p4(pos, us);
            self.shared.tt.prefetch(self.board.hash_after(pos));
            self.board.play(pos);
            let v = if i == 0 {
                -self.search::<true>(-beta, -alpha, (depth - 1) * PLY, 1, false)
            } else {
                let r = if depth >= self.p.root_lmr_depth && i >= self.p.root_lmr_moves.max(0) as usize && !tactical {
                    (reductions(self.board.rule())[depth.min(63) as usize][i.min(63)] as i32 - self.p.root_lmr_less)
                        .min(depth - 2)
                        .max(0)
                } else {
                    0
                };
                let mut v = -self.search::<false>(-alpha - 1, -alpha, (depth - 1 - r) * PLY, 1, true);
                if v > alpha && r > 0 && !self.stopped() {
                    v = -self.search::<false>(-alpha - 1, -alpha, (depth - 1) * PLY, 1, false);
                }
                if v > alpha && !self.stopped() {
                    v = -self.search::<true>(-beta, -alpha, (depth - 1) * PLY, 1, false);
                }
                v
            };
            self.board.undo();
            if self.stopped() {
                break;
            }
            if i > 0 && v > alpha {
                self.best_changes += 1;
            }
            let rm = &mut self.root_moves[i];
            if i == 0 || v > alpha {
                rm.value = v;
                rm.pv.clear();
                rm.pv.push(pos);
                rm.pv.extend_from_slice(&self.pv[1]);
            } else {
                rm.value = -INFINITE;
            }
            if v > best {
                best = v;
            }
            if v > alpha {
                alpha = v;
                if v >= beta {
                    break;
                }
            }
        }
        best
    }

    fn update_pv(&mut self, ply: usize, pos: Pos) {
        let (head, tail) = self.pv.split_at_mut(ply + 1);
        let line = &mut head[ply];
        line.clear();
        line.push(pos);
        line.extend_from_slice(&tail[0]);
    }

    /// Extensions stop beyond this ply.
    fn extension_limit(&self) -> usize {
        self.p.extension_plies.max(0) as usize * self.root_depth.max(0) as usize
    }

    /// History bonus at depth `depth`.
    fn history_bonus(&self, depth: i32) -> i32 {
        let p = &self.p;
        (depth * depth * p.history_bonus + depth * p.history_bonus_lin + p.history_bonus_const)
            .min(p.history_bonus_max)
            .max(-p.history_max)
    }

    fn history_update(&mut self, color: usize, pos: Pos, bonus: i32) {
        let h = &mut self.history[color][pos.index()];
        *h = gravity(*h, bonus, self.p.history_max);
    }

    fn attack_history_update(&mut self, color: usize, pos: Pos, bonus: i32) {
        let h = &mut self.attack_history[color][pos.index()];
        *h = gravity(*h, bonus, self.p.history_max);
    }

    #[inline]
    fn score_moves(&self, list: &mut [ScoredMove], ply: usize, tt_move: Option<Pos>) {
        let weights = |p: &Params| (p.killer_bonus, p.counter_bonus, p.attack_history_div, p.history_div);
        // Dispatch once per list so normal play can divide by constants
        // and skip the zero killer bonus. Tuning keeps the same formula.
        let defaults = weights(&Params::default());
        let active = weights(&self.p);
        if active == defaults {
            self.apply_weights(list, ply, tt_move, defaults);
        } else {
            self.apply_weights(list, ply, tt_move, active);
        }
    }

    #[inline(always)]
    fn apply_weights(
        &self,
        list: &mut [ScoredMove],
        ply: usize,
        tt_move: Option<Pos>,
        (killer, reply, attack_div, quiet_div): (i32, i32, i32, i32),
    ) {
        let us = self.board.side_to_move();
        let them = us.opponent();
        let killers = self.killers[ply];
        let counter = self
            .board
            .stone_of(them, 0)
            .map_or((Pos::NONE, Pattern4::None), |last| {
                self.counters[them as usize][last.index()]
            });
        for m in list.iter_mut() {
            if Some(m.pos) == tt_move {
                m.score = i32::MAX;
            } else {
                if killers.contains(&m.pos) {
                    m.score += killer;
                }
                if m.pos == counter.0 && counter.1 <= self.board.p4(m.pos, us) {
                    m.score += reply;
                }
                if self.board.p4(m.pos, us) >= Pattern4::HFlex3 {
                    m.score += self.attack_history[us as usize][m.pos.index()] / attack_div.max(1);
                } else {
                    m.score += self.history[us as usize][m.pos.index()] / quiet_div.max(1);
                }
            }
        }
    }

    /// `fdepth` is the depth left in hundredths of a ply, so that reductions
    /// and extensions can be fractional as in Rapfi; decisions within the
    /// node use whole plies (rounded down, at least one).
    fn search<const PV: bool>(&mut self, alpha: Value, beta: Value, fdepth: i32, ply: usize, cut_node: bool) -> Value {
        self.search_scored::<PV>(alpha, beta, fdepth, ply, cut_node).value
    }

    fn search_scored<const PV: bool>(
        &mut self,
        mut alpha: Value,
        mut beta: Value,
        fdepth: i32,
        ply: usize,
        cut_node: bool,
    ) -> ScoutScore {
        self.pv[ply].clear();
        if PV {
            self.seldepth = self.seldepth.max(ply);
        }
        self.nodes += 1;
        if self.nodes.is_multiple_of(NODE_CHECK) {
            self.poll();
        }
        if self.stopped() {
            return ScoutScore::plain(0);
        }

        let board = &self.board;
        let us = board.side_to_move();
        let them = us.opponent();
        if board.p4_count(us, Pattern4::AFive) > 0 {
            return ScoutScore::plain(mate_in(ply + 1));
        }
        let opp_fives = board.p4_count(them, Pattern4::AFive);
        if opp_fives >= 2 && (!board.rule().is_caro() || board.caro_five_blocks(them) == [None; 2]) {
            return ScoutScore::plain(mated_in(ply + 2));
        }
        if board.is_full() {
            return ScoutScore::plain(0);
        }
        // Checked before any pruning: Black left only forbidden cells has
        // lost, whatever the evaluation says.
        if us == Color::Black && self.board.black_out_of_moves() {
            return ScoutScore::plain(mated_in(ply + 1));
        }
        let board = &self.board;
        if ply >= MAX_PLY - 8 {
            return ScoutScore::plain(eval::evaluate(board));
        }
        alpha = alpha.max(mated_in(ply));
        beta = beta.min(mate_in(ply + 1));
        if alpha >= beta {
            return ScoutScore::plain(alpha);
        }
        // An open three of the opponent at the horizon: search the defences
        // instead of standing pat in quiescence (unless threat_horizon is 0:
        // Rapfi leaves the open three to the evaluation).
        let fdepth = if fdepth <= 0
            && self.p.threat_horizon != 0
            && opp_fives == 0
            && board.p4_count(them, Pattern4::BFlex4) > 0
            && ply < self.extension_limit()
        {
            PLY
        } else {
            fdepth
        };
        if fdepth <= 0 {
            return ScoutScore::plain(self.qsearch(alpha, beta, ply, 0));
        }
        let depth = (fdepth / PLY).max(1);

        let key = board.hash();
        let excluded = self.excluded[ply];
        let tte = self.shared.tt.probe(key);
        let tt_move = tte.and_then(|e| e.best_move).filter(|&m| board.is_empty(m));
        // On the principal variation now or when last stored (Rapfi's and
        // Stockfish's ttPv): such nodes are reduced less.
        let tt_pv = PV || tte.is_some_and(|e| e.is_pv);
        if !PV
            && excluded == Pos::NONE
            && let Some(e) = tte
            && e.depth >= depth
        {
            let v = value_from_tt(e.value, ply);
            let fits = match e.bound {
                Bound::Exact => true,
                Bound::Lower => v >= beta,
                Bound::Upper => v <= alpha,
                Bound::None => false,
            };
            if fits {
                if self.p.tt_move_history != 0
                    && let Some(m) = tt_move
                    && opp_fives == 0
                    && board.p4_count(them, Pattern4::BFlex4) == 0
                    && board.p4(m, us) < Pattern4::HFlex3
                {
                    let bonus = self.history_bonus(depth);
                    self.history_update(us as usize, m, if v >= beta { bonus } else { -bonus });
                }
                return ScoutScore::plain(v);
            }
        }

        let mut in_threat = opp_fives > 0 || board.p4_count(them, Pattern4::BFlex4) > 0;
        if self.p.renju_forbidden_four != 0 && opp_fives == 0 && board.rule() == Rule::Renju {
            if us == Color::White {
                if self.white_forbidden_four() {
                    return ScoutScore::plain(mate_in(ply + 3));
                }
            } else if self.p.renju_forbidden_four >= 2 && !in_threat && self.white_forbidden_four() {
                in_threat = true;
            }
        }
        let board = &self.board;
        if opp_fives == 0
            && board.p4_count(us, Pattern4::BFlex4) > 0
            && board.p4_count_at_least(them, Pattern4::EBlock4) == 0
        {
            return ScoutScore::plain(mate_in(ply + 3));
        }
        if self.p.quick_win != 0 && opp_fives == 0 && self.wins_in_five(us, them) {
            return ScoutScore::plain(mate_in(ply + 5));
        }
        let board = &self.board;

        let static_eval = if in_threat {
            -INFINITE
        } else {
            tte.map(|e| e.eval).unwrap_or_else(|| eval::evaluate(board))
        };
        // Kept for the table and the null move when tt_eval changes it.
        let raw_eval = static_eval;
        self.evals[ply] = if in_threat && self.p.threat_eval != 0 {
            match ply.checked_sub(1).map(|p| self.evals[p]) {
                Some(parent) if parent.abs() < INFINITE => -parent,
                _ => 0,
            }
        } else {
            static_eval
        };
        let improving = !in_threat && ply >= 2 && static_eval > self.evals[ply - 2];

        // Rapfi's better estimate: the table value when its bound says the
        // position is at least (or at most) that.
        let static_eval = match tte {
            Some(e) if self.p.tt_eval != 0 && !in_threat && excluded == Pos::NONE => {
                let v = value_from_tt(e.value, ply);
                let fits = match e.bound {
                    Bound::Exact => true,
                    Bound::Lower => v > static_eval,
                    Bound::Upper => v < static_eval,
                    Bound::None => false,
                };
                if fits && v.abs() < MATE_BOUND { v } else { static_eval }
            }
            _ => static_eval,
        };
        if !PV && !in_threat && excluded == Pos::NONE && static_eval.abs() < MATE_BOUND {
            // Reverse futility: far above beta with shallow depth left (not
            // when beta is a loss: any evaluation clears it, as Rapfi
            // guards).
            let p = &self.p;
            if depth <= p.rfp_depth && beta > -MATE_BOUND {
                let reduced_eval = static_eval - p.rfp_margin(depth, improving, cut_node && tte.is_none());
                if reduced_eval >= beta {
                    return ScoutScore {
                        value: static_eval,
                        guarded: reduced_eval,
                    };
                }
            }
            // Razoring: far below alpha, and no forcing win changes that.
            if depth <= p.razor_depth && static_eval + p.razor_margin(depth) <= alpha {
                let v = self.qsearch(alpha, alpha + 1, ply, 0);
                if v <= alpha || self.p.razor_verify == 0 {
                    return ScoutScore::plain(v);
                }
            }
            // Null move: far above beta even if the opponent moves twice,
            // as in Rapfi. Gomoku has no zugzwang, and a win the opponent
            // has by fours is found in the reduced search.
            let p = self.p;
            let margin = (p.nmp_margin_base - p.nmp_margin_slope * depth).max(p.nmp_margin_min);
            if depth >= p.nmp_depth
                && beta.abs() < MATE_BOUND
                && raw_eval >= beta + margin
                && static_eval >= beta
                && self.board.stone_of(them, 0).is_some()
            {
                let r = if p.nmp_frac != 0 {
                    p.nmp_reduction_base + p.nmp_reduction_scale * fdepth / PLY
                } else {
                    (p.nmp_reduction_base + p.nmp_reduction_scale * depth) / 100 * PLY
                };
                self.move_p4[ply] = Pattern4::None;
                self.double_ext[ply + 1] = self.double_ext[ply];
                self.board.pass();
                let v = -self.search::<false>(-beta, -beta + 1, fdepth - r, ply + 1, !cut_node);
                self.board.undo_pass();
                if v >= beta && !self.stopped() {
                    return ScoutScore::plain(if v >= MATE_BOUND { beta } else { v });
                }
            }
            // ProbCut: an attack of ours that a shallower search finds well
            // above beta.
            let probe_beta = beta + p.probcut_margin;
            if depth >= p.probcut_depth && probe_beta < MATE_BOUND && beta.abs() < MATE_BOUND {
                let mut list = std::mem::take(&mut self.lists[ply]);
                if let Gen::Moves { forced: false } = movegen::generate(&mut self.board, &mut list) {
                    let board = &self.board;
                    list.retain(|m| board.p4(m.pos, us) >= Pattern4::HFlex3);
                    list.sort_unstable_by_key(|m| std::cmp::Reverse(m.score));
                    list.truncate(p.probcut_moves.max(0) as usize);
                    let shallow = (depth - 1 - p.probcut_reduction).max(0);
                    for m in list.iter() {
                        self.move_p4[ply] = self.board.p4(m.pos, us);
                        self.double_ext[ply + 1] = self.double_ext[ply];
                        self.board.play(m.pos);
                        let v = -self.search::<false>(-probe_beta, -probe_beta + 1, shallow * PLY, ply + 1, !cut_node);
                        self.board.undo();
                        if self.stopped() {
                            break;
                        }
                        if v >= probe_beta {
                            self.lists[ply] = list;
                            return ScoutScore::plain(v.min(MATE_BOUND - 1));
                        }
                    }
                }
                self.lists[ply] = list;
            }
        }

        // Internal iterative reduction: no move to try first, search less.
        let (mut fdepth, mut depth) = if self.p.iir_rapfi != 0 {
            // Rapfi's: on the PV only, fractional, and also when the table
            // move comes from a much shallower search.
            let cut = match tte {
                _ if !PV => 0,
                Some(e) if tt_move.is_some() => {
                    if depth > 1 {
                        ((fdepth - e.depth * PLY) * 19 / 100).clamp(0, 360)
                    } else {
                        0
                    }
                }
                _ => 45,
            };
            // Nothing left: quiescence, as Rapfi's VCF search.
            if fdepth - cut <= 0 {
                return ScoutScore::plain(self.qsearch(alpha, beta, ply, 0));
            }
            (fdepth - cut, ((fdepth - cut) / PLY).max(1))
        } else {
            let iir_depth = if (PV || cut_node) && depth >= self.p.iir_depth && tt_move.is_none() {
                (depth - self.p.iir_reduction).max(1)
            } else {
                depth
            };
            (fdepth - (depth - iir_depth) * PLY, iir_depth)
        };

        let mut list = std::mem::take(&mut self.lists[ply]);
        let kind = movegen::generate(&mut self.board, &mut list);
        let forced = match kind {
            Gen::Win(_) => {
                self.lists[ply] = list;
                return ScoutScore::plain(mate_in(ply + 1));
            }
            Gen::Lost(plies) => {
                self.lists[ply] = list;
                return ScoutScore::plain(mated_in(ply + plies as usize));
            }
            Gen::Moves { forced } => forced,
        };
        if list.is_empty() {
            // Only forbidden cells are left for Black (a full board was
            // scored above): it must play one and loses, as the Gomocup
            // judge and Rapfi score it.
            self.lists[ply] = list;
            return ScoutScore::plain(mated_in(ply + 1));
        }
        self.score_moves(&mut list, ply, tt_move);
        // On long lists the first move often cuts off or exhausts the
        // move-count limit. Exclusion still needs the original sorted order.
        let leader = if list.len() >= 32 && excluded == Pos::NONE {
            unique_leader(&list)
        } else {
            None
        };
        if leader.is_none() {
            list.sort_unstable_by_key(|m| std::cmp::Reverse(m.score));
        }
        if excluded != Pos::NONE {
            list.retain(|m| m.pos != excluded);
            if list.is_empty() {
                // Nothing but the excluded move: it is singular.
                self.lists[ply] = list;
                return ScoutScore::plain(alpha);
            }
        }

        let original_alpha = alpha;
        let single_reply = list.len() == 1;
        let mut best = -INFINITE;
        let mut guarded = -INFINITE;
        let mut best_move = None;
        let mut quiets = [Pos::NONE; 32];
        let mut quiet_count = 0;
        let mut attacks = [Pos::NONE; 16];
        let mut attack_count = 0;
        // Rapfi's move-count pruning: the limit grows as depth^1.3, so it
        // keeps pruning at every depth, not only near the leaves.
        // Less than a ply left: Rapfi's move count limit is 0 there (its
        // table starts at depth 0), so only the first move is searched.
        let lmp_limit = if fdepth < PLY && self.p.subply_lmp != 0 {
            0
        } else {
            self.p.lmp_limit(depth, improving, in_threat)
        };
        // Fail-high reduction: a cut node whose static evaluation is far
        // above beta will most likely fail high anyway, so quiet moves are
        // searched a ply shallower.
        let distract_self = if self.board.rule() == Rule::Renju {
            self.p.distract_own_renju
        } else {
            self.p.distract_own
        };
        let distract_opponent = self.p.distract_opponent;
        let likely_fail_high = !PV && cut_node && !in_threat && static_eval >= beta + self.p.fail_high_margin * depth;

        let mut prefix = None;
        for index in 0..list.len() {
            let move_count = index as i32 + 1;
            // Outside a threat the limit applies to every remaining move.
            // In a lost line keep looking until we find a way out.
            if !in_threat && best > -MATE_BOUND && move_count > lmp_limit {
                break;
            }
            let m = if index == 0
                && let Some(first) = leader
            {
                first
            } else {
                if index == 1 && leader.is_some() {
                    prefix = Some(leading_moves(&list));
                }
                if let Some(top) = &prefix {
                    if index < 4 && top[index].score > top[index + 1].score {
                        top[index]
                    } else {
                        list.sort_unstable_by_key(|m| std::cmp::Reverse(m.score));
                        prefix = None;
                        list[index]
                    }
                } else {
                    list[index]
                }
            };
            let pos = m.pos;
            let is_attack = self.board.p4(pos, us) >= Pattern4::HFlex3;
            let defends = self.board.p4(pos, them) >= Pattern4::HFlex3;
            let tactical = forced || is_attack || defends;
            // Our fours are reduced too unless lmr_four is 0, as Rapfi reduces
            // every move. Continued attacks have a separate adjustment.
            // Defences against an open three or a four-three are reduced
            // too, as in Rapfi; only the block of a five never is.
            // Against an open three, a move that blocks nothing (a plain
            // counter-four) is reduced too, more when far from the last
            // moves: Rapfi's useless-defence reduction.
            let useless = in_threat
                && opp_fives == 0
                && self.board.p4(pos, them) < Pattern4::EBlock4
                && self.board.p4(pos, us) < Pattern4::BFlex4;
            let four =
                opp_fives > 0 || (self.p.lmr_four == 0 && self.board.p4(pos, us) >= Pattern4::EBlock4 && !useless);

            // Under threat a later four can still be exempt from the limit.
            if in_threat
                && self.p.lmp_threat != 0
                && opp_fives == 0
                && best > -MATE_BOUND
                && move_count > lmp_limit
                && (self.board.p4(pos, us) as i32) < self.p.lmp_threat_keep
                && !keep_boundary_block(
                    self.board.rule(),
                    depth,
                    move_count,
                    lmp_limit,
                    self.board.p4(pos, them),
                )
            {
                continue;
            }
            if in_threat
                && opp_fives == 0
                && depth <= self.p.threat_four_depth
                && best > -MATE_BOUND
                && self.board.p4(pos, them) < Pattern4::EBlock4
                && (self.board.p4(pos, us) as i32) < self.p.threat_four_keep
            {
                continue;
            }
            if depth <= self.p.trivial_depth
                && best > -MATE_BOUND
                && self.board.p4(pos, us) == Pattern4::None
                && self.board.p4(pos, them) == Pattern4::None
            {
                continue;
            }
            // Rapfi: against an open four, near the leaves, a move that does
            // not block it and is far from both last moves only delays.
            if in_threat
                && depth <= self.p.distract_depth
                && best > -MATE_BOUND
                && self.board.p4(pos, them) < Pattern4::EBlock4
                && self
                    .board
                    .stone_of(them, 0)
                    .is_some_and(|m| chebyshev(pos, m) > distract_opponent)
                && self
                    .board
                    .stone_of(us, 0)
                    .is_some_and(|m| chebyshev(pos, m) > distract_self)
            {
                continue;
            }
            if !PV && !in_threat && !tactical && best > -MATE_BOUND && move_count > 1 {
                // Futility pruning of quiet moves near the leaves.
                let p = &self.p;
                if depth <= p.futility_depth && static_eval + p.futility_margin(depth, m.score) <= alpha {
                    continue;
                }
            }

            let mut extension = (single_reply && ply < self.extension_limit()) as i32;
            let mut singular_tried = false;
            // Rapfi's singular extension: if every other move fails low
            // against a margin below the table value, the table move is the
            // only good one and is extended (two plies when far below, off
            // the PV). If another move fails high above beta too, cut
            // (multi-cut); if only the table value is above beta, reduce.
            if extension == 0
                && depth >= self.p.se_depth
                && Some(pos) == tt_move
                && excluded == Pos::NONE
                && ply < self.extension_limit()
                && let Some(e) = tte
                && e.depth >= depth - self.p.se_tt_depth
                && e.bound != Bound::Upper
                && e.value.abs() < MATE_BOUND
            {
                singular_tried = true;
                let former_pv = (!PV && tt_pv) as i32;
                let tt_value = value_from_tt(e.value, ply);
                let singular_beta = tt_value - depth * (self.p.se_margin + self.p.se_former_pv * former_pv) / 100;
                let singular_depth = depth - (depth * self.p.se_reduction / 100 - former_pv);
                self.excluded[ply] = pos;
                let v = self.search::<false>(singular_beta - 1, singular_beta, singular_depth * PLY, ply, cut_node);
                self.excluded[ply] = Pos::NONE;
                if self.stopped() {
                    self.lists[ply] = list;
                    return ScoutScore::plain(0);
                }
                if v < singular_beta {
                    let double_margin =
                        self.p.se_double_base - (depth * self.p.se_double_scale / 100).min(self.p.se_double_cap);
                    extension =
                        if !PV && v < singular_beta - double_margin && self.double_ext[ply] < self.p.se_double_max {
                            2
                        } else {
                            1
                        };
                } else if singular_beta >= beta {
                    self.lists[ply] = list;
                    return ScoutScore::plain(singular_beta);
                } else if tt_value >= beta {
                    extension = -1;
                }
            }
            if ply + 1 < self.double_ext.len() {
                self.double_ext[ply + 1] = self.double_ext[ply] + (extension - 1).max(0);
            }
            let fail_high_reduction =
                (likely_fail_high && self.board.p4(pos, us) < Pattern4::EBlock4) as i32 * self.p.fail_high_reduction;
            // Fractional extensions, as in Rapfi: a single reply, and the
            // table move when it was not tested for singularity (more if it
            // is a four near our last move).
            let mut extension = extension * PLY;
            if single_reply && extension == PLY {
                extension = self.p.ext_single;
            } else if extension == 0 && !singular_tried && Some(pos) == tt_move && ply < self.extension_limit() {
                extension = if PV { self.p.ext_tt_pv } else { self.p.ext_tt };
                if self.board.p4(pos, us) >= Pattern4::EBlock4
                    && let Some(last) = self.board.stone_of(us, 0)
                {
                    let distance = chebyshev(pos, last);
                    if distance <= 4 {
                        extension += self.p.ext_near_four;
                    } else if distance <= 6 {
                        extension += self.p.ext_near_four_far;
                    }
                }
                // At most a ply, as a singular extension.
                extension = extension.min(PLY);
            }
            let new_fdepth = fdepth - PLY + extension - fail_high_reduction * PLY;

            self.move_p4[ply] = self.board.p4(pos, us);
            self.shared.tt.prefetch(self.board.hash_after(pos));
            self.board.play(pos);
            let mut v;
            if move_count == 1 {
                v = if PV {
                    -self.search_scored::<true>(-beta, -alpha, new_fdepth, ply + 1, false)
                } else {
                    -self.search_scored::<false>(-alpha - 1, -alpha, new_fdepth, ply + 1, !cut_node)
                };
            } else {
                let mut r = 0;
                if depth >= self.p.lmr_depth && !four {
                    let (d, m) = (depth.min(63) as usize, (move_count as usize).min(63));
                    let killer = self.p.lmr_killer_cut != 0
                        && !in_threat
                        && self.killers[ply].contains(&pos)
                        && self.board.p4(pos, us) < Pattern4::HFlex3;
                    let continuous = self.p.lmr_continuous != 0
                        && !in_threat
                        && ply >= 2
                        && self.move_p4[ply - 2] >= Pattern4::HFlex3
                        && {
                            let p4 = self.move_p4[ply];
                            // Played already: our previous stone is one back.
                            let near = self.board.stone_of(us, 1).is_some_and(|m| chebyshev(pos, m) <= 4);
                            p4 >= Pattern4::HFlex3 || near && p4 >= Pattern4::JFlex2x2
                        };
                    let far = if useless {
                        useless_far(&self.board, pos, self.p.useless_distance)
                    } else {
                        (false, false)
                    };
                    r = self.p.lmr(&LateMove {
                        table: reductions(self.board.rule())[d][m] as i32,
                        table_frac: reductions_frac(self.board.rule())[d][m],
                        cut_node,
                        killer,
                        tt_pv,
                        improving,
                        stat: self.history[us as usize][pos.index()] * self.p.lmr_quiet_weight / 1024
                            + self.attack_history[us as usize][pos.index()] * self.p.lmr_attack_weight / 1024,
                        threat: forced || is_attack,
                        continuous,
                        dual_threat: is_attack && defends && !in_threat && self.board.rule() == Rule::Freestyle,
                        far,
                        new_fdepth,
                    });
                }
                v = -self.search_scored::<false>(-alpha - 1, -alpha, new_fdepth - r, ply + 1, true);
                if v.value > alpha && r > 0 {
                    let full = self.p.lmr_research(
                        v.value - alpha,
                        v.value - best,
                        r,
                        new_fdepth,
                        ply < self.extension_limit(),
                    );
                    if full > new_fdepth - r {
                        v = -self.search_scored::<false>(-alpha - 1, -alpha, full, ply + 1, !cut_node);
                    }
                }
                // A scout can beat alpha without its conservative bound
                // reaching beta. Confirm that move with the full PV window.
                if PV && v.needs_pv(self.board.rule(), alpha, beta) {
                    v = -self.search_scored::<true>(-beta, -alpha, new_fdepth, ply + 1, false);
                }
            }
            self.board.undo();
            if self.stopped() {
                self.lists[ply] = list;
                return ScoutScore::plain(0);
            }

            if !PV {
                guarded = guarded.max(v.guarded);
            }
            let v = v.value;
            if v > best {
                best = v;
                if v > alpha {
                    best_move = Some(pos);
                    if PV {
                        self.update_pv(ply, pos);
                    }
                    if v >= beta {
                        // Not after a four: the reply was forced.
                        if let Some(last) = self.board.stone_of(them, 0)
                            && self.board.p4_count(them, Pattern4::AFive) == 0
                        {
                            self.counters[them as usize][last.index()] = (pos, self.board.p4(pos, us));
                        }
                        let attack = self.board.p4(pos, us) >= Pattern4::HFlex3;
                        let bonus = self.history_bonus(depth);
                        if attack {
                            self.attack_history_update(us as usize, pos, bonus);
                            for &q in &attacks[..attack_count] {
                                self.attack_history_update(us as usize, q, -bonus);
                            }
                        } else if !in_threat {
                            // Blocks and defences against a four-three learn
                            // history too, as in Rapfi; killers stay quiet
                            // moves only.
                            self.history_update(us as usize, pos, bonus);
                            for &q in &quiets[..quiet_count] {
                                self.history_update(us as usize, q, -bonus);
                            }
                            if self.p.history_attack_malus != 0 {
                                for &q in &attacks[..attack_count] {
                                    self.attack_history_update(us as usize, q, -bonus);
                                }
                            }
                            if !tactical && self.killers[ply][0] != pos {
                                self.killers[ply] = [pos, self.killers[ply][0]];
                            }
                        }
                        break;
                    }
                    alpha = v;
                    // Once a move has raised alpha, the rest are searched a
                    // ply shallower, as in Rapfi.
                    if depth > self.p.alpha_reduce_min && depth < self.p.alpha_reduce_max && v.abs() < MATE_BOUND {
                        depth -= 1;
                        fdepth -= PLY;
                    }
                }
            }
            if !in_threat && self.board.p4(pos, us) < Pattern4::HFlex3 && quiet_count < quiets.len() {
                quiets[quiet_count] = pos;
                quiet_count += 1;
            }
            if self.board.p4(pos, us) >= Pattern4::HFlex3 && attack_count < attacks.len() {
                attacks[attack_count] = pos;
                attack_count += 1;
            }
        }
        self.lists[ply] = list;

        let bound = if best >= beta {
            Bound::Lower
        } else if PV && best > original_alpha {
            Bound::Exact
        } else {
            Bound::Upper
        };
        if excluded != Pos::NONE {
            return ScoutScore::plain(best);
        }
        self.shared.tt.store(
            key,
            TtEntry {
                best_move,
                value: value_to_tt(best, ply),
                eval: if in_threat { 0 } else { raw_eval },
                depth,
                bound,
                is_pv: tt_pv,
            },
        );
        ScoutScore {
            value: best,
            guarded: if PV { best } else { guarded },
        }
    }

    /// Threat-space quiescence. The side to move blocks the opponent's four
    /// if there is one; otherwise it may stand pat or play a four of its own.
    /// Rapfi's static wins in five plies, for a side with no five against
    /// it: a double open three when the opponent has no four or open-four
    /// point to interrupt it, or a four-three whose forced block makes no
    /// four. Black's in Renju are left to the search, where a follow-up four
    /// may be forbidden.
    /// Under renju, whether White has a four to make whose only block is a
    /// cell where Black may not play: White then wins in three plies, as
    /// Black has no five (callers check). Only fours with a cell marked
    /// forbidden for Black within reach on some line are tried; a White
    /// stone can unmark one but never mark one.
    fn white_forbidden_four(&mut self) -> bool {
        let board = &self.board;
        let white = Color::White;
        if board.rule() != Rule::Renju
            || board.p4_count(Color::Black, Pattern4::Forbidden) == 0
            || board.p4_count_at_least(white, Pattern4::EBlock4) == board.p4_count_at_least(white, Pattern4::BFlex4)
        {
            return false;
        }
        let mut cells = [Pos::NONE; 16];
        let mut n = 0;
        for pos in board.candidates() {
            let p4 = board.p4(pos, white);
            if p4 < Pattern4::EBlock4 || p4 >= Pattern4::BFlex4 || n == cells.len() {
                continue;
            }
            let near_forbidden = (0..4).any(|dir| {
                (-4..=4isize).any(|k| {
                    k != 0
                        && board
                            .step(pos, dir, k)
                            .is_some_and(|q| board.is_empty(q) && board.p4(q, Color::Black) == Pattern4::Forbidden)
                })
            });
            if near_forbidden {
                cells[n] = pos;
                n += 1;
            }
        }
        let passed = self.board.side_to_move() != white;
        if passed {
            self.board.pass();
        }
        let mut found = false;
        for &pos in &cells[..n] {
            self.board.play(pos);
            found = self.board.p4_count(white, Pattern4::AFive) == 1
                && self.board.five_point(white).is_some_and(|block| {
                    self.board.p4(block, Color::Black) == Pattern4::Forbidden && self.board.is_forbidden(block)
                });
            self.board.undo();
            if found {
                break;
            }
        }
        if passed {
            self.board.undo_pass();
        }
        found
    }

    fn wins_in_five(&mut self, us: Color, them: Color) -> bool {
        let board = &self.board;
        let renju = board.rule() == Rule::Renju;
        let rapfi = self.p.quick_win >= 2;
        if renju && us == Color::Black && !rapfi {
            return false;
        }
        // A forced block can itself make two fours. Those moves are
        // counted only as BFlex4, even when there is no single four.
        let counter_fours = board.p4_count_at_least(them, Pattern4::EBlock4);
        // White can occupy one of a black double four's winning points.
        // The other four then becomes a legal reply at a previously
        // forbidden point. Check the position after the attack in that case.
        let check_black = renju && them == Color::Black && board.p4_count(them, Pattern4::Forbidden) != 0;
        let four_threes = board.p4_count(us, Pattern4::CBlock4Flex3) as usize;
        if counter_fours == 0
            && board.p4_count(us, Pattern4::FFlex3x2) > 0
            && (!check_black || self.unopposed_white_double_three())
        {
            return true;
        }
        if four_threes == 0 {
            return false;
        }
        // Black's four-three must be checked: its three may not open.
        if counter_fours == 0 && !check_black && !(rapfi && renju && us == Color::Black) {
            return true;
        }
        let board = &self.board;
        let mut cells = [Pos::NONE; 8];
        let mut n = 0;
        for pos in board.candidates() {
            if board.p4(pos, us) == Pattern4::CBlock4Flex3 {
                cells[n] = pos;
                n += 1;
                if n == four_threes.min(cells.len()) {
                    break;
                }
            }
        }
        cells[..n].iter().any(|&pos| {
            self.board.play(pos);
            let wins = if self.board.rule().is_caro() {
                // A second defence at the end of the five can make
                // a counter-four even when the gap itself cannot.
                self.board
                    .caro_five_blocks(us)
                    .into_iter()
                    .flatten()
                    .all(|block| self.board.p4(block, them) < Pattern4::EBlock4)
            } else {
                self.board.five_point(us).is_some_and(|block| {
                    let p4 = self.board.p4(block, them);
                    if !renju {
                        return p4 < Pattern4::EBlock4;
                    }
                    self.renju_four_three_wins(us, block, p4)
                })
            };
            self.board.undo();
            wins
        })
    }

    // Keep this rule-specific check out of the shared search loops.
    #[inline(never)]
    fn renju_four_three_wins(&mut self, us: Color, block: Pos, reply: Pattern4) -> bool {
        if reply >= Pattern4::EBlock4
            || us == Color::White && reply == Pattern4::Forbidden && !self.board.is_forbidden(block)
        {
            return false;
        }
        if self.p.quick_win < 2 {
            return true;
        }
        if self.board.p4_count(us, Pattern4::BFlex4) == 0 {
            return false;
        }
        if us == Color::White {
            return true;
        }
        // The attack may free a different black open four by breaking
        // a foul. The forced white block can close it again.
        self.board.play(block);
        let survives = self.board.p4_count(us, Pattern4::BFlex4) > 0;
        self.board.undo();
        survives
    }

    #[cold]
    fn unopposed_white_double_three(&mut self) -> bool {
        if self.board.has_ambiguous_four() {
            return false;
        }
        let attacks: Vec<_> = self
            .board
            .candidates()
            .filter(|&p| self.board.p4(p, Color::White) == Pattern4::FFlex3x2)
            .collect();
        attacks.into_iter().any(|p| {
            self.board.play(p);
            let clear =
                self.board.p4_count_at_least(Color::Black, Pattern4::EBlock4) == 0 && !self.board.has_ambiguous_four();
            self.board.undo();
            clear
        })
    }

    #[inline]
    fn qsearch_block(&mut self, block: Pos, alpha: Value, beta: Value, ply: usize, qply: usize) -> Value {
        self.q_p4[ply] = self.board.p4(block, self.board.side_to_move());
        self.shared.tt.prefetch(self.board.hash_after(block));
        self.board.play(block);
        let v = -self.qsearch(-beta, -alpha, ply + 1, qply + 1);
        self.board.undo();
        v
    }

    // A Caro four may also be blocked by closing the other end of the line.
    // Check for a shared defence before applying the usual ply limit.
    #[inline(never)]
    fn qsearch_caro_defence(&mut self, mut alpha: Value, beta: Value, ply: usize, qply: usize) -> Value {
        let blocks = self.board.caro_five_blocks(self.board.side_to_move().opponent());
        if blocks == [None; 2] {
            return mated_in(ply + 2);
        }
        if ply >= MAX_PLY - 4 {
            return eval::evaluate(&self.board);
        }
        let mut best = -INFINITE;
        for block in blocks.into_iter().flatten() {
            let v = self.qsearch_block(block, alpha, beta, ply, qply);
            if self.stopped() {
                return 0;
            }
            best = best.max(v);
            alpha = alpha.max(v);
            if alpha >= beta {
                break;
            }
        }
        best
    }

    fn qsearch(&mut self, mut alpha: Value, beta: Value, ply: usize, qply: usize) -> Value {
        self.nodes += 1;
        if self.nodes.is_multiple_of(NODE_CHECK) {
            self.poll();
        }
        if self.stopped() {
            return 0;
        }
        self.seldepth = self.seldepth.max(ply);
        let board = &self.board;
        let us = board.side_to_move();
        let them = us.opponent();
        if board.p4_count(us, Pattern4::AFive) > 0 {
            return mate_in(ply + 1);
        }
        let opp_fives = board.p4_count(them, Pattern4::AFive);
        if opp_fives > 0 && board.rule().is_caro() {
            return self.qsearch_caro_defence(alpha, beta, ply, qply);
        }
        if opp_fives >= 2 {
            return mated_in(ply + 2);
        }
        if board.is_full() {
            return 0;
        }
        if us == Color::Black && self.board.black_out_of_moves() {
            return mated_in(ply + 1);
        }
        let board = &self.board;
        if ply >= MAX_PLY - 4 {
            return eval::evaluate(board);
        }

        if opp_fives == 1 {
            // Answer the opponent's four; they then continue their attack.
            let block = board.five_point(them).expect("counted five point");
            if us == Color::Black && self.board.is_forbidden(block) {
                return mated_in(ply + 2);
            }
            return self.qsearch_block(block, alpha, beta, ply, qply);
        }

        if self.p.renju_forbidden_four != 0 && us == Color::White && self.white_forbidden_four() {
            return mate_in(ply + 3);
        }
        let board = &self.board;
        let stand = eval::evaluate(board);
        if stand >= beta {
            return stand;
        }
        if board.p4_count(us, Pattern4::BFlex4) > 0 && board.p4_count_at_least(them, Pattern4::EBlock4) == 0 {
            return mate_in(ply + 3);
        }
        if self.p.quick_win != 0 && self.wins_in_five(us, them) {
            return mate_in(ply + 5);
        }
        let board = &self.board;
        if qply >= self.p.qsearch_plies.max(0) as usize {
            return stand;
        }
        let key = board.hash();
        let tte = self.shared.tt.probe(key);
        // As Rapfi's VCF depth, a ply less every attacker move: an entry
        // made deeper in a line, where fewer fours are tried, does not stand
        // for a search from nearer its start.
        let qdepth = -((qply / 2) as i32);
        if let Some(e) = tte
            && e.depth >= qdepth - self.p.qsearch_tt_slack
        {
            let v = value_from_tt(e.value, ply);
            let fits = match e.bound {
                Bound::Exact => true,
                Bound::Lower => v >= beta,
                Bound::Upper => v <= alpha,
                Bound::None => false,
            };
            if fits {
                return v;
            }
        }
        alpha = alpha.max(stand);
        let original_alpha = alpha;

        let mut list = std::mem::take(&mut self.lists[ply]);
        // Rapfi's quiescent VCF only continues next to the attacker's own
        // last move: within two cells, or four along a line.
        let forbidden_blocks =
            self.p.qsearch_forbidden_fours != 0 && us == Color::White && self.board.rule() == Rule::Renju;
        let last = self.board.stone_of(us, 0);
        let (square, line) = (self.p.qsearch_near_square, self.p.qsearch_near_line);
        // Renju can require a hidden legal four for Black or a distant
        // unblockable four for White. Keep the full generator for both.
        let local = self.board.rule() != Rule::Renju
            && (square, line) == (2, 4)
            && last.is_some_and(|p| movegen::try_local_fours(&self.board, p, &mut list));
        if !local {
            movegen::generate_fours(&mut self.board, &mut list);
            if let Some(last) = last {
                let board = &mut self.board;
                list.retain(|m| {
                    near_last(m.pos, last, square, line) || forbidden_blocks && unblockable_four(board, m.pos)
                });
            }
        }
        // After two fours, plain fours only follow two fours that each made
        // more than a four; otherwise a four must come with more.
        if qply >= self.p.qsearch_plain_fours.max(4) as usize
            && (self.q_p4[ply - 2] < Pattern4::DBlock4Plus || self.q_p4[ply - 4] < Pattern4::DBlock4Plus)
        {
            let board = &mut self.board;
            list.retain(|m| {
                board.p4(m.pos, us) >= Pattern4::DBlock4Plus || forbidden_blocks && unblockable_four(board, m.pos)
            });
        }
        if let Some(tt_move) = tte.and_then(|e| e.best_move)
            && let Some(i) = list.iter().position(|m| m.pos == tt_move)
        {
            list[..=i].rotate_right(1);
        }
        let mut best = stand;
        let mut best_move = None;
        for m in list.iter() {
            self.q_p4[ply] = self.board.p4(m.pos, us);
            self.shared.tt.prefetch(self.board.hash_after(m.pos));
            self.board.play(m.pos);
            let v = -self.qsearch(-beta, -alpha, ply + 1, qply + 1);
            self.board.undo();
            if self.stopped() {
                self.lists[ply] = list;
                return 0;
            }
            if v > best {
                best = v;
                if v > alpha {
                    best_move = Some(m.pos);
                    alpha = v;
                    if v >= beta {
                        break;
                    }
                }
            }
        }
        self.lists[ply] = list;
        let bound = if best >= beta {
            Bound::Lower
        } else if best > original_alpha {
            Bound::Exact
        } else {
            Bound::Upper
        };
        self.shared.tt.store(
            key,
            TtEntry {
                best_move,
                value: value_to_tt(best, ply),
                eval: stand,
                depth: qdepth,
                bound,
                is_pv: false,
            },
        );
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Color;

    fn board_with(moves: &[(usize, usize)]) -> Board {
        let mut board = Board::new(15);
        for &(x, y) in moves {
            board.play(Pos::new(x, y));
        }
        board
    }

    fn best(board: &Board, depth: i32) -> SearchResult {
        Engine::new(16).search(board, &Limits::depth(depth), |_| {})
    }

    /// How the game of `black_left_with_only_forbidden_cells_loses` went on.
    fn moves_after_218() -> Vec<Pos> {
        [(6, 1), (13, 13), (11, 1), (1, 6), (6, 2), (14, 7)]
            .iter()
            .map(|&(x, y)| Pos::new(x, y))
            .collect()
    }

    #[test]
    fn black_left_with_only_forbidden_cells_loses() {
        // A renju game against Rapfi, seven cells from full, Black to move:
        // whatever Black plays, it is soon left only forbidden cells, which
        // lose (a draw would need the board full).
        let moves: Vec<Pos> = "11,5 12,5 12,7 10,4 9,4 10,6 10,7 9,6 8,6 11,7 12,8 11,6 13,6 10,9 7,6 8,7 7,8 6,7 12,9 12,10 7,5 7,7 5,7 6,6 6,4 5,3 5,5 7,3 6,8 5,8 8,4 8,3 9,3 9,9 4,5 6,3 4,3 6,5 10,10 9,8 9,7 10,8 8,10 11,10 12,11 11,9 11,8 7,9 8,9 4,6 2,5 5,2 7,4 5,4 3,4 2,6 3,6 3,5 4,4 4,9 1,4 2,4 1,3 5,1 5,0 1,2 3,10 4,2 3,3 11,12 4,10 3,9 5,9 2,10 2,9 1,8 6,11 11,11 11,13 10,12 13,9 3,11 2,2 1,1 5,13 9,12 8,12 8,11 9,11 8,14 9,13 7,10 6,9 7,2 3,2 10,2 10,3 11,2 9,2 9,1 4,13 4,11 6,0 4,0 6,14 7,13 3,13 2,13 7,11 6,10 5,14 7,14 2,11 1,10 8,1 1,11 1,9 3,12 10,13 12,13 0,12 11,4 12,4 11,3 10,5 6,12 4,12 13,1 12,2 9,14 13,11 10,14 11,14 12,12 13,12 13,5 12,6 0,5 13,14 2,8 8,5 9,5 9,0 10,1 12,1 13,2 11,0 13,4 13,3 0,4 0,6 1,14 5,10 14,5 12,3 12,0 0,10 4,8 3,8 3,7 1,5 4,1 3,1 3,0 0,11 0,13 7,0 8,0 14,9 1,0 14,10 14,11 10,0 14,4 10,11 14,3 14,2 7,12 8,2 1,13 1,12 0,3 14,6 0,7 0,1 0,8 6,13 13,8 2,0 1,7 2,7 14,8 2,14 4,14 0,0 2,3 14,1 0,14 0,2 3,14 2,12 12,14 4,7 8,13 13,10 14,14 5,6 9,10 5,11 13,7 13,0 14,12 7,1 0,9 14,0 14,13 2,1 8,8"
            .split_whitespace()
            .map(|m| {
                let (x, y) = m.split_once(',').unwrap();
                Pos::new(x.parse().unwrap(), y.parse().unwrap())
            })
            .collect();
        let mut board = Board::with_rule(15, Rule::Renju);
        for &m in &moves {
            board.play(m);
        }
        assert_eq!(board.side_to_move(), Color::Black);
        assert!(!board.is_full());
        assert!(best(&board, 12).value <= -MATE_BOUND);
        // Played on, Black ends with empty cells it may not play: at the
        // root it still names one, as lost.
        let mut found = false;
        for &m in &moves_after_218() {
            board.play(m);
            if board.side_to_move() == Color::Black && board.black_out_of_moves() {
                let result = best(&board, 4);
                assert!(result.best_move.is_some_and(|p| board.is_empty(p)));
                assert!(result.value <= -MATE_BOUND);
                found = true;
            }
        }
        assert!(found);
    }

    /// Black's stones then White's, alternately, then Black's last stone:
    /// White to move.
    fn renju_position(black: &[(usize, usize)], white: &[(usize, usize)]) -> Board {
        let mut board = Board::with_rule(15, Rule::Renju);
        for (b, w) in black.iter().zip(white) {
            board.play(Pos::new(b.0, b.1));
            board.play(Pos::new(w.0, w.1));
        }
        let last = black[black.len() - 1];
        board.play(Pos::new(last.0, last.1));
        board
    }

    // H8 would make a straight four and two apparent open threes. Its
    // rising diagonal can only open at E5, itself a double three unless
    // White occupies C5. G8 and L8 are overlines until H8 is played.
    fn renju_counter(c5: bool, h12: bool) -> Board {
        let black = [
            (8, 7),
            (7, 12),
            (9, 7),
            (3, 4),
            (6, 5),
            (11, 4),
            (6, 12),
            (11, 8),
            (4, 2),
            (5, 9),
            (10, 7),
            (6, 9),
            (11, 9),
            (6, 4),
            (11, 5),
            (6, 6),
            (6, 8),
            (11, 6),
            (5, 5),
            (4, 1),
        ];
        let white = [
            (4, 14),
            if c5 { (2, 4) } else { (0, 8) },
            (0, 14),
            (7, 9),
            (5, 1),
            (8, 14),
            (3, 1),
            (7, 8),
            (6, 10),
            (6, 1),
            (9, 9),
            (6, 3),
            (12, 7),
            (11, 3),
            (8, 0),
            (2, 1),
            if h12 { (7, 11) } else { (14, 12) },
            (5, 10),
            (12, 0),
        ];
        renju_position(&black, &white)
    }

    // Black has a single forced block. White's next attack fills one of
    // the two possible fives at a black double-four point. Black can now
    // play there legally and threaten five, refuting the short mate.
    fn played_renju(moves: &str) -> Board {
        let mut b = Board::with_rule(15, Rule::Renju);
        for stone in moves.split_whitespace() {
            let (x, y) = stone.split_once(',').unwrap();
            let p = Pos::new(x.parse().unwrap(), y.parse().unwrap());
            assert!(b.is_legal(p));
            b.play(p);
        }
        b
    }

    #[test]
    fn renju_forced_block_can_close_the_only_black_open_four() {
        // After F11, Black H8 threatens J8. H10 would be a double four.
        // J10 becomes legal, but J8 also closes its vertical four.
        let mut b = played_renju(
            "6,7 1,1 8,7 2,1 10,7 4,1 9,8 1,2 9,10 1,4 9,11 6,6 8,8 6,8 10,10 11,10 12,12 10,11 \
             7,8 8,9 7,6 2,9 3,9 7,4 4,9 6,5 6,9 5,8 14,1 10,8 10,0 9,6 13,4 5,7 4,11",
        );
        let forced = Pos::new(5, 10);
        let attack = Pos::new(7, 7);
        let block = Pos::new(9, 7);
        let other = Pos::new(9, 9);
        assert_eq!(b.five_point(Color::Black), Some(forced));
        let result = best(&b, 12);
        assert_eq!(result.best_move, Some(forced));
        b.play(forced);
        assert_eq!(b.p4(attack, Color::Black), Pattern4::CBlock4Flex3);
        assert!(b.is_forbidden(other));
        let key = b.hash();
        b.play(attack);
        assert_eq!(b.five_point(Color::Black), Some(block));
        assert!(b.is_forbidden(Pos::new(7, 9)));
        assert_eq!(b.p4(other, Color::Black), Pattern4::BFlex4);
        assert_eq!(b.p4_count(Color::Black, Pattern4::BFlex4), 1);
        assert!(b.p4(block, Color::White) < Pattern4::EBlock4);
        b.play(block);
        assert_eq!(b.p4_count(Color::Black, Pattern4::BFlex4), 0);
        b.undo();
        b.undo();
        with_worker(b, |w| {
            assert!(!w.wins_in_five(Color::Black, Color::White));
            assert_eq!(w.board.hash(), key);
        });
        assert!(result.value > mated_in(6), "{result:?}");
    }

    #[test]
    fn renju_four_three_still_wins_if_the_open_four_survives() {
        let b = played_renju("6,7 1,1 8,7 2,1 10,7 4,1 7,6 1,2 7,8 1,4");
        assert_eq!(b.p4(Pos::new(7, 7), Color::Black), Pattern4::CBlock4Flex3);
        let key = b.hash();
        with_worker(b, |w| {
            assert!(w.wins_in_five(Color::Black, Color::White));
            assert_eq!(w.board.hash(), key);
        });
    }

    fn check_revealed_four(moves: &str, forced: Pos, attack: Pos, reply: Pos, kind: Pattern4) {
        let mut b = played_renju(moves);
        assert_eq!(b.five_point(Color::White), Some(forced));
        let result = best(&b, 12);
        assert_eq!(result.best_move, Some(forced));
        assert!(b.is_legal(forced));
        b.play(forced);
        assert_eq!(b.p4(attack, Color::White), kind);
        assert_eq!(b.p4_count_at_least(Color::Black, Pattern4::EBlock4), 0);
        assert!(b.is_forbidden(reply));
        let key = b.hash();
        b.play(attack);
        assert!(b.is_legal(reply));
        assert!(b.p4(reply, Color::Black) >= Pattern4::EBlock4);
        b.play(reply);
        assert!(b.five_point(Color::Black).is_some());
        b.undo();
        b.undo();
        assert!(result.value > mated_in(6), "{result:?}");
        with_worker(b, |w| {
            assert!(!w.wins_in_five(Color::White, Color::Black));
            assert_eq!(w.board.hash(), key);
        });
    }

    #[test]
    fn renju_four_three_can_release_a_black_counter_four() {
        check_revealed_four(
            "7,8 12,11 13,3 12,9 7,5 9,1 13,1 12,4 8,5 8,9 12,0 6,14 14,1 6,13 10,3 3,0 12,6 1,4 11,0 \
             5,11 9,8 4,1 8,6 2,2 10,9 0,0 6,9 14,4 8,2 12,1 10,1 6,5 9,4 6,7 14,2 14,5 5,10 13,7 10,7 \
             8,4 9,3 8,12 9,5 11,4 10,2 4,11 13,4 12,3 14,0 12,5 11,10 13,5",
            Pos::new(12, 2),
            Pos::new(10, 5),
            Pos::new(11, 5),
            Pattern4::CBlock4Flex3,
        );
    }

    #[test]
    fn renju_double_three_can_release_a_black_counter_four() {
        check_revealed_four(
            "0,7 4,2 1,7 14,13 1,1 4,7 6,6 14,1 2,0 0,3 8,5 7,10 3,1 2,5 3,3 6,0 3,7 6,7 2,8 3,10 0,9 \
             7,1 5,7 4,4 1,8 7,6 0,8 0,10 2,3 6,2 3,2 4,9 3,6 7,5 1,2 2,2 7,4 3,5 5,10 1,14 5,2 13,0 \
             4,8 9,6 6,5 6,10 5,1 0,12 0,0 14,0 0,1 14,14 4,0 2,13 2,9 12,1 1,9 13,14 5,8 0,4 2,6 2,12 \
             4,10 7,2 1,4 1,10 2,1 7,0",
            Pos::new(5, 3),
            Pos::new(4, 5),
            Pos::new(3, 4),
            Pattern4::FFlex3x2,
        );
    }

    #[test]
    fn renju_hidden_four_refutes_both_five_ply_shortcuts() {
        let (h8, h11) = (Pos::new(7, 7), Pos::new(7, 10));
        for (h12, kind) in [(true, Pattern4::CBlock4Flex3), (false, Pattern4::FFlex3x2)] {
            let mut b = renju_counter(false, h12);
            assert_eq!(b.p4(h11, Color::White), kind);
            assert_eq!(b.p4(h8, Color::Black), Pattern4::Forbidden);
            assert!(!b.is_forbidden(h8));
            with_worker(b.clone(), |w| {
                assert!(!w.wins_in_five(Color::White, Color::Black));
                assert_eq!(w.board.hash(), b.hash());
            });

            // Even before White's turn, do not report that Black's
            // forced E2 loses within the next six plies.
            b.undo();
            let result = best(&b, 12);
            assert_eq!(result.best_move, Some(Pos::new(4, 1)));
            assert!(result.value > mated_in(6), "{result:?}");
        }
    }

    #[test]
    fn renju_hidden_four_answers_a_double_three() {
        let mut b = renju_counter(false, false);
        b.play(Pos::new(7, 10));
        let h8 = Pos::new(7, 7);
        let mut moves = Vec::new();
        assert!(matches!(
            movegen::generate(&mut b, &mut moves),
            Gen::Moves { forced: true }
        ));
        assert_eq!(moves.iter().filter(|m| m.pos == h8).count(), 1);
        b.play(h8);
        for x in [6, 11] {
            assert_eq!(b.p4(Pos::new(x, 7), Color::Black), Pattern4::AFive);
        }
    }

    #[test]
    fn renju_hidden_four_is_generated_only_when_legal() {
        let h8 = Pos::new(7, 7);
        for c5 in [false, true] {
            let mut b = renju_counter(c5, true);
            b.play(Pos::new(7, 10));
            assert_eq!(b.is_forbidden(h8), c5);
            let mut moves = Vec::new();
            let key = b.hash();
            movegen::generate_fours(&mut b, &mut moves);
            assert_eq!(moves.iter().filter(|m| m.pos == h8).count(), usize::from(!c5));
            assert_eq!(b.hash(), key);
        }
    }

    #[test]
    fn a_four_blocked_only_on_a_forbidden_cell_cannot_be_blocked() {
        // Black's (7, 7) would make two open threes, so Black may not play
        // there; White's (6, 6) makes a four whose only block is (7, 7).
        let white = [(3, 3), (4, 4), (5, 5), (14, 14)];
        let mut board = renju_position(&[(7, 5), (7, 6), (5, 7), (6, 7), (2, 2)], &white);
        assert!(board.is_forbidden(Pos::new(7, 7)));
        assert!(unblockable_four(&mut board, Pos::new(6, 6)));
        // Without Black's horizontal two, (7, 7) is an ordinary block.
        let mut board = renju_position(&[(7, 5), (7, 6), (13, 0), (13, 1), (2, 2)], &white);
        assert!(!board.is_forbidden(Pos::new(7, 7)));
        assert!(!unblockable_four(&mut board, Pos::new(6, 6)));
    }

    /// Run `f` on a worker searching `board`.
    fn with_worker<R>(board: Board, f: impl FnOnce(&mut Worker) -> R) -> R {
        let engine = Engine::new(16);
        let shared = Shared {
            tt: Arc::clone(&engine.tt),
            stop: Arc::clone(&engine.stop),
            nodes: AtomicU64::new(0),
            clock: engine.clock,
            start: (engine.clock)(),
            limits: Limits::depth(1),
            prev_time: (engine.time_reduction, engine.last_value),
            next_time: AtomicU64::new(1f64.to_bits()),
        };
        f(&mut Worker::new(&shared, 0, board))
    }

    #[test]
    fn caro_sealing_a_five_can_win_in_three() {
        for rule in [Rule::Caro, Rule::FreestyleCaro] {
            // Black can close White's gap with (5, 7) or cap the line
            // with (8, 7). Only the latter makes an open four in return.
            // In the second position one block stops two winning points.
            for (x, end, white) in [(8, 2, [3, 4, 6, 7]), (2, 8, [3, 4, 5, 6])] {
                let mut b = Board::with_rule(15, rule);
                for ((bx, by), q) in [(end, 7), (x, 4), (x, 5), (x, 6)].into_iter().zip(white) {
                    b.play(Pos::new(bx, by));
                    b.play(Pos::new(q, 7));
                }
                let reply = Pos::new(x, 7);
                with_worker(b.clone(), |w| {
                    let key = w.board.hash();
                    assert_eq!(w.qsearch(-INFINITE, INFINITE, 1, 0), mate_in(4));
                    assert_eq!(w.search::<true>(-INFINITE, INFINITE, PLY, 1, false), mate_in(4));
                    assert_eq!(w.board.hash(), key);
                });
                let result = best(&b, 1);
                assert_eq!(result.best_move, Some(reply));
                assert_eq!(result.value, mate_in(3));
            }
        }
    }

    #[test]
    fn caro_four_three_fails_to_an_end_cap_counter() {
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
                (0, 2),
            ] {
                b.play(Pos::new(x, y));
            }
            // White's (7, 7) is answered by Black's (8, 7), both
            // closing the row and winning on the column.
            assert_eq!(b.p4(Pos::new(7, 7), Color::White), Pattern4::CBlock4Flex3);
            with_worker(b, |w| {
                assert!(!w.wins_in_five(Color::White, Color::Black));
            });
        }
    }

    #[test]
    fn white_four_blocked_only_on_a_forbidden_cell_is_found() {
        // Black's (7, 7) would make two open threes; White's (6, 6) makes
        // a four whose only block is there.
        let white = [(3, 3), (4, 4), (5, 5), (14, 14)];
        let trap = renju_position(&[(7, 5), (7, 6), (5, 7), (6, 7), (2, 2)], &white);
        assert_eq!(trap.side_to_move(), Color::White);
        assert!(with_worker(trap.clone(), |w| w.white_forbidden_four()));
        // With Black to move it is still found (White's, after a pass), and
        // the board is left as it was.
        let mut black_to_move = trap.clone();
        black_to_move.play(Pos::new(0, 14));
        assert_eq!(black_to_move.side_to_move(), Color::Black);
        let hash = black_to_move.hash();
        assert!(with_worker(black_to_move.clone(), |w| {
            let found = w.white_forbidden_four();
            assert_eq!(w.board.hash(), hash);
            found
        }));
        // An ordinary block is no such four.
        let plain = renju_position(&[(7, 5), (7, 6), (13, 0), (13, 1), (2, 2)], &white);
        assert!(!with_worker(plain, |w| w.white_forbidden_four()));
    }

    #[test]
    fn only_a_unique_high_score_can_skip_sorting() {
        assert_eq!(unique_leader(&[]), None);
        for mut code in 0..3usize.pow(6) {
            let mut list = Vec::new();
            for x in 0..6 {
                let score = [i32::MIN, -1, i32::MAX][code % 3];
                list.push(ScoredMove {
                    pos: Pos::new(x, 0),
                    score,
                });
                code /= 3;
            }
            let leader = unique_leader(&list);
            list.sort_unstable_by_key(|m| std::cmp::Reverse(m.score));
            assert_eq!(leader, (list[0].score > list[1].score).then_some(list[0]));
        }
    }

    #[test]
    fn leading_moves_stop_before_ties_including_at_the_boundary() {
        for mut code in 0..6usize.pow(6) {
            let mut list = Vec::new();
            for x in 0..6 {
                let score = [i32::MIN, -2, -1, 0, 1, i32::MAX][code % 6];
                list.push(ScoredMove {
                    pos: Pos::new(x, 0),
                    score,
                });
                code /= 6;
            }
            let top = leading_moves(&list);
            list.sort_unstable_by_key(|m| std::cmp::Reverse(m.score));
            for i in 0..5 {
                assert_eq!(top[i].score, list[i].score);
            }
            for i in 0..4 {
                if top[i].score == top[i + 1].score {
                    break;
                }
                assert_eq!(top[i], list[i]);
            }
        }
    }

    #[test]
    fn history_gravity_stays_within_its_maximum() {
        // As before for ordinary values.
        let old = |h: i32, b: i32, max: i32| h + b - h * b.abs() / max;
        for (h, b) in [(0, 300), (5000, -1200), (-16000, 13959), (16899, 13959)] {
            assert_eq!(gravity(h, b, 16899), old(h, b, 16899));
        }
        // A bonus beyond the maximum, or a maximum of 0, used to run away
        // and overflow.
        for (bonus, max) in [(13959, 0), (100_000, 1000), (-2_000_000_000, 2_000_000_000)] {
            let mut h = 0;
            for i in 0..100 {
                h = gravity(h, if i % 3 == 0 { -bonus } else { bonus }, max);
                assert!(h.abs() <= max.max(1), "{bonus} {max}: {h}");
            }
        }
    }

    #[test]
    fn only_the_first_extra_freestyle_block_survives_move_count_pruning() {
        for rule in Rule::ALL {
            assert_eq!(
                keep_boundary_block(rule, 2, 3, 2, Pattern4::BFlex4),
                rule == Rule::Freestyle
            );
        }
        assert!(!keep_boundary_block(Rule::Freestyle, 1, 3, 2, Pattern4::BFlex4));
        assert!(!keep_boundary_block(Rule::Freestyle, 3, 4, 2, Pattern4::BFlex4));
        assert!(!keep_boundary_block(Rule::Freestyle, 3, 3, 2, Pattern4::CBlock4Flex3));
    }

    #[test]
    fn confirm_freestyle_scout_cutoffs_that_depend_on_the_futility_margin() {
        let score = ScoutScore {
            value: 77,
            guarded: -11,
        };
        assert!(score.needs_pv(Rule::Freestyle, -22, 77));
        assert!(!score.needs_pv(Rule::Freestyle, -22, -11));
        assert!(!score.needs_pv(Rule::Freestyle, -MATE_BOUND, 77));
        assert!(!ScoutScore::plain(77).needs_pv(Rule::Freestyle, -22, 77));
        assert!(
            !ScoutScore {
                value: MATE_BOUND,
                ..score
            }
            .needs_pv(Rule::Freestyle, -22, 77)
        );
        for rule in [Rule::Standard, Rule::Renju, Rule::Caro, Rule::FreestyleCaro] {
            assert!(!score.needs_pv(rule, -22, 77));
            assert!(score.needs_pv(rule, -22, 78));
        }
        let child = -score;
        assert_eq!((child.value, child.guarded), (-77, 11));
    }

    #[test]
    fn only_freestyle_searches_one_move_below_a_ply() {
        // Standard and renju keep searching as at depth 1 until tested.
        assert_eq!(Params::default().subply_lmp, 1);
        for rule in [Rule::Standard, Rule::Renju] {
            let p = over_rule(RULE_OVERRIDES[rule.index()], "").unwrap();
            assert_eq!(p.subply_lmp, 0, "{rule:?}");
        }
    }

    #[test]
    fn only_freestyle_prunes_by_null_move() {
        // Rapfi prunes by null move from depth 6 in freestyle but only from
        // 15 in standard and 11 in renju; Tengen's margins are freestyle's.
        assert_eq!((Params::default().nmp_depth, Params::default().nmp_frac), (6, 1));
        for rule in [Rule::Standard, Rule::Renju] {
            let p = over_rule(RULE_OVERRIDES[rule.index()], "").unwrap();
            assert_eq!(p.nmp_depth, 99, "{rule:?}");
        }
    }

    #[test]
    fn move_scores_respect_tuned_weights_and_signed_history() {
        let board = board_with(&[(6, 7), (3, 2), (7, 7), (2, 2)]);
        with_worker(board, |w| {
            let us = w.board.side_to_move() as usize;
            let quiet = Pos::new(5, 5);
            let attack = Pos::new(8, 7);
            let tt = Pos::new(5, 7);
            w.killers[0] = [quiet, tt];
            w.counters[w.board.side_to_move().opponent() as usize][Pos::new(2, 2).index()] = (attack, Pattern4::None);
            w.history[us][quiet.index()] = -783;
            w.attack_history[us][attack.index()] = 419;
            let scores = |w: &Worker| {
                let mut list = [quiet, attack, tt].map(|pos| ScoredMove { pos, score: 10 });
                w.score_moves(&mut list, 0, Some(tt));
                list.map(|m| m.score)
            };
            assert_eq!(scores(w), [8, 49, i32::MAX]);
            w.p.killer_bonus = 12;
            assert_eq!(scores(w), [20, 49, i32::MAX]);
            w.p.counter_bonus = -2;
            w.p.history_div = 0;
            w.p.attack_history_div = -1;
            assert_eq!(scores(w), [-761, 427, i32::MAX]);
        });
    }

    #[test]
    fn every_rule_orders_moves_with_rapfis_weights() {
        for rule in [Rule::Freestyle, Rule::Standard, Rule::Renju] {
            let p = over_rule(RULE_OVERRIDES[rule.index()], "").unwrap();
            let w = (p.killer_bonus, p.counter_bonus, p.attack_history_div, p.history_div);
            assert_eq!(w, (0, 38, 210, 391), "{rule:?}");
        }
    }

    #[test]
    fn standard_uses_tengens_iir_and_threat_evaluations() {
        // Standard turns off Rapfi's IIR and threat-node evaluations and
        // keeps every other default.
        let standard = over_rule(RULE_OVERRIDES[Rule::Standard.index()], "").unwrap();
        let defaults = Params::default();
        assert_eq!((defaults.threat_eval, standard.threat_eval), (1, 0));
        assert_eq!((defaults.iir_rapfi, standard.iir_rapfi), (1, 0));
        let reset = over_rule(
            RULE_OVERRIDES[Rule::Standard.index()],
            "threat_eval=1,iir_rapfi=1,subply_lmp=1,border_candidates=1,partial_rapfi=1,nmp_depth=6",
        );
        assert_eq!(reset.unwrap(), defaults);
        let freestyle = over_rule(RULE_OVERRIDES[Rule::Freestyle.index()], "").unwrap();
        assert_eq!(freestyle, defaults);
    }

    #[test]
    fn renju_prunes_by_move_count_less_deep_than_rapfi() {
        // Renju keeps its own tuned margins, Rapfi's move-count base, and a
        // move-count growth with depth tuned against Rapfi.
        let renju = over_rule(RULE_OVERRIDES[Rule::Renju.index()], "").unwrap();
        let defaults = Params::default();
        assert_eq!(renju.lmp_base, defaults.lmp_base);
        assert_eq!((defaults.lmp_power, renju.lmp_power), (130, 139));
        assert_ne!(renju.rfp_margin, defaults.rfp_margin);
        assert_eq!(renju.partial_rapfi, defaults.partial_rapfi);
    }

    #[test]
    fn the_root_evaluation_is_kept_for_improving() {
        // Nodes two plies down compare with the root's evaluation, which
        // was never written (so always 0).
        let mut board = Board::new(15);
        for (x, y) in [(7, 7), (8, 8), (7, 8), (9, 9), (7, 6)] {
            board.play(Pos::new(x, y));
        }
        let expected = eval::evaluate(&board);
        assert_ne!(expected, 0);
        let root = with_worker(board, |w| {
            w.think(&mut |_| {});
            w.evals[0]
        });
        assert_eq!(root, expected);
    }

    #[test]
    fn given_parameters_win_over_a_rules_own() {
        let defaults = Params::default();
        assert_eq!(over_rule("", "").unwrap().lmr_scale, defaults.lmr_scale);
        assert_eq!(over_rule("lmr_scale=90", "").unwrap().lmr_scale, 90);
        let both = over_rule("lmr_scale=90,lmr_base=120", "lmr_scale=110").unwrap();
        assert_eq!((both.lmr_scale, both.lmr_base), (110, 120));
        assert!(over_rule("no_such=1", "").is_err());
        // Every rule's own values parse.
        for text in RULE_OVERRIDES {
            over_rule(text, "").unwrap();
        }
    }

    #[test]
    fn mate_scores_move_with_the_node_that_stores_them() {
        for ply in [0, 1, 7, 40] {
            // A win in 5 plies from the node, stored at `ply`, is a win in
            // 5 plies from wherever the same position is met again.
            for (v, distance) in [(mate_in(ply + 5), 5), (mated_in(ply + 4), 4)] {
                let stored = value_to_tt(v, ply);
                assert_eq!(value_from_tt(stored, ply), v);
                for again in [0, 3, 60] {
                    let back = value_from_tt(stored, again);
                    let expected = if v > 0 {
                        mate_in(again + distance)
                    } else {
                        mated_in(again + distance)
                    };
                    assert_eq!(back, expected, "stored at {ply}, read at {again}");
                }
            }
            // Other scores are stored as they are.
            for v in [0, 1, -1, 500, -500, MATE_BOUND - 1, -(MATE_BOUND - 1)] {
                assert_eq!(value_to_tt(v, ply), v);
                assert_eq!(value_from_tt(v, ply), v);
            }
        }
    }

    /// Late move reduction parameters with a distinct weight (in plies) for
    /// each adjustment, so a crossed wire shows, independent of the tuned
    /// defaults.
    fn lmr_params(extra: &str) -> Params {
        let base = "lmr_frac=0,lmr_min=-100,lmr_cut_node=1,lmr_tt_pv=2,lmr_improving=4,lmr_threat=8,\
lmr_continuous=16,lmr_history=1000,lmr_stat_bias=0,useless_far_opponent=32,useless_far_own=64";
        Params::parse(&format!("{base},{extra}")).unwrap()
    }

    fn late_move() -> LateMove {
        LateMove {
            table: 200,
            table_frac: 20_050,
            new_fdepth: 1000 * PLY,
            ..LateMove::default()
        }
    }

    #[test]
    fn dual_threat_only_softens_reductions_of_two_plies_or_more() {
        let p = lmr_params("");
        let mut m = late_move();
        m.table = 4;
        assert_eq!(p.lmr(&m), 4 * PLY);
        m.dual_threat = true;
        assert_eq!(p.lmr(&m), 3 * PLY);
        m.new_fdepth = 3 * PLY;
        assert_eq!(p.lmr(&m), PLY);
        m.new_fdepth -= 1;
        assert_eq!(p.lmr(&m), 2 * PLY - 1);
        m.new_fdepth = PLY;
        assert_eq!(p.lmr(&m), 0);
    }

    #[test]
    fn lmr_adjustments_point_the_right_way() {
        let p = lmr_params("");
        let plain = p.lmr(&late_move());
        assert_eq!(plain, 200 * PLY);
        let r = |f: &dyn Fn(&mut LateMove)| {
            let mut m = late_move();
            f(&mut m);
            p.lmr(&m) - plain
        };
        // More reduction where the move is less likely to matter, less
        // where it is more likely to; each by its own weight.
        assert_eq!(r(&|m| m.cut_node = true), PLY);
        assert_eq!(r(&|m| m.far = (true, false)), 32 * PLY);
        assert_eq!(r(&|m| m.far = (false, true)), 64 * PLY);
        assert_eq!(r(&|m| m.tt_pv = true), -2 * PLY);
        assert_eq!(r(&|m| m.improving = true), -4 * PLY);
        assert_eq!(r(&|m| m.threat = true), -8 * PLY);
        assert_eq!(r(&|m| m.continuous = true), -16 * PLY);
        // A killer is not reduced more for being at a cut node, and a
        // killer elsewhere is not reduced less.
        assert_eq!(r(&|m| (m.cut_node, m.killer) = (true, true)), 0);
        assert_eq!(r(&|m| m.killer = true), 0);
        // The history statistic, less its bias, in whole units of
        // lmr_history, truncated toward zero.
        assert_eq!(r(&|m| m.stat = 1999), -PLY);
        assert_eq!(r(&|m| m.stat = -1999), PLY);
        let biased = lmr_params("lmr_stat_bias=-600");
        assert_eq!(
            biased.lmr(&LateMove {
                stat: 1499,
                ..late_move()
            }) - plain,
            -2 * PLY
        );
        assert_eq!(
            biased.lmr(&LateMove {
                stat: -1499,
                ..late_move()
            }) - plain,
            0
        );
        // A zero divisor counts as one.
        assert_eq!(
            lmr_params("lmr_history=0").lmr(&LateMove { stat: 3, ..late_move() }) - plain,
            -3 * PLY
        );
    }

    #[test]
    fn lmr_leaves_at_least_one_ply_and_extends_by_at_most_lmr_min() {
        for lmr_min in [50, 0, -50, -100, -300] {
            // Positive values reduce nothing more; extension stops at a ply.
            let floor = lmr_min.clamp(-PLY, 0);
            let p = lmr_params(&format!("lmr_min={lmr_min}"));
            for new_fdepth in [50, PLY, 2 * PLY, 5 * PLY + 50, 20 * PLY] {
                for table in 0..8 {
                    for stat in [-50_000, -2000, 0, 2000, 50_000] {
                        let m = LateMove {
                            table,
                            table_frac: table * PLY,
                            stat,
                            new_fdepth,
                            ..LateMove::default()
                        };
                        let r = p.lmr(&m);
                        assert!(r >= floor, "{r} below {floor}");
                        assert!(
                            r <= (new_fdepth - PLY).max(floor),
                            "{r} leaves less than a ply of {new_fdepth}"
                        );
                    }
                }
            }
        }
        // Less than a ply left: no reduction, or the extension lmr_min allows.
        let short = LateMove {
            table: 3,
            table_frac: 300,
            new_fdepth: 50,
            ..LateMove::default()
        };
        assert_eq!(lmr_params("lmr_min=0").lmr(&short), 0);
        assert_eq!(lmr_params("lmr_min=-100").lmr(&short), -50);
    }

    #[test]
    fn fractional_lmr_keeps_the_table_unrounded() {
        let p = lmr_params("lmr_frac=1,lmr_frac_bias=30");
        let m = LateMove {
            table: 2,
            table_frac: 271,
            tt_pv: true,
            new_fdepth: 10 * PLY,
            ..LateMove::default()
        };
        assert_eq!(p.lmr(&m), 271 - 30 - 2 * PLY);
    }

    #[test]
    fn pruning_margins_follow_their_formulas() {
        let p = Params::parse(
            "rfp_margin=100,rfp_no_tt=30,rfp_offset=2,rfp_improving=50,razor_base=160,razor_margin=110,\
futility_base=120,futility_margin=90,futility_score_cap=400,futility_score_div=4",
        )
        .unwrap();
        // Reverse futility: per ply past the offset, less when improving,
        // less per ply at a cut node without a table entry, never negative.
        assert_eq!(p.rfp_margin(3, false, false), 100);
        assert_eq!(p.rfp_margin(4, false, false), 200);
        assert_eq!(p.rfp_margin(4, true, false), 150);
        assert_eq!(p.rfp_margin(4, false, true), 140);
        assert_eq!(p.rfp_margin(4, true, true), 90);
        assert_eq!(p.rfp_margin(2, true, false), 0);
        for depth in 2..30 {
            assert!(p.rfp_margin(depth + 1, false, false) > p.rfp_margin(depth, false, false));
        }
        // Razoring and futility grow with depth, each by its own weight; a
        // move's ordering score counts up to the cap, divided, truncated
        // toward zero.
        assert_eq!(p.razor_margin(2), 380);
        assert_eq!(p.razor_margin(3), 490);
        assert_eq!(p.futility_margin(2, 100), 120 + 180 + 25);
        assert_eq!(p.futility_margin(3, 100), 120 + 270 + 25);
        assert_eq!(p.futility_margin(2, 10_000), 120 + 180 + 100);
        assert_eq!(p.futility_margin(2, -101), 120 + 180 - 25);
        let no_div = Params::parse("futility_base=0,futility_margin=0,futility_score_div=0").unwrap();
        assert_eq!(no_div.futility_margin(2, 7), 7);
    }

    #[test]
    fn default_late_move_pruning_limit_is_rapfis_table() {
        // Rapfi's FutilityMC: 3 + depth^1.30, rounded down, halved when not
        // improving (search/ab/parameter.h). Tengen prunes past the limit,
        // Rapfi from it on, so Tengen searches one move more.
        let p = Params::default();
        assert_eq!((p.lmp_base, p.lmp_power, p.lmp_shallow_depth), (3, 130, 0));
        for depth in 1..30 {
            let table = 3 + (depth as f64).powf(1.30) as i32;
            assert_eq!(p.lmp_limit(depth, true, false), table, "depth {depth}");
            assert_eq!(p.lmp_limit(depth, false, false), table / 2, "depth {depth}");
        }
    }

    #[test]
    fn late_move_pruning_limit_follows_rapfi() {
        let p = Params::parse("lmp_base=5,lmp_power=138,lmp_shallow_depth=0").unwrap();
        // (5 + depth^1.38) halved, rounding down, when not improving:
        // 10^1.38 = 23.99, 2^1.38 = 2.60.
        assert_eq!(p.lmp_limit(10, true, false), 28);
        assert_eq!(p.lmp_limit(10, false, false), 14);
        assert_eq!(p.lmp_limit(2, true, false), 7);
        assert_eq!(p.lmp_limit(2, false, false), 3);
        assert_eq!(p.lmp_limit(1, false, false), 3);
        assert_eq!(p.lmp_limit(0, true, false), 5);
        for depth in 1..60 {
            assert!(p.lmp_limit(depth + 1, true, false) > p.lmp_limit(depth, true, false));
            assert!(p.lmp_limit(depth, false, false) <= p.lmp_limit(depth, true, false));
        }
        // Negative depth counts as zero.
        let square = Params::parse("lmp_base=5,lmp_power=200").unwrap();
        assert_eq!(square.lmp_limit(-2, true, false), 5);
        // Fewer at shallow depth, at least one, but not against a threat.
        let shallow = Params::parse("lmp_base=5,lmp_power=138,lmp_shallow_depth=2,lmp_shallow_less=1").unwrap();
        assert_eq!(shallow.lmp_limit(2, false, false), 2);
        assert_eq!(shallow.lmp_limit(2, false, true), 3);
        assert_eq!(shallow.lmp_limit(3, false, false), p.lmp_limit(3, false, false));
        let floor = Params::parse("lmp_base=5,lmp_power=138,lmp_shallow_depth=2,lmp_shallow_less=10").unwrap();
        assert_eq!(floor.lmp_limit(2, false, false), 1);
    }

    #[test]
    fn lmr_research_depth_follows_the_margins() {
        let p = Params::parse("lmr_deeper=40,lmr_deeper_slope=10,lmr_deeper2=500,lmr_deeper2_slope=30,lmr_shallower=2")
            .unwrap();
        // Reduced by 2.5 plies from 6: one ply more past 40 + 10 * 2.5 = 65,
        // two past 65 + 500 + 30 * 2.5 = 640.
        let (fdepth, r) = (6 * PLY, 250);
        let research = |over_alpha, over_best, extend| p.lmr_research(over_alpha, over_best, r, fdepth, extend);
        assert_eq!(research(65, 100, true), fdepth);
        assert_eq!(research(66, 100, true), fdepth + PLY);
        assert_eq!(research(640, 700, true), fdepth + PLY);
        assert_eq!(research(641, 700, true), fdepth + 2 * PLY);
        // Not past the extension limit.
        assert_eq!(research(641, 700, false), fdepth);
        // Barely better than the best so far: a ply less (2 per ply of depth).
        assert_eq!(research(5, 11, true), fdepth - PLY);
        assert_eq!(research(5, 12, true), fdepth);
        // Both at once.
        let both = Params::parse("lmr_deeper=40,lmr_deeper_slope=0,lmr_deeper2=0,lmr_shallower=20").unwrap();
        assert_eq!(both.lmr_research(50, 100, r, fdepth, true), fdepth);
        // The second ply switched off on its own, then everything.
        let one = Params::parse("lmr_deeper=40,lmr_deeper_slope=0,lmr_deeper2=0,lmr_shallower=0").unwrap();
        assert_eq!(one.lmr_research(10_000, 10_000, r, fdepth, true), fdepth + PLY);
        let off = Params::parse("lmr_deeper=0,lmr_shallower=0").unwrap();
        assert_eq!(off.lmr_research(10_000, 10_000, r, fdepth, true), fdepth);
    }

    #[test]
    fn every_param_parses_back() {
        let text = Params::default().to_text();
        assert_eq!(Params::parse(&text), Ok(Params::default()));
        assert_eq!(text.split(',').count(), Params::default().fields().len());
        let changed = Params::parse("time_optimum=850,tt_age_weight=3").unwrap();
        assert_eq!((changed.time_optimum, changed.tt_age_weight), (850, 3));
        assert!(Params::parse("no_such_param=1").is_err());
    }

    #[test]
    fn rule_values_apply_after_the_defaults_were_read() {
        // Time management reads the defaults before every search; that must
        // not switch the rules' own values off.
        let _ = params();
        let overrides = ["", "rfp_margin=1", "", "", ""];
        assert_eq!(rule_params(Rule::Standard, &overrides).rfp_margin, 1);
        assert_eq!(rule_params(Rule::Freestyle, &overrides), Params::default());
    }

    #[test]
    fn mate_scores_count_moves() {
        assert_eq!(mate_moves(mate_in(1)), Some(1));
        assert_eq!(mate_moves(mate_in(3)), Some(2));
        assert_eq!(mate_moves(mated_in(2)), Some(-1));
        assert_eq!(mate_moves(mated_in(4)), Some(-2));
        assert_eq!(mate_moves(12), None);
    }

    #[test]
    fn renju_white_wins_by_forcing_a_forbidden_block() {
        use crate::Rule;
        use crate::board::tests::position;
        // Black's (8, 7) is a double three. White's four (9..=12, 6..=3)
        // can only be stopped there.
        let black = [(6, 7), (7, 7), (8, 5), (8, 6), (13, 2)];
        let white = [(10, 5), (11, 4), (12, 3)];
        let board = position(Rule::Renju, &black, &white);
        assert_eq!(board.side_to_move(), Color::White);
        let result = best(&board, 2);
        assert_eq!(result.best_move, Some(Pos::new(9, 6)));
        assert_eq!(result.value, mate_in(3));

        let mut after = board.clone();
        after.play(Pos::new(9, 6));
        let mut list = Vec::new();
        assert_eq!(movegen::generate(&mut after, &mut list), Gen::Lost(2));

        // In freestyle the block is a fine move.
        let free = position(Rule::Freestyle, &black, &white);
        assert!(best(&free, 2).value < MATE_BOUND);
    }

    #[test]
    fn renju_black_never_plays_a_forbidden_move() {
        use crate::Rule;
        use crate::board::tests::position;
        // (8, 7) would be Black's double three, the obvious strong move.
        let mut board = position(
            Rule::Renju,
            &[(6, 7), (7, 7), (8, 5), (8, 6)],
            &[(0, 0), (14, 14), (0, 14)],
        );
        board.play(Pos::new(14, 0));
        assert_eq!(board.side_to_move(), Color::Black);
        assert!(board.is_forbidden(Pos::new(8, 7)));
        let result = best(&board, 4);
        let pos = result.best_move.unwrap();
        assert_ne!(pos, Pos::new(8, 7));
        assert!(board.is_legal(pos));
        let mut list = Vec::new();
        movegen::generate(&mut board, &mut list);
        assert!(list.iter().all(|m| m.pos != Pos::new(8, 7)));
    }

    #[test]
    fn renju_black_without_a_legal_move_is_a_draw() {
        use crate::Rule;
        // A self-play game near its end, Black to move. Three cells are
        // empty: (3, 14), and (7, 14) and (11, 14), where Black would make
        // overlines. After (3, 14) and White's reply, Black has no legal
        // move; the search used to score that -INFINITE and never finish.
        const MOVES: &[&str] = &[
            "10,4 7,4 6,4 8,4 7,6 8,5 9,6 8,6 8,7 8,3 8,2 6,5 9,2 10,5 7,2 10,2 9,3 9,5 7,5 11,5 12,5 7,3 6,2 ",
            "5,2 11,4 10,3 11,7 6,0 6,3 12,4 9,7 10,7 9,9 9,8 10,8 8,10 8,9 7,9 5,6 13,5 9,1 5,4 5,3 6,8 5,7 ",
            "11,3 14,6 5,9 7,7 6,7 4,4 3,5 4,3 4,2 7,1 8,0 9,0 9,4 3,3 2,3 6,6 5,5 10,10 8,8 3,9 4,8 8,1 11,2 ",
            "12,1 6,1 12,10 11,9 13,10 11,10 6,10 4,6 7,8 2,5 4,5 5,10 10,12 10,11 11,11 13,9 9,12 11,12 2,6 ",
            "9,13 5,11 10,9 12,9 12,11 13,12 4,10 13,13 12,12 4,9 12,7 11,6 13,6 11,8 1,9 13,14 13,11 3,11 2,8 ",
            "3,7 3,10 3,8 4,11 2,9 4,7 13,8 13,3 13,4 14,3 12,3 14,8 4,12 1,4 3,6 1,10 2,10 3,2 4,1 14,2 10,6 ",
            "14,4 14,0 2,13 6,14 5,13 3,12 2,2 1,2 1,3 2,4 6,12 3,13 2,14 1,8 7,13 2,7 0,9 1,6 0,5 5,14 7,11 ",
            "4,14 7,12 7,10 8,13 6,13 6,11 9,14 8,11 9,11 8,12 8,14 12,2 13,2 14,10 11,13 1,12 14,9 0,4 1,11 4,0 ",
            "3,1 2,0 0,10 2,12 5,0 0,3 0,2 0,1 0,6 14,13 11,1 1,0 14,5 1,1 3,0 14,11 14,12 0,11 0,0 7,0 10,0 ",
            "11,0 12,0 13,0 2,1 5,1 13,1 10,1 14,1 3,4 1,5 12,6 0,7 1,7 13,7 14,7 0,8 5,8 12,8 6,9 9,10 2,11 ",
            "0,12 5,12 0,13 1,13 4,13 10,13 12,14 12,13 14,14 0,14 10,14 1,14 ",
        ];
        let mut board = Board::with_rule(15, Rule::Renju);
        for (x, y) in MOVES.concat().split_whitespace().map(|m| m.split_once(',').unwrap()) {
            board.play(Pos::new(x.parse().unwrap(), y.parse().unwrap()));
        }
        assert_eq!(board.side_to_move(), Color::Black);
        assert!(board.is_forbidden(Pos::new(7, 14)) && board.is_forbidden(Pos::new(11, 14)));
        let result = best(&board, 6);
        assert_eq!(result.best_move, Some(Pos::new(3, 14)));
        assert!(result.value.abs() < INFINITE);
    }

    #[test]
    fn plays_center_on_empty_board() {
        let result = best(&Board::new(15), 3);
        assert_eq!(result.best_move, Some(Pos::new(7, 7)));
    }

    #[test]
    fn takes_an_immediate_five() {
        let board = board_with(&[(3, 7), (3, 0), (4, 7), (5, 0), (5, 7), (14, 14), (6, 7), (14, 12)]);
        let result = best(&board, 4);
        assert!(matches!(result.best_move, Some(p) if p == Pos::new(2, 7) || p == Pos::new(7, 7)));
        assert_eq!(result.value, mate_in(1));
    }

    #[test]
    fn blocks_the_opponents_four() {
        // White four (3..=6, 0) blocked at (2, 0); Black must take (7, 0).
        let board = board_with(&[(2, 0), (3, 0), (7, 7), (4, 0), (9, 9), (5, 0), (11, 11), (6, 0)]);
        assert_eq!(best(&board, 4).best_move, Some(Pos::new(7, 0)));
    }

    #[test]
    fn four_three_counter_at_a_corner_reverses_the_win() {
        for rule in [Rule::Freestyle, Rule::Standard] {
            // Three white stones on each side of a square, with all four
            // corners empty. Black's only four-three is at (9, 9).
            let mut board = Board::with_rule(15, rule);
            for (black, white) in [
                ((1, 4), (0, 0)),
                ((2, 4), (5, 6)),
                ((3, 4), (5, 7)),
                ((4, 5), (5, 8)),
                ((4, 9), (6, 5)),
                ((5, 4), (6, 9)),
                ((5, 10), (7, 5)),
                ((6, 6), (7, 9)),
                ((6, 12), (8, 5)),
                ((7, 7), (8, 9)),
                ((7, 11), (9, 6)),
                ((8, 8), (9, 7)),
                ((9, 4), (9, 8)),
                ((9, 10), (10, 10)),
                ((10, 5), (14, 0)),
            ] {
                board.play(Pos::new(black.0, black.1));
                board.play(Pos::new(white.0, white.1));
            }
            board.play(Pos::new(10, 9));

            // White must block at (4, 4). Whichever corner Black takes,
            // White can take the opposite one and win on either side.
            let result = best(&board, 8);
            assert_eq!(result.best_move, Some(Pos::new(4, 4)));
            assert_eq!(result.value, mate_in(5), "{rule:?}");
        }
    }

    #[test]
    fn four_three_counter_can_be_a_legal_renju_open_four() {
        let board = renju_position(
            &[
                (8, 7),
                (6, 4),
                (11, 6),
                (10, 7),
                (6, 9),
                (11, 9),
                (6, 6),
                (9, 7),
                (11, 8),
                (6, 8),
                (11, 4),
                (11, 5),
                (6, 5),
                (7, 12),
            ],
            &[
                (5, 10),
                (7, 8),
                (6, 3),
                (14, 0),
                (8, 13),
                (12, 7),
                (6, 11),
                (0, 7),
                (9, 14),
                (11, 3),
                (7, 9),
                (7, 11),
                (4, 10),
            ],
        );
        // The ends (6, 7) and (11, 7) are overlines now. Blocking White's
        // (7, 10) at (7, 7) turns both into legal exact fives for Black.
        assert_eq!(board.p4(Pos::new(7, 10), Color::White), Pattern4::CBlock4Flex3);
        assert_eq!(board.p4(Pos::new(7, 7), Color::Black), Pattern4::BFlex4);
        with_worker(board, |w| {
            assert!(!w.wins_in_five(Color::White, Color::Black));
        });
    }

    #[test]
    fn four_three_counter_avoids_a_losing_attack() {
        // A search line from a freestyle game. Black can win starting at
        // (5, 9) or (6, 5), but after (6, 4) White wins with (6, 5).
        let mut board = board_with(&[
            (0, 5),
            (0, 7),
            (1, 0),
            (1, 4),
            (3, 4),
            (3, 7),
            (4, 3),
            (4, 7),
            (2, 7),
            (2, 5),
            (3, 6),
            (4, 5),
            (5, 5),
            (5, 4),
            (3, 3),
            (4, 4),
            (4, 8),
            (3, 5),
            (5, 7),
            (3, 9),
            (5, 3),
            (6, 3),
            (6, 8),
            (3, 11),
            (6, 6),
            (3, 8),
            (3, 10),
            (7, 2),
            (8, 1),
            (8, 6),
            (6, 7),
            (6, 9),
            (5, 8),
            (4, 9),
            (8, 8),
            (7, 8),
            (8, 4),
            (7, 5),
        ]);
        let losing = Pos::new(6, 4);
        let result = best(&board, 12);
        assert_ne!(result.best_move, Some(losing));
        assert!(result.value >= MATE_BOUND, "{result:?}");

        board.play(losing);
        let reply = best(&board, 12);
        assert_eq!(reply.best_move, Some(Pos::new(6, 5)));
        assert!(reply.value >= MATE_BOUND, "{reply:?}");
    }

    #[test]
    fn finds_a_four_three() {
        // Black to move: (8, 7) makes the open three on row 7 a four and the
        // column (8, 5), (8, 6) an open three, a winning four-three.
        let board = board_with(&[
            (5, 7),
            (0, 0),
            (6, 7),
            (0, 2),
            (7, 7),
            (0, 14),
            (8, 5),
            (14, 0),
            (8, 6),
            (14, 14),
        ]);
        // Many moves win here (Black even has an open three); the search
        // must prove a win quickly.
        let result = best(&board, 6);
        assert!(result.value >= MATE_BOUND, "{result:?}");
        assert_eq!(board.side_to_move(), Color::Black);
    }

    #[test]
    fn useless_far_measures_from_the_right_stones() {
        // Black (7, 7), White (0, 0), then Black plays (8, 8): the
        // opponent's last stone is far, Black's previous one is near.
        let board = board_with(&[(7, 7), (0, 0), (8, 8)]);
        let pos = Pos::new(8, 8);
        assert_eq!(useless_far(&board, pos, 4), (true, false));
        // White plays (8, 8) next to Black's last stone (7, 7), far from
        // its own previous one (0, 0).
        let board = board_with(&[(0, 14), (0, 0), (7, 7), (8, 8)]);
        assert_eq!(useless_far(&board, pos, 4), (false, true));
        // No stone to measure from counts as far.
        let board = board_with(&[(7, 7)]);
        assert_eq!(useless_far(&board, Pos::new(7, 7), 4), (true, true));
    }

    #[test]
    fn local_vcf_matches_filtering_the_full_move_list() {
        for rule in [Rule::Freestyle, Rule::Standard, Rule::Caro, Rule::FreestyleCaro] {
            check_local_vcf(rule);
        }
    }

    fn check_local_vcf(rule: Rule) {
        use crate::board::CandidateRange;
        let mut full = Vec::new();
        let mut local = Vec::new();
        let mut saw_unique = false;
        for size in [15, 20] {
            for range in CandidateRange::ALL {
                let mut board = Board::with_candidates(size, rule, range);
                let hi = size - 1;
                for (x, y) in [
                    (1, 0),
                    (hi, 1),
                    (2, 0),
                    (hi, 2),
                    (3, 0),
                    (hi, 3),
                    (6, 7),
                    (4, 4),
                    (7, 7),
                    (4, 5),
                    (8, 7),
                    (4, 6),
                ] {
                    board.play(Pos::new(x, y));
                }
                for _ in 0..2 {
                    movegen::generate_fours(&mut board, &mut full);
                    assert!(!full.is_empty());
                    for y in 0..size {
                        for x in 0..size {
                            let last = Pos::new(x, y);
                            let expected: Vec<_> =
                                full.iter().copied().filter(|m| near_last(m.pos, last, 2, 4)).collect();
                            let ok = movegen::try_local_fours(&board, last, &mut local);
                            assert_eq!(ok, !expected.windows(2).any(|m| m[0].score == m[1].score));
                            if ok {
                                saw_unique |= !expected.is_empty();
                                assert_eq!(local, expected);
                            }
                        }
                    }
                    board.undo();
                }
            }
        }
        assert!(saw_unique);
        // The two ends of a symmetric open three score equally.
        let mut board = Board::with_rule(15, rule);
        for (x, y) in [(6, 7), (7, 0), (8, 7), (7, 1), (7, 7), (7, 2)] {
            board.play(Pos::new(x, y));
        }
        assert!(!movegen::try_local_fours(&board, Pos::new(7, 7), &mut local));
    }

    #[test]
    fn finds_vcf_in_quiescence() {
        // Black fours at (8, 7) (White blocks at (9, 7)), then (8, 8) makes a
        // double four. A depth-1 search must see it through the threat search.
        let board = board_with(&[
            (5, 7),
            (4, 7),
            (6, 7),
            (4, 8),
            (7, 7),
            (8, 11),
            (5, 8),
            (0, 0),
            (6, 8),
            (14, 0),
            (7, 8),
            (0, 14),
            (8, 9),
            (14, 14),
            (8, 10),
            (14, 7),
        ]);
        let result = best(&board, 1);
        assert!(result.value >= MATE_BOUND, "{result:?}\n{board}");
    }

    #[test]
    fn deterministic_with_one_thread() {
        let board = board_with(&[(7, 7), (8, 8), (7, 8), (6, 6)]);
        let a = best(&board, 6);
        let b = best(&board, 6);
        assert_eq!(a.best_move, b.best_move);
        assert_eq!(a.value, b.value);
    }

    #[cfg(feature = "threads")]
    #[test]
    fn lazy_smp_finds_the_same_win() {
        let board = board_with(&[
            (5, 7),
            (0, 0),
            (6, 7),
            (0, 2),
            (7, 7),
            (0, 14),
            (8, 5),
            (14, 0),
            (8, 6),
            (14, 14),
        ]);
        let mut engine = Engine::new(16);
        engine.set_threads(2);
        let result = engine.search(&board, &Limits::depth(6), |_| {});
        assert!(result.value >= MATE_BOUND);
    }

    #[test]
    fn short_turns_use_more_time_only_with_an_ample_clock() {
        for (turn, expected) in [(8.0, 4.0), (20.0, 15.0), (100.0, 85.0), (200.0, 170.0), (1000.0, 970.0)] {
            let limits = Limits::for_clock(f64::INFINITY, turn, 200, 25);
            assert_eq!(limits.hard_ms, Some(expected));
            assert!(!limits.dynamic);
        }
        let tight = Limits::for_clock(1400.0, 100.0, 200, 25);
        assert_eq!(tight.hard_ms, Some(70.0));
        assert!(tight.dynamic);
        let no_turn_cap = Limits::for_clock(700.0, 0.0, 200, 25);
        assert_eq!(no_turn_cap.hard_ms, Some(70.0));
    }

    #[test]
    fn respects_the_time_limit() {
        let board = board_with(&[(7, 7), (8, 8), (7, 8), (6, 6), (9, 7)]);
        let mut engine = Engine::new(16);
        let start = default_clock();
        let result = engine.search(&board, &Limits::movetime(200.0), |_| {});
        let elapsed = default_clock() - start;
        assert!(result.best_move.is_some());
        assert!(elapsed < 400.0, "took {elapsed} ms");
    }
}
