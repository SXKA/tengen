//! Print the depth-limited search value of every position in a file.
use tengen_engine::{Board, Engine, Limits, Pos, Rule};
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args[1] != "-" {
        let text = std::fs::read_to_string(&args[1]).unwrap();
        tengen_engine::eval::install(&tengen_engine::eval::Weights::parse(&text).unwrap()).unwrap();
    }
    let depth: i32 = args[2].parse().unwrap();
    if let Ok(t) = std::env::var("TENGEN_PARAMS") {
        tengen_engine::search::set_params(tengen_engine::search::Params::parse(&t).unwrap()).unwrap();
    }
    let mut engine = Engine::new(64);
    for line in std::fs::read_to_string(&args[3]).unwrap().lines() {
        let rule = match std::env::var("TENGEN_RULE").as_deref() {
            Ok("standard") => Rule::Standard,
            Ok("renju") => Rule::Renju,
            _ => Rule::Freestyle,
        };
        let range = std::env::var("TENGEN_CANDIDATES")
            .ok()
            .and_then(|r| tengen_engine::CandidateRange::parse(&r))
            .unwrap_or(tengen_engine::CandidateRange::Square2);
        let mut board = Board::with_candidates(15, rule, range);
        for w in line.split_whitespace() {
            let (x, y) = w.split_once(',').unwrap();
            board.play(Pos::new(x.parse().unwrap(), y.parse().unwrap()));
        }
        engine.clear();
        let r = engine.search(&board, &Limits::depth(depth), |_| {});
        let bm = r.best_move.map_or(-1, |p| (p.x() * 100 + p.y()) as i64);
        println!("{} {} {} {}", r.value, r.nodes, r.depth, bm);
    }
}
