//! Self-play arena: plays two Piskvork brains against each other and stops
//! early with a sequential probability ratio test (SPRT).
//!
//! Games are played in pairs from the same balanced opening with colors
//! swapped, and the test uses pentanomial statistics over the pairs, which
//! removes most of the opening's bias from the result.
//!
//! ```text
//! tengen-arena --new ./new/pbrain-tengen --base ./base/pbrain-tengen \
//!     --games 2000 --concurrency 4 --turn-ms 200 --sprt 0,5
//! ```

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tengen_arena::game::{Searches, Settings, play_game_with_threads};
use tengen_arena::openings::{Rng, book_order, load_book, opening};
use tengen_arena::record::{Outcome, write_game};
use tengen_arena::sprt::{Pentanomial, Sprt};
use tengen_engine::{Engine, Pos, Rule};

/// Command-line settings.
#[derive(Clone, Debug)]
struct Options {
    new: String,
    base: String,
    /// Maximum number of games (rounded up to pairs).
    games: usize,
    concurrency: usize,
    engine_threads: usize,
    size: usize,
    rule: Rule,
    turn_ms: u64,
    match_ms: u64,
    /// Memory each brain may use, in MiB (Piskvork's max_memory).
    memory_mb: u64,
    /// Milliseconds per move for the new brain only (time odds).
    new_turn_ms: Option<u64>,
    /// SPRT bounds in logistic Elo; `None` plays a fixed number of games.
    sprt: Option<(f64, f64)>,
    seed: u64,
    /// The first pair's number: pair `i` plays the opening (and random
    /// seed) of pair `first_pair + i`, so runs sharing a seed can split one
    /// book order without playing an opening twice.
    first_pair: usize,
    /// Append finished games here, one per line, for tuning.
    record: Option<String>,
    /// Play the openings of this book instead of random ones.
    openings: Option<String>,
    /// Deepest iteration for both brains.
    max_depth: Option<u32>,
}

impl Options {
    fn parse() -> Result<Options, String> {
        let mut o = Options {
            new: String::new(),
            base: String::new(),
            games: 1000,
            concurrency: 0,
            engine_threads: 1,
            size: 15,
            rule: Rule::Freestyle,
            turn_ms: 200,
            match_ms: 0,
            memory_mb: 160,
            new_turn_ms: None,
            sprt: None,
            seed: 1,
            first_pair: 0,
            record: None,
            openings: None,
            max_depth: None,
        };
        let mut args = std::env::args().skip(1);
        while let Some(flag) = args.next() {
            let mut value = || args.next().ok_or(format!("{flag} needs a value"));
            let number = |v: String| v.parse::<u64>().map_err(|e| format!("{flag}: {e}"));
            match flag.as_str() {
                "--new" => o.new = value()?,
                "--base" => o.base = value()?,
                "--games" => o.games = number(value()?)? as usize,
                "--concurrency" => o.concurrency = number(value()?)?.max(1) as usize,
                "--engine-threads" => {
                    o.engine_threads = match value()?.as_str() {
                        "1" => 1,
                        "2" => 2,
                        _ => return Err("--engine-threads must be 1 or 2".into()),
                    };
                }
                "--size" => o.size = number(value()?)? as usize,
                "--rule" => {
                    let v = value()?;
                    o.rule = Rule::parse(&v).ok_or(format!("--rule: unknown rule {v}"))?;
                }
                "--turn-ms" => o.turn_ms = number(value()?)?,
                "--match-ms" => o.match_ms = number(value()?)?,
                "--memory-mb" => o.memory_mb = number(value()?)?,
                "--new-turn-ms" => o.new_turn_ms = Some(number(value()?)?),
                "--seed" => o.seed = number(value()?)?,
                "--first-pair" => o.first_pair = number(value()?)? as usize,
                "--record" => o.record = Some(value()?),
                "--openings" => o.openings = Some(value()?),
                "--max-depth" => o.max_depth = Some(number(value()?)? as u32),
                "--sprt" => {
                    let v = value()?;
                    let (a, b) = v.split_once(',').ok_or("--sprt takes elo0,elo1")?;
                    let parse = |s: &str| s.trim().parse::<f64>().map_err(|e| format!("--sprt: {e}"));
                    o.sprt = Some((parse(a)?, parse(b)?));
                }
                "--help" | "-h" => return Err(String::new()),
                _ => return Err(format!("unknown option {flag}")),
            }
        }
        if o.new.is_empty() || o.base.is_empty() {
            return Err("--new and --base are required".into());
        }
        if o.concurrency == 0 {
            let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
            o.concurrency = (cpus / o.engine_threads).max(1);
        }
        Ok(o)
    }
}

