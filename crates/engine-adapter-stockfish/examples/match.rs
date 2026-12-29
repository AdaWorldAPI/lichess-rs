//! A match on the clock between two engines of this crate, for measuring.
//!
//! `STOCKFISH_NET_2=... cargo run --release --example match -- [A] [B] [games] [seconds]`
//! with `ahead` (the bot's engine), `search` (the same without thinking on the
//! opponent's time), `wait` (`ahead` without answering at once), `cut` (`ahead` without letting the search of the
//! move that is played go on), `bold:N` (`search` with a stake of N) or `static`. Openings come in pairs, each played from both
//! sides. An unfinished game after 160 moves is a draw.

use std::sync::Arc;
use std::time::{Duration, Instant};

use engine_adapter::shakmaty::{uci::UciMove, CastlingMode, Chess, Color, Outcome, Position};
use engine_adapter::{Clock, Engine, Turn};
use engine_adapter_stockfish::{L1Static, Search};
use stockfish_rs::nnue::net::Net;

const OPENINGS: [&str; 12] = [
    "e2e4 e7e5 g1f3 b8c6",
    "e2e4 c7c5 g1f3 d7d6",
    "e2e4 e7e6 d2d4 d7d5",
    "e2e4 c7c6 d2d4 d7d5",
    "d2d4 d7d5 c2c4 e7e6",
    "d2d4 g8f6 c2c4 g7g6",
    "d2d4 g8f6 c2c4 e7e6",
    "c2c4 e7e5 b1c3 g8f6",
    "g1f3 d7d5 g2g3 g8f6",
    "e2e4 d7d6 d2d4 g8f6",
    "d2d4 d7d5 c2c4 c7c6",
    "e2e4 e7e5 f1c4 g8f6",
];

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
    if let Some(stake) = kind.strip_prefix("bold:") {
        return Arc::new(search(false, stake.parse().expect("a stake")));
    }
    match kind {
        "ahead" => Arc::new(search(true, 0)),
        "wait" => {
            let mut wait = search(true, 0);
            wait.at_once = false;
            Arc::new(wait)
        }
        "cut" => {
            let mut cut = search(true, 0);
            cut.go_on = false;
            Arc::new(cut)
        }
        "search" => Arc::new(search(false, 0)),
        "static" => Arc::new(L1Static::from_bytes(&net()).expect("a valid net")),
        _ => panic!("no engine {kind:?}"),
    }
}

/// White's points.
fn play(engines: [&Arc<dyn Engine + Send + Sync>; 2], opening: &str, time: Duration) -> f64 {
    let mut games = engines.map(|e| Arc::clone(e).new_game());
    let mut left = [time; 2];
    let increment = time / 100;
    let mut pos = Chess::default();
    let mut moves = Vec::new();
    let mut seen = Vec::new();
    for uci in opening.split(' ') {
        let m = uci.parse::<UciMove>().unwrap().to_move(&pos).unwrap();
        pos.play_unchecked(m);
        moves.push(uci.to_string());
    }
    while moves.len() < 320 {
        if let Outcome::Known(known) = pos.outcome() {
            return known
                .winner()
                .map_or(0.5, |w| f64::from(u8::from(w == Color::White)));
        }
        let board = (
            pos.board().clone(),
            pos.turn(),
            pos.castles().castling_rights(),
        );
        seen.push(board.clone());
        let again = seen.iter().filter(|b| **b == board).count();
        if again >= 3 || pos.halfmoves() >= 100 {
            return 0.5;
        }
        let side = usize::from(pos.turn() == Color::Black);
        let turn = Turn {
            initial_fen: "startpos".into(),
            moves: moves.clone(),
            pos: pos.clone(),
            clock: Some(left.map(|l| Clock {
                left: l.as_millis() as u64,
                increment: increment.as_millis() as u64,
            })),
        };
        let begun = Instant::now();
        let m = games[side].play(&turn).expect("the game goes on");
        match left[side].checked_sub(begun.elapsed()) {
            Some(rest) => left[side] = rest + increment,
            None => return side as f64, // Lost on time.
        }
        moves.push(m.to_uci(CastlingMode::Standard).to_string());
        pos.play_unchecked(m);
    }
    0.5
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize, default: &str| args.get(i).cloned().unwrap_or(default.into());
    let (a, b) = (arg(0, "ahead"), arg(1, "search"));
    let (games, seconds): (usize, u64) =
        (arg(2, "24").parse().unwrap(), arg(3, "10").parse().unwrap());
    let (first, second) = (engine(&a), engine(&b));
    let (mut won, mut drawn, mut lost) = (0u32, 0u32, 0u32);
    for g in 0..games {
        let opening = OPENINGS[g / 2 % OPENINGS.len()];
        let time = Duration::from_secs(seconds);
        let points = if g % 2 == 0 {
            play([&first, &second], opening, time)
        } else {
            1.0 - play([&second, &first], opening, time)
        };
        match points {
            1.0 => won += 1,
            0.0 => lost += 1,
            _ => drawn += 1,
        }
        println!("{a} against {b}: +{won} ={drawn} -{lost}");
    }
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
