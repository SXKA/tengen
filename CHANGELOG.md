# Changelog

This log covers Tengen's native engine and the tools used to test it. The
[release guide](RELEASING.md) explains how to publish a version.

## Unreleased

- Linux x64, Windows x64 and Intel Mac archives include both a portable engine and an optional BMI2 executable. Use the portable engine if you are unsure which to choose.
- Linux x64 release builds use LLVM profile-guided optimization with fixed-depth self-play across all five rules.
- The engine uses rule-specific pattern tables and updates only affected lines after a move.
- Freestyle search now stops scanning once it has found all opposing threats or all available counter-fours.
- The Piskvork adapter reserves 32 MiB of the requested memory budget for work outside the transposition table.
- The parallel match runner checks the cumulative SPRT after each complete batch of 800 games. Both engines can use the same configurable thread count.

## 2.1.0 - 2026-11-16

Tengen 2.1.0 adds **standard Gomoku, Renju, freestyle Caro and Caro** to the
native engine. You can use the same executable for all five rules on square
boards from 5×5 through 20×20.

### Playing under different rules

Select the rule in your match manager. The corresponding Piskvork settings are
`INFO rule 0` for freestyle, `1` for standard, `4` for Renju, `8` for freestyle
Caro and `9` for Caro.

- Renju checks Black's forbidden moves, including double threes that require testing whether a continuation is legal.
- Continuous games support neutral stones that block lines for both players.
- The engine handles Swap2 openings through `SWAP2BOARD`.

### Engine changes

- Evaluation blends opening and late-game pattern weights as the board fills.
- Move ordering uses scores fitted to self-play moves for both attacking and blocking.
- The search records changed cells so it can undo a move without recomputing their patterns.

[Rule reference](https://github.com/SXKA/tengen/blob/v2.1.0/README.md#rules) · [Changes since 2.0.0](https://github.com/SXKA/tengen/compare/v2.0.0...v2.1.0)

## 2.0.0 - 2026-11-16

Tengen 2.0.0 is the first release of the Rust engine. The version number
continues the history of Qt-Gomoku 1.x. The new desktop download is a
**Gomocup engine** that runs inside a match manager. It has no standalone board window.

### Playing freestyle Gomoku

Choose freestyle in your manager (`INFO rule 0`). Five or more stones in a row
win on square boards from 5×5 through 20×20. This version treats other rules
as freestyle, so use a later release for standard Gomoku, Renju or Caro.

### Inside the engine

- Bitboards and cached line patterns let the engine update the board incrementally.
- A classical evaluation scores patterns using weights fitted to self-play results.
- Iterative deepening and principal variation search explore candidate moves. A dedicated search looks for forced wins through continuous fours.
- The Rust engine also compiles to WebAssembly for local play in a browser.

[Source and build instructions](https://github.com/SXKA/tengen/tree/v2.0.0#build) · [The Rust rewrite](https://github.com/SXKA/tengen/pull/1)