const USAGE: &str = "usage: tengen-arena --new BRAIN --base BRAIN [--games N] [--concurrency N]
       [--size 15] [--rule freestyle|standard|renju|caro|freestyle-caro] [--turn-ms 200] [--match-ms 0]
       [--memory-mb 160] [--new-turn-ms MS] [--sprt ELO0,ELO1] [--seed 1] [--first-pair 0] [--record FILE] [--openings FILE]
       [--max-depth N] [--engine-threads 1|2]";

/// Pairs to play before the SPRT may stop the match.
const MIN_PAIRS: u64 = 50;

/// Shared tallies.
struct Tally {
    pairs: Pentanomial,
    wins: u64,
    draws: u64,
    losses: u64,
    errors: Vec<String>,
    done: bool,
    /// How the new and the base brain searched, move by move.
    searches: [Searches; 2],
}

/// One line on how a brain searched: its mean time a move, and the median
/// depth it reported on moves that used most of the turn (instant forced
/// replies and early stops on a proven result left out).
fn search_summary(name: &str, searches: &Searches, turn_ms: u64) -> String {
    let n = searches.moves.len().max(1) as f64;
    let mean_ms = searches.moves.iter().map(|m| m.0).sum::<f64>() / n;
    // Wall time includes protocol and scheduling overhead. Report turns
    // past the nominal cap separately from the arena's timeout forfeits.
    let over = searches.moves.iter().filter(|m| m.0 > turn_ms as f64).count();
    let mut depths: Vec<u32> = searches
        .moves
        .iter()
        .filter(|m| m.0 >= 0.8 * turn_ms as f64)
        .filter_map(|m| m.1)
        .collect();
    depths.sort_unstable();
    let median = depths.get(depths.len() / 2).map_or("-".to_string(), u32::to_string);
    format!(
        "{name}: {} moves, {mean_ms:.0} ms a move; median depth {median} over {} full-turn moves; {over} over {turn_ms} ms",
        searches.moves.len(),
        depths.len()
    )
}

fn random_pair_opening(size: usize, rule: Rule, seed: u64, pair: usize, engine: &mut Engine) -> Vec<Pos> {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ pair as u64);
    // Cached searches from other pairs can change which opening passes the score filter.
    engine.clear();
    opening(size, rule, &mut rng, engine)
}

