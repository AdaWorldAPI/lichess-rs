//! A match on the clock between two engines of this crate, for measuring.
//!
//! `STOCKFISH_NET_2=... cargo run --release --example match -- [A] [B] [games] [seconds] [at once] [B's seconds]`
//! with `ahead` (the bot's engine), `search` (the same without thinking on the
//! opponent's time), `wait` (`ahead` without answering at once), `bold:N` (`search` with a stake of N) `book:N` (`search` with the
//! opening book and a taste of N), `threads:N` (`search` with N threads) or `static`. The openings are the positions after two moves of each side
//! that strong players had most often, each played from both sides. An unfinished game after
//! 160 moves is a draw. As many games run at once as the fifth argument says.
//!
//! With a time of its own for B the games are whole ones, from the first move: B's first two
//! moves are drawn as often as strong players play them, the same ones in the same game of
//! every match, and everything else is up to the engines. So A can be one that is to beat
//! opponents a little weaker than itself.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use engine_adapter::shakmaty::{uci::UciMove, CastlingMode, Chess, Color, Outcome, Position};
use engine_adapter::{Clock, Engine, Turn};
use engine_adapter_stockfish::{L1Static, Search};
use opening_book::Book;
use stockfish_rs::nnue::net::Net;

/// The book of `opening_book`.
fn book() -> Book {
    let book = include_str!("../../../../stockfish-rs/crates/opening-book/book.tsv");
    Book::read(book).expect("the book can be read")
}

/// A move of strong players after `moves`, each as likely as they play it often: `roll` decides.
fn usual(book: &Book, moves: &[String], roll: u64) -> Option<String> {
    use shakmaty::Position as _;
    let mut pos = shakmaty::Chess::default();
    for uci in moves {
        let uci: shakmaty::uci::UciMove = uci.parse().unwrap();
        pos.play_unchecked(uci.to_move(&pos).unwrap());
    }
    let known = &book.nodes()[book.find(&pos)?].moves;
    let all: u64 = known.iter().map(|e| u64::from(e.games)).sum();
    let mut left = roll.checked_rem(all)?;
    let hit = known.iter().find(|e| {
        let games = u64::from(e.games);
        let hit = left < games;
        left = left.saturating_sub(games);
        hit
    });
    hit.map(|e| e.uci.to_string())
}

/// The positions after two moves of each side, the most played first, as the moves to them.
fn openings() -> Vec<String> {
    let book = book();
    let mut lines = vec![(0, String::new(), 0)];
    for _ in 0..4 {
        let follow = |(at, line, _): &(usize, String, u32)| {
            let line = line.clone();
            let moves = book.nodes()[*at].moves.iter();
            moves.map(move |e| (e.to, format!("{line} {}", e.uci), e.games))
        };
        lines = lines.iter().flat_map(follow).collect();
    }
    lines.sort_by_key(|l| std::cmp::Reverse(l.2));
    let mut seen = std::collections::HashSet::new();
    lines.retain(|l| seen.insert(l.0));
    lines.into_iter().map(|l| l.1.trim().to_string()).collect()
}

fn engine(kind: &str) -> Arc<dyn Engine + Send + Sync> {
    let net = || {
        let path = std::env::var("STOCKFISH_NET_2").expect("STOCKFISH_NET_2 names the net");
        std::fs::read(path).expect("the net")
    };
    let search = |ahead, stake| {
        let net = Net::from_bytes(&net()).expect("a valid net");
        let mut search = Search::new(net, 32, ahead);
        search.move_overhead = 10; // There is no network in between.
        search.stake = stake;
        search
    };
    if let Some(sharp) = kind.strip_prefix("book:") {
        return Arc::new(search(false, 0).with_book(sharp.parse().expect("a taste")));
    }
    if let Some(stake) = kind.strip_prefix("bold:") {
        return Arc::new(search(false, stake.parse().expect("a stake")));
    }
    if let Some(threads) = kind.strip_prefix("threads:") {
        let mut search = search(false, 0);
        search.threads = threads.parse().expect("a number of threads");
        return Arc::new(search);
    }
    match kind {
        "ahead" => Arc::new(search(true, 0)),
        "wait" => {
            let mut wait = search(true, 0);
            wait.at_once = false;
            Arc::new(wait)
        }
        "search" => Arc::new(search(false, 0)),
        "static" => Arc::new(L1Static::from_bytes(&net()).expect("a valid net")),
        _ => panic!("no engine {kind:?}"),
    }
}

