# Tengen

[![CI](https://github.com/SXKA/tengen/actions/workflows/ci.yml/badge.svg)](https://github.com/SXKA/tengen/actions/workflows/ci.yml)
[![License: GPL v3](https://img.shields.io/badge/license-GPLv3-blue.svg)](LICENSE)

**[Play online](https://tengen-bice.vercel.app/) · [Download the brain](https://github.com/SXKA/tengen/releases/latest) · [Wiki](https://github.com/SXKA/tengen/wiki) · [繁體中文](README.zh-TW.md)**

Tengen is a classical Gomoku and Renju engine written in Rust. The same search runs
in a browser through WebAssembly and in [Gomocup](https://gomocup.org/) managers
through the Piskvork protocol. *Tengen* (天元) is the center of the board.

## Play and review

- **Play** on a 15×15 or 20×20 board. Click an intersection, tap twice on a touch screen,
  or focus the board and use the arrow keys and Enter. Search runs locally in a Web Worker.
- **Watch engines** with separate time limits for Black and White. Try Tengen against
  Rapfi classical, SlowRenju or Pela. The selectors show which engines support the current
  rules and device. Open **Engine versions** in the footer for the source revisions.
- **Review** on your turn, after a game, or while an engine match is paused.
  Select a move in the record. With focus there, use ← and → to step, Home to rewind
  and End to return. Reviewing preserves the game. Undo removes moves.
- **Play offline** by adding the release binary `pbrain-tengen` as a brain in Piskvork.
  The native engine accepts square boards from 5×5 to 20×20.

## Rules

| `INFO rule` | Rule | Wins |
| --- | --- | --- |
| 0 | Freestyle | Five or more in a row |
| 1 | Standard | Exactly five |
| 4 | Renju | Black wins with exactly five, subject to forbidden moves. White wins with five or more |
| 8 | Freestyle caro | Six or more, or five not blocked by stones at both ends |
| 9 | Caro (Gomocup) | Exactly five, not blocked by stones at both ends. The board edge does not block |

For continuous games, add 2 to the rule number. Neutral stones (`BOARD` field 3) block lines for both sides. The brain also answers `SWAP2BOARD` for swap2 openings.

The win conditions and renju's forbidden points are checked in CI against the
[Gomocup judge](https://github.com/Gomocup/GomocupJudge) on thousands of random positions.

## Build from source

### Native engine

Use Rust 1.97 or later. From the repository root run

```sh
cargo build --release -p tengen-piskvork
printf 'START 15\nABOUT\nEND\n' | target/release/pbrain-tengen
target/release/pbrain-tengen bench
cargo test --workspace --release
```

The protocol check prints `OK` and the engine identity. On Windows use
`target\release\pbrain-tengen.exe`.

The default Cargo build is portable. To build the release executables, use
Rust 1.97.0 and Python 3.11 or newer on the target platform.

```sh
# Linux x64 only
rustup component add llvm-tools-preview

# All release platforms
python3 -B scripts/build_native.py
```

Choose one executable from `target/native/<target>/`. Windows adds `.exe` to
both names.

- `pbrain-tengen` runs on the baseline CPU for the platform. Use it when unsure.
- `pbrain-tengen-bmi2` is available on Linux x64, Windows x64 and Intel Macs.
  It uses the BMI2 bit extractor for line lookups when supported. It falls back
  to portable lookups on CPUs without BMI2 and on older AMD CPUs with slow
  extraction. Apple silicon ships only the portable build.

On Linux x64 each variant gets its own LLVM profile-guided optimization (PGO)
build. The script collects execution counts from up to 32 moves of self-play
from an empty board under each rule, then checks that the optimized binary
reproduces the fixed-depth searches. The compiler gets no opening book or
match data. Each build discards its profile after use.

### Browser

Use Node.js 22 and rustup. The build script installs the pinned Rust toolchain,
the Wasm target and `rust-src`, then builds both single-threaded and shared-memory modules.

```sh
cd web
npm ci
npm run wasm
npm run dev
```

After changing Rust code, rerun `npm run wasm`. Check the app with `npm run lint`,
`npm test` and `npm run build`. Shared memory needs cross-origin isolation.
[Vite](web/vite.config.ts) and [Vercel](web/vercel.json) set the required headers.
Tengen falls back to one thread when shared memory is unavailable.

Run `npm run engines:check` to compare the [Rapfi](web/public/engines/rapfi/NOTICE.md)
and [classic engine](web/public/engines/classic/NOTICE.md) pins, including Rapfi's
model repository, with their upstream default branches. The check reports drift
without replacing binaries. Use the [Rapfi](.github/workflows/rapfi-wasm.yml)
or [classic](.github/workflows/classic-wasm.yml) build workflow to prepare a reviewed update.

## Inside the engine

1. [Board](crates/engine/src/board.rs) stores four lines through each intersection.
   A move updates nearby pattern codes and threat counts incrementally.
2. [Evaluation](crates/engine/src/eval.rs) combines current and previous pattern scores
   with forcing threats. The [bundled weights](crates/engine/src/weights.txt) are
   [converted](scripts/rapfi_weights.py) from Rapfi’s classical freestyle model. [Move generation](crates/engine/src/movegen.rs)
   considers both threats created and threats blocked.
3. [Search](crates/engine/src/search.rs) uses iterative deepening, principal variation
   search, a shared transposition table and a continuous-four search (VCF). Lazy SMP
   workers share the table where multiple threads are available.

## Test a strength change

Build the two revisions separately and keep both binaries. For a local comparison run

```sh
cargo build --release -p tengen-arena
target/release/tengen-arena --new path/to/new/pbrain-tengen --base path/to/old/pbrain-tengen \
  --games 4000 --turn-ms 100 --sprt 0,5
```

[Parallel SPRT](.github/workflows/sprt-wide.yml) plays both colors from each opening.
Pin the base SHA and choose the game limit before starting. Each complete batch adds up
to 400 pairs. For 0 versus +5 Elo at 5% error rates, the cumulative log-likelihood
bounds are ±2.944. Read the final **verdict**. H1 supports the change, H0 rejects it,
and a run that reaches the limit between bounds is inconclusive. Missing shards or
game errors invalidate the comparison.

[Versus Rapfi](.github/workflows/versus.yml) plays a fixed number of games. For equal
clocks against classical Rapfi, set `players=tengen`, `opponents=classical` and leave
`tengen_turn_ms` empty. Keep the book, seed, rule, threads and time controls fixed.
See the [testing guide](https://github.com/SXKA/tengen/wiki/Testing) for paired
scores, timeouts and confidence intervals.

## Layout

| Path | Contents |
| --- | --- |
| `crates/engine` | The engine library: board, patterns, evaluation, move generation, search |
| `crates/piskvork` | `pbrain-tengen`, the Gomocup protocol front end |
| `crates/arena` | `tengen-arena` (matches and SPRT) and `tengen-tune` (self-play and tuning) |
| `crates/wasm` | The WebAssembly builds (single- and multi-threaded) with a plain C ABI |
| `web` | The browser app: React, with the engine in a Web Worker |
| `web/public/engines` | The other engines for engine matches, built by workflows, with their notices |
| `engines` | What Pela and SlowRenju need to build outside Windows: a protocol front end, shims, a patch |

## Acknowledgements

Tengen's pattern vocabulary, evaluation structure and search techniques are modelled on
[Rapfi](https://github.com/dhbloo/rapfi) by dhbloo and contributors. The code is an independent implementation.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

The website also serves builds of other engines under their own licenses. Rapfi (GPL-3.0) uses models from
[rapfi-networks](https://github.com/dhbloo/rapfi-networks) (CC0). SlowRenju uses GPL-3.0 and Pela uses GPL. Each
folder in `web/public/engines` has a `NOTICE.md` naming the exact source it was built from.