fn main() {
    let options = match Options::parse() {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("error: {e}");
            }
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    let sprt = options.sprt.map(|(e0, e1)| Sprt::new(e0, e1, 0.05, 0.05));
    let pairs_total = options.games.div_ceil(2);

    let tally = Arc::new(Mutex::new(Tally {
        pairs: Pentanomial::default(),
        wins: 0,
        draws: 0,
        losses: 0,
        errors: Vec::new(),
        done: false,
        searches: Default::default(),
    }));
    let record = options.record.as_ref().map(|path| {
        Mutex::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .expect("open record file"),
        )
    });
    let next = AtomicUsize::new(0);
    let started = Instant::now();
    let settings = Settings {
        size: options.size,
        rule: options.rule,
        turn_ms: options.turn_ms,
        match_ms: options.match_ms,
        memory_mb: options.memory_mb,
        turn_override: options.new_turn_ms.map(|ms| (options.new.clone(), ms)),
        max_depth: options.max_depth,
    };

    let book = options.openings.as_deref().map(|path| {
        let book = load_book(path).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(2);
        });
        let order = book_order(book.len(), options.seed);
        (book, order)
    });

    std::thread::scope(|scope| {
        for _ in 0..options.concurrency.min(pairs_total) {
            scope.spawn(|| {
                let mut engine = Engine::new(16);
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= pairs_total || tally.lock().unwrap().done {
                        break;
                    }
                    // Each pair's opening depends only on the seed and its
                    // number, so a run is reproducible at any concurrency.
                    let pair = options.first_pair + index;
                    let opening = &match &book {
                        Some((book, order)) => book[order[pair % order.len()]].clone(),
                        None => random_pair_opening(options.size, options.rule, options.seed, pair, &mut engine),
                    };
                    // The new engine plays Black in game 1 and White in game 2.
                    let (b1, w1) = (&options.new, &options.base);
                    let (o1, m1, e1, [new1, base1]) =
                        play_game_with_threads(&settings, b1, w1, opening, options.engine_threads);
                    let (o2, m2, e2, [base2, new2]) =
                        play_game_with_threads(&settings, w1, b1, opening, options.engine_threads);
                    let (g1, g2) = ((o1, m1, e1), (o2, m2, e2));
                    // Score for the new engine.
                    let score = |outcome: Outcome, new_is_black: bool| match (outcome, new_is_black) {
                        (Outcome::Draw, _) => 1,
                        (Outcome::BlackWins, true) | (Outcome::WhiteWins, false) => 2,
                        _ => 0,
                    };
                    let s1 = score(g1.0, b1 == &options.new);
                    let s2 = score(g2.0, w1 == &options.new);

                    if let Some(file) = &record {
                        let mut file = file.lock().unwrap();
                        for (outcome, moves, _) in [&g1, &g2] {
                            let _ = write_game(&mut *file, options.size, options.rule, *outcome, moves);
                        }
                    }

                    let mut t = tally.lock().unwrap();
                    for (s, black, (_, moves, error)) in [(s1, "new", &g1), (s2, "base", &g2)] {
                        match s {
                            2 => t.wins += 1,
                            1 => t.draws += 1,
                            _ => t.losses += 1,
                        }
                        if let Some(e) = error {
                            // Keep a replay even when a failed shard uploads no record.
                            let history = moves
                                .iter()
                                .map(|p| format!("{},{}", p.x(), p.y()))
                                .collect::<Vec<_>>()
                                .join(" ");
                            eprintln!("pair {pair}, Black={black}, {e}, prior moves {history}");
                            t.errors.push(e.clone());
                        }
                    }
                    t.pairs.add(s1 + s2);
                    for (i, searches) in [(0, new1), (1, base1), (0, new2), (1, base2)] {
                        t.searches[i].moves.extend(searches.moves);
                    }
                    let games = t.wins + t.draws + t.losses;
                    let (elo, error) = t.pairs.elo();
                    let llr = sprt.as_ref().map(|s| s.llr(&t.pairs));
                    if games.is_multiple_of(10) || games == 2 * pairs_total as u64 {
                        let llr_text = match (llr, &sprt) {
                            (Some(l), Some(s)) => format!("  LLR {l:.2} [{:.2}, {:.2}]", s.lower(), s.upper()),
                            _ => String::new(),
                        };
                        eprintln!(
                            "games {games}  +{} ={} -{}  elo {elo:+.1} ± {error:.1}{llr_text}  ({:.0}s)",
                            t.wins,
                            t.draws,
                            t.losses,
                            started.elapsed().as_secs_f64()
                        );
                    }
                    // The normal approximation behind the LLR is poor for
                    // tiny samples, so a decision needs a minimum of pairs.
                    if let (Some(l), Some(s)) = (llr, &sprt)
                        && t.pairs.pairs() >= MIN_PAIRS
                        && (l >= s.upper() || l <= s.lower())
                    {
                        t.done = true;
                    }
                }
            });
        }
    });

    let t = tally.lock().unwrap();
    let (elo, error) = t.pairs.elo();
    let games = t.wins + t.draws + t.losses;
    println!("## Tengen arena\n");
    println!(
        "Rule {}, {}x{} board, {} ms a move.\n",
        options.rule, options.size, options.size, options.turn_ms
    );
    println!(
        "INFO thread_num: new={0} base={0}, concurrent games={1}\n",
        options.engine_threads,
        options.concurrency.min(pairs_total)
    );
    println!("| games | wins | draws | losses | Elo (95%) | pentanomial |");
    println!("|---|---|---|---|---|---|");
    println!(
        "| {games} | {} | {} | {} | {elo:+.1} ± {error:.1} | {:?} |",
        t.wins, t.draws, t.losses, t.pairs.counts
    );
    if let Some(s) = &sprt {
        let llr = s.llr(&t.pairs);
        let verdict = if llr >= s.upper() {
            "H1 accepted: the new version is stronger"
        } else if llr <= s.lower() {
            "H0 accepted: no improvement"
        } else {
            "inconclusive"
        };
        let (e0, e1) = options.sprt.unwrap();
        println!(
            "\nSPRT [{e0}, {e1}]: LLR {llr:.2} (bounds {:.2}, {:.2}), {verdict}",
            s.lower(),
            s.upper()
        );
    }
    println!(
        "\nturn {} ms, match {} ms, board {}x{}{}",
        options.turn_ms,
        options.match_ms,
        options.size,
        options.size,
        options.max_depth.map_or(String::new(), |d| format!(", depth {d}"))
    );
    println!(
        "\n{}",
        search_summary("new", &t.searches[0], options.new_turn_ms.unwrap_or(options.turn_ms))
    );
    println!("\n{}", search_summary("base", &t.searches[1], options.turn_ms));
    if !t.errors.is_empty() {
        println!("\n{} game(s) ended by errors, first: {}", t.errors.len(), t.errors[0]);
    }
}

#[test]
fn random_pair_is_independent_of_other_pairs() {
    let seed = 1_797_291_807;
    let mut reused = Engine::new(16);
    for pair in 0..14 {
        random_pair_opening(15, Rule::Freestyle, seed, pair, &mut reused);
    }
    let after_others = random_pair_opening(15, Rule::Freestyle, seed, 14, &mut reused);
    let alone = random_pair_opening(15, Rule::Freestyle, seed, 14, &mut Engine::new(16));
    assert_eq!(after_others, alone);
}