/// How a game begins.
enum Start<'a> {
    /// From the position after these moves.
    After(&'a str),
    /// From the first move, with the first two of side `who` (0 is White) as strong players
    /// play them.
    Whole(&'a Book, usize, [u64; 2]),
}

/// White's points, and the moves.
fn play(
    engines: [&Arc<dyn Engine + Send + Sync>; 2],
    start: Start,
    time: [Duration; 2],
) -> (f64, Vec<String>) {
    let mut games = engines.map(|e| Arc::clone(e).new_game());
    let mut left = time;
    let increment = time.map(|t| t / 100);
    let mut pos = Chess::default();
    let mut moves = Vec::new();
    let mut seen = Vec::new();
    let opening = match start {
        Start::After(opening) => opening,
        Start::Whole(..) => "",
    };
    for uci in opening.split_whitespace() {
        let m = uci.parse::<UciMove>().unwrap().to_move(&pos).unwrap();
        pos.play_unchecked(m);
        moves.push(uci.to_string());
    }
    while moves.len() < 320 {
        if let Outcome::Known(known) = pos.outcome() {
            let points = |w| f64::from(u8::from(w == Color::White));
            return (known.winner().map_or(0.5, points), moves);
        }
        let board = (
            pos.board().clone(),
            pos.turn(),
            pos.castles().castling_rights(),
        );
        seen.push(board.clone());
        let again = seen.iter().filter(|b| **b == board).count();
        if again >= 3 || pos.halfmoves() >= 100 {
            return (0.5, moves);
        }
        let side = usize::from(pos.turn() == Color::Black);
        if let Start::Whole(book, who, rolls) = &start {
            let roll = rolls.get(moves.len() / 2).filter(|_| side == *who);
            if let Some(uci) = roll.and_then(|&roll| usual(book, &moves, roll)) {
                let m = uci.parse::<UciMove>().unwrap().to_move(&pos).unwrap();
                pos.play_unchecked(m);
                moves.push(uci);
                continue;
            }
        }
        let turn = Turn {
            initial_fen: "startpos".into(),
            moves: moves.clone(),
            pos: pos.clone(),
            opponent: String::new(),
            clock: Some([0, 1].map(|s| Clock {
                left: left[s].as_millis() as u64,
                increment: increment[s].as_millis() as u64,
            })),
        };
        let begun = Instant::now();
        let m = games[side].play(&turn).expect("the game goes on");
        match left[side].checked_sub(begun.elapsed()) {
            Some(rest) => left[side] = rest + increment[side],
            None => return (side as f64, moves), // Lost on time.
        }
        moves.push(m.to_uci(CastlingMode::Standard).to_string());
        pos.play_unchecked(m);
    }
    (0.5, moves)
}

/// The `n`th of a row of numbers as good as drawn by lot (splitmix64).
fn roll(n: u64) -> u64 {
    let mut z = n.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize, default: &str| args.get(i).cloned().unwrap_or(default.into());
    let (a, b) = (arg(0, "ahead"), arg(1, "search"));
    let games: usize = arg(2, "24").parse().unwrap();
    let (first, second) = (engine(&a), engine(&b));
    let at_once: usize = arg(4, "1").parse().unwrap();
    let seconds = Duration::from_secs_f64;
    let first_time = seconds(arg(3, "10").parse().unwrap());
    let second_time = args.get(5).map(|s| seconds(s.parse().unwrap()));
    let (openings, book) = (openings(), book());
    println!("{} openings", openings.len());
    let (next, sum) = (AtomicUsize::new(0), Mutex::new([0u32; 3]));
    std::thread::scope(|threads| {
        for _ in 0..at_once {
            threads.spawn(|| loop {
                let g = next.fetch_add(1, Relaxed);
                if g >= games {
                    break;
                }
                let who = (g + 1) % 2;
                let start = match second_time {
                    None => Start::After(&openings[g / 2 % openings.len()]),
                    Some(_) => Start::Whole(&book, who, [0, 1].map(|n| roll(2 * g as u64 + n))),
                };
                let second_time = second_time.unwrap_or(first_time);
                let (points, moves) = if who == 1 {
                    play([&first, &second], start, [first_time, second_time])
                } else {
                    let (points, moves) = play([&second, &first], start, [second_time, first_time]);
                    (1.0 - points, moves)
                };
                let mut sum = sum.lock().unwrap();
                sum[2 - (2.0 * points) as usize] += 1;
                println!(
                    "{a} against {b}: +{} ={} -{} ({g}: {points}) {} {}",
                    sum[0],
                    sum[1],
                    sum[2],
                    moves.len(),
                    moves[..moves.len().min(12)].join(" ")
                );
            });
        }
    });
    let [won, drawn, lost] = sum.into_inner().unwrap();
    let n = f64::from(won + drawn + lost);
    let mean = (f64::from(won) + f64::from(drawn) / 2.0) / n;
    let square = (f64::from(won) + f64::from(drawn) / 4.0) / n;
    let error = ((square - mean * mean) / n).sqrt();
    println!("{n} games, {:.0} %", 100.0 * mean);
    // All won or all lost says nothing about how far apart the two are.
    if won + drawn > 0 && lost + drawn > 0 {
        let elo = |p: f64| -400.0 * (1.0 / p.clamp(0.001, 0.999) - 1.0).log10();
        let (low, high) = (elo(mean - 1.96 * error), elo(mean + 1.96 * error));
        println!(
            "{:+.0} Elo, 95 % between {low:+.0} and {high:+.0}",
            elo(mean)
        );
    }
}
