//! Every opening in every book must be a legal start: cells on the board
//! and distinct, nobody already able to win at once with a five on the
//! board, and under renju no Black stone on a forbidden point when played.

use tengen_arena::openings::load_book;
use tengen_engine::pattern::Pattern4;
use tengen_engine::{Board, Color, Rule};

#[test]
fn every_book_opening_is_a_legal_start() {
    let dir = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/openings"));
    let mut paths: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    // Gomocup's own openings, one book per rule, in a folder of their own.
    paths.extend(
        std::fs::read_dir(dir.join("gomocup"))
            .unwrap()
            .map(|e| e.unwrap().path()),
    );
    paths.retain(|p| p.extension().is_some_and(|e| e == "txt"));
    let mut checked = 0;
    for path in paths {
        let name = path.file_stem().unwrap().to_str().unwrap().to_string();
        // Books are named rule-size.txt.
        let (rule, size) = name.rsplit_once('-').expect("rule-size.txt");
        let rule = Rule::parse(rule).unwrap_or_else(|| panic!("{name}: unknown rule"));
        let size: usize = size.parse().unwrap();
        let book = load_book(path.to_str().unwrap()).unwrap();
        for (i, opening) in book.iter().enumerate() {
            let mut board = Board::with_rule(size, rule);
            for (k, &pos) in opening.iter().enumerate() {
                let at = format!("{name} opening {} stone {}", i + 1, k + 1);
                assert!(pos.x() < size && pos.y() < size, "{at}: off the board");
                assert!(board.is_empty(pos), "{at}: on an occupied cell");
                let color = board.side_to_move();
                assert!(
                    !(rule == Rule::Renju && color == Color::Black && board.is_forbidden(pos)),
                    "{at}: Black on a forbidden point"
                );
                assert!(board.p4(pos, color) != Pattern4::AFive, "{at}: makes five");
                board.play(pos);
            }
            checked += 1;
        }
    }
    assert!(checked > 0);
}
