use tengen_engine::pattern::Pattern4;
use tengen_engine::{Board, Pos};
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let line = std::fs::read_to_string(&args[1]).unwrap();
    let mv: Vec<i32> = args[2].split(',').map(|x| x.parse().unwrap()).collect();
    let mut b = Board::new(15);
    for w in line.split_whitespace() {
        let v: Vec<i32> = w.split(',').map(|x| x.parse().unwrap()).collect();
        b.play(Pos::new(v[0] as usize, v[1] as usize));
    }
    let us = b.side_to_move();
    let them = us.opponent();
    let p = Pos::new(mv[0] as usize, mv[1] as usize);
    println!("side {:?} move p4 us {:?} them {:?}", us, b.p4(p, us), b.p4(p, them));
    for c in [us, them] {
        let counts: Vec<String> = (0..14u8)
            .filter_map(|i| {
                let pat: Pattern4 = unsafe { std::mem::transmute(i) };
                let n = b.p4_count(c, pat);
                (n > 0).then(|| format!("{:?}:{}", pat, n))
            })
            .collect();
        println!("{:?}: {}", c, counts.join(" "));
    }
}
