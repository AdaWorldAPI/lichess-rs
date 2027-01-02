//! Search — Stockfish's search as ported in `stockfish_rs::sf`, playing on the
//! clock and thinking ahead on the opponent's time (`stockfish_rs::ahead`).
//!
//! Every game has a thread of its own that owns the engine. On our turn it
//! searches for as long as the clock allows. After that it goes on by itself:
//! it plays our move, fills the lanes with what may come next, and is stopped by
//! the next turn.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;

use engine_adapter::shakmaty as lichess_shakmaty;
use engine_adapter::{Clock, Engine, Finished, Game, Turn};
use stockfish_rs::ahead::Ahead;
use stockfish_rs::bold::Temper;
use stockfish_rs::nnue::net::Net;
use stockfish_rs::sf::bench::position;
use stockfish_rs::sf::play::STARTPOS;
use stockfish_rs::sf::timeman::Limits;
use stockfish_rs::sf::types::Move;

use crate::book::Openings;
use crate::{load_net, uci_move, L1Error};

/// The longest for a side's first move. No clock runs yet, and until it is made the other side
/// may abort: one did after 31 s, when 34 s went into it.
const FIRST_MS: i64 = 10_000;
/// What one move takes on its way to lichess and back, in milliseconds.
const MOVE_OVERHEAD: i64 = 300;
/// What to keep on a clock without an increment until time gets short, in milliseconds.
const KEEP_MS: u64 = 10_000;
/// The time for a move without a clock, and the most for one with days left.
const UNTIMED_MS: i64 = 5_000;
/// Above this a clock is a correspondence clock.
const HOURS_3_MS: u64 = 3 * 3_600_000;
/// The search recurses deeply.
const STACK: usize = 64 << 20;

/// The searching engine.
pub struct Search {
    net: Arc<Net>,
    /// MiB of the transposition table of each game.
    table_mb: usize,
    /// The threads each game thinks with, on our time and on the opponent's.
    pub threads: usize,
    /// Whether to think on the opponent's time.
    ahead: bool,
    /// Whether to play the answer to a reply at once when it had a whole search while the
    /// opponent was thinking. Off only to measure what it brings.
    pub at_once: bool,
    /// The milliseconds of every move to keep for its way to the server, less on a
    /// low clock (see [`overhead`]).
    pub move_overhead: i64,
    /// What a move may cost, in the search's units (a pawn is 208), to be played
    /// for development, tempo and space instead of its score; 0 for never. See
    /// [`stockfish_rs::bold`].
    pub stake: i32,
    /// The opening book, if it plays from one.
    book: Option<Arc<Openings>>,
}

/// The taste of the book that the bot plays, for [`Search::with_book`]. 600 games each of 3 s
/// against the search without a book at 1.5 s: +129 Elo (95 %: 114 to 145), with a taste of 0
/// +104 (90 to 119), without a book +100 (86 to 114).
const SHARP: i32 = 200;

impl Search {
    /// Load the net from `$STOCKFISH_NET_2`. Each game gets a table of
    /// `$STOCKFISH_HASH_MB` MiB, 64 if unset, and `$STOCKFISH_THREADS` threads, 1 if
    /// unset; `$STOCKFISH_PONDER=0` turns thinking on the opponent's time off, and `$STOCKFISH_STAKE` sets
    /// [`stake`](Self::stake), 0 if unset. `$STOCKFISH_BOOK=1` lets it play from the opening
    /// book, with the taste of `$STOCKFISH_BOOK_SHARP` (see [`with_book`](Self::with_book)),
    /// [`SHARP`] if unset.
    pub fn from_env() -> Result<Self, L1Error> {
        let table_mb = std::env::var("STOCKFISH_HASH_MB").ok();
        let mut search = Self::new(
            load_net()?,
            table_mb.and_then(|mb| mb.parse().ok()).unwrap_or(64),
            std::env::var("STOCKFISH_PONDER").as_deref() != Ok("0"),
        );
        let threads = std::env::var("STOCKFISH_THREADS").ok();
        search.threads = threads.and_then(|n| n.parse().ok()).unwrap_or(1);
        let stake = std::env::var("STOCKFISH_STAKE").ok();
        search.stake = stake.and_then(|s| s.parse().ok()).unwrap_or(0);
        if std::env::var("STOCKFISH_BOOK").as_deref() == Ok("1") {
            let sharp = std::env::var("STOCKFISH_BOOK_SHARP").ok();
            search = search.with_book(sharp.and_then(|s| s.parse().ok()).unwrap_or(SHARP));
        }
        Ok(search)
    }

    pub fn new(net: Net, table_mb: usize, ahead: bool) -> Self {
        Search {
            net: Arc::new(net),
            table_mb,
            threads: 1,
            ahead,
            at_once: true,
            move_overhead: MOVE_OVERHEAD,
            stake: 0,
            book: None,
        }
    }

    /// Play from the opening book for as long as it goes, and learn from the games. Above 0
    /// `sharp` prefers moves after which fewer games of strong players were drawn: what a move
    /// is worth more, in thousandths of a point, when none was than when all were.
    pub fn with_book(mut self, sharp: i32) -> Self {
        self.book = Some(Arc::new(Openings::new(sharp)));
        self
    }

    fn game(&self, ahead: bool) -> SearchGame {
        let net = Arc::clone(&self.net);
        let how = How {
            table_mb: self.table_mb,
            threads: self.threads,
            overhead: self.move_overhead,
            stake: self.stake,
            at_once: self.at_once,
        };
        SearchGame::begin(net, ahead, how, self.book.clone())
    }
}

impl Engine for Search {
    /// One position without a game or a clock.
    fn best_move(&self, pos: &lichess_shakmaty::Chess) -> Option<lichess_shakmaty::Move> {
        use lichess_shakmaty::{fen::Fen, EnPassantMode};
        let initial_fen = Fen::from_position(pos, EnPassantMode::Legal).to_string();
        self.game(false).play(&Turn {
            initial_fen,
            moves: Vec::new(),
            pos: pos.clone(),
            opponent: String::new(),
            clock: None,
        })
    }

    fn name(&self) -> &str {
        "stockfish-rs-search"
    }

    fn new_game(self: Arc<Self>) -> Box<dyn Game> {
        Box::new(self.game(self.ahead))
    }

    fn finished(&self, game: Finished) {
        if let Some(book) = &self.book {
            book.learn(game);
        }
    }
}

/// How a game is played, see [`Search`].
#[derive(Clone, Copy)]
struct How {
    table_mb: usize,
    threads: usize,
    overhead: i64,
    stake: i32,
    at_once: bool,
}

/// A turn for the thread, and where the answer goes.
type Request = (Turn, Sender<Option<String>>);

/// One game: the caller's end of its thread.
struct SearchGame {
    turns: Option<Sender<Request>>,
    /// Ends the thinking between two turns. Raised by the caller before it sends,
    /// lowered by the thread once it has the turn.
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SearchGame {
    fn begin(net: Arc<Net>, ahead: bool, how: How, book: Option<Arc<Openings>>) -> Self {
        let (turns, inbox) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("game".into())
            .stack_size(STACK)
            .spawn(move || {
                let set_up = |turn: &Turn| Table::set_up(&net, how, turn);
                run(set_up, ahead, book.as_deref(), &inbox, &flag);
            })
            .expect("a thread for the game");
        SearchGame {
            turns: Some(turns),
            stop,
            thread: Some(thread),
        }
    }
}

impl Game for SearchGame {
    fn play(&mut self, turn: &Turn) -> Option<lichess_shakmaty::Move> {
        let (answer, wait) = channel();
        self.stop.store(true, Relaxed);
        self.turns.as_ref()?.send((turn.clone(), answer)).ok()?;
        uci_move(&wait.recv().ok()??, &turn.pos)
    }
}

impl Drop for SearchGame {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        drop(self.turns.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The game's thread.
fn run<'n>(
    set_up: impl Fn(&Turn) -> Option<Table<'n>>,
    ahead: bool,
    book: Option<&Openings>,
    turns: &Receiver<Request>,
    stop: &AtomicBool,
) {
    let mut table: Option<Table> = None;
    loop {
        let next = match turns.try_recv() {
            Err(TryRecvError::Empty) => {
                if let Some(table) = table.as_mut().filter(|_| ahead) {
                    table.engine.grow(stop);
                }
                turns.recv().ok()
            }
            received => received.ok(),
        };
        let Some((turn, answer)) = next else {
            return;
        };
        stop.store(false, Relaxed);
        let current = match table.take() {
            Some(t) => t.follow(&turn),
            None => None,
        };
        let begun = current.or_else(|| set_up(&turn));
        let best = begun.and_then(|mut t| {
            let known = book.and_then(|book| t.play_book(book, &turn));
            let best = known.or_else(|| t.move_for(&turn, stop));
            table = Some(t);
            best
        });
        let _ = answer.send(best);
    }
}

/// The engine and the moves of the game it has seen.
struct Table<'n> {
    engine: Ahead<'n>,
    how: How,
    initial_fen: String,
    moves: Vec<String>,
}

impl<'n> Table<'n> {
    fn set_up(net: &'n Net, how: How, turn: &Turn) -> Option<Self> {
        let fen = match turn.initial_fen.as_str() {
            "startpos" | "" => STARTPOS,
            fen => fen,
        };
        let line = format!("{fen} moves {}", turn.moves.join(" "));
        let game = position(&line, false)
            .map_err(|e| eprintln!("the engine refuses {line:?}: {e}"))
            .ok()?;
        let mut engine = Ahead::new(net, how.table_mb, game);
        if how.threads > 1 {
            engine.set_threads(how.threads);
        }
        engine.temper = Temper {
            stake: how.stake,
            drive: true,
            horizon: 0,
        };
        Some(Table {
            engine,
            how,
            initial_fen: turn.initial_fen.clone(),
            moves: turn.moves.clone(),
        })
    }

    /// Play what is new in `turn`, or give up when it is another game or moves
    /// were taken back.
    fn follow(mut self, turn: &Turn) -> Option<Self> {
        let new = turn.moves.strip_prefix(self.moves.as_slice())?;
        if turn.initial_fen != self.initial_fen {
            return None;
        }
        for uci in new {
            let m = self.find(uci)?;
            self.engine.advance(m);
        }
        self.moves.clone_from(&turn.moves);
        Some(self)
    }

    /// The legal move that UCI writes as `uci`.
    fn find(&self, uci: &str) -> Option<Move> {
        let game = self.engine.game();
        let mut legal = game.legal_moves().into_iter();
        legal.find(|&m| self.write(m) == uci)
    }

    fn write(&self, m: Move) -> String {
        let m = self.engine.game().board_move(m);
        m.to_uci(shakmaty::CastlingMode::Standard).to_string()
    }

    /// Play the move of the book, if there is one.
    fn play_book(&mut self, book: &Openings, turn: &Turn) -> Option<String> {
        let uci = book.choose(turn)?;
        let m = self.find(&uci)?;
        self.engine.advance(m);
        self.moves.push(uci.clone());
        Some(uci)
    }

    /// Play the answer that is there already, or search for one.
    fn move_for(&mut self, turn: &Turn, stop: &AtomicBool) -> Option<String> {
        let limits = limits(turn);
        self.engine
            .set_move_overhead(overhead(turn, self.how.overhead));
        self.engine.set_clock(limits);
        let ready = if self.how.at_once {
            self.engine.at_once()
        } else {
            None
        };
        let best = match ready {
            Some(answer) => answer.best_move,
            None => self.engine.go(limits, stop).best_move,
        };
        if best == Move::NONE {
            return None;
        }
        let uci = self.write(best);
        self.engine.advance(best);
        self.moves.push(uci.clone());
        Some(uci)
    }
}

/// The time to keep for a move's way to the server: `most`, or less on a low clock.
///
/// Stockfish plans 50 moves ahead and keeps the overhead of 52. At 300 ms that is
/// 15.6 s, and with less on the clock it would leave a millisecond to a move. So all
/// of them together get at most four fifths of the time to come.
fn overhead(turn: &Turn, most: i64) -> i64 {
    let Some(own) = turn.own_clock().map(to_plan) else {
        return most;
    };
    let to_come = own.left.saturating_add(own.increment.saturating_mul(49));
    let share = i64::try_from(to_come / 65).unwrap_or(i64::MAX);
    most.min(share)
}

/// The clock to plan with.
///
/// Stockfish always plans the next 50 moves. Without an increment, a clock that nears its end
/// then runs out on the way the moves take. So [`KEEP_MS`] stay out of the plan, but of a
/// clock below 20 s only half, so that there is always something to think with.
fn to_plan(clock: Clock) -> Clock {
    if clock.increment > 0 {
        return clock;
    }
    let left = clock.left.saturating_sub(KEEP_MS).max(clock.left / 2);
    Clock { left, ..clock }
}

/// The clock as the search wants it.
fn limits(turn: &Turn) -> Limits {
    match (turn.clock, turn.own_clock()) {
        (Some(clocks), Some(own)) if own.left < HOURS_3_MS => Limits {
            // A clock at zero would mean "no limit".
            time: clocks.map(|c| (to_plan(c).left as i64).max(1)),
            inc: clocks.map(|c| c.increment as i64),
            move_time: if turn.moves.len() < 2 { FIRST_MS } else { 0 },
            ..Limits::default()
        },
        _ => Limits {
            move_time: UNTIMED_MS,
            ..Limits::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lichess_shakmaty::{uci::UciMove, Position as _};
    use std::time::{Duration, Instant};
    use stockfish_rs::sf::timeman::TimeManagement;

    fn net() -> Option<Net> {
        if std::env::var("STOCKFISH_NET_2").is_err() {
            eprintln!("SKIP: STOCKFISH_NET_2 is unset");
            return None;
        }
        Some(load_net().expect("the net loads"))
    }

    fn turn(moves: &[String], left: u64) -> Turn {
        let mut pos = lichess_shakmaty::Chess::default();
        for uci in moves {
            let m = uci.parse::<UciMove>().unwrap().to_move(&pos).unwrap();
            pos.play_unchecked(m);
        }
        let clock = Clock { left, increment: 0 };
        Turn {
            initial_fen: "startpos".into(),
            moves: moves.to_vec(),
            pos,
            opponent: "somebody".into(),
            clock: Some([clock; 2]),
        }
    }

    fn how(stake: i32) -> How {
        How {
            table_mb: 1,
            threads: 1,
            overhead: 0,
            stake,
            at_once: true,
        }
    }

    fn list(moves: &str) -> Vec<String> {
        moves.split_whitespace().map(String::from).collect()
    }

    /// A whole opening on a short clock, thinking on the other side's time: every
    /// answer is legal and in time, and a new turn ends the thinking at once.
    #[test]
    fn it_plays_a_game_on_the_clock_and_stops_thinking_when_it_has_to_move() {
        let Some(net) = net() else { return };
        let mut game = Arc::new(Search::new(net, 16, true)).new_game();
        let mut moves = Vec::new();
        for _ in 0..8 {
            // The opponent plays the first legal move after thinking a little.
            std::thread::sleep(Duration::from_millis(150));
            let t = turn(&moves, 10_000);
            let first = t.pos.legal_moves()[0];
            moves.push(
                first
                    .to_uci(lichess_shakmaty::CastlingMode::Standard)
                    .to_string(),
            );
            let t = turn(&moves, 10_000);
            let begun = Instant::now();
            let m = game.play(&t).expect("the game goes on");
            assert!(
                begun.elapsed() < Duration::from_secs(3),
                "{:?}",
                begun.elapsed()
            );
            assert!(t.pos.legal_moves().contains(&m));
            moves.push(
                m.to_uci(lichess_shakmaty::CastlingMode::Standard)
                    .to_string(),
            );
        }
        let begun = Instant::now();
        drop(game);
        assert!(begun.elapsed() < Duration::from_millis(500));
    }

    /// A likely reply that had its search on the other side's time costs no time of ours,
    /// unless that is switched off.
    #[test]
    fn a_prepared_answer_is_played_at_once() {
        for at_once in [true, false] {
            let Some(net) = net() else { return };
            let how = How {
                table_mb: 16,
                at_once,
                ..how(0)
            };
            let moves = list("e2e4 e7e5 g1f3 b8c6");
            let begin = || {
                let t = turn(&moves, 10_000);
                let mut table = Table::set_up(&net, how, &t).unwrap();
                table.move_for(&t, &AtomicBool::new(false)).unwrap();
                // Long enough for the searches of all the likely replies.
                let stop = AtomicBool::new(false);
                std::thread::scope(|threads| {
                    threads.spawn(|| {
                        std::thread::sleep(Duration::from_millis(2500));
                        stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    });
                    table.engine.grow(&stop);
                });
                table
            };
            let (tx, rx) = channel();
            std::thread::scope(|threads| {
                let run = || {
                    let mut table = begin();
                    let reply = table.engine.ready().unwrap().0;
                    let mut played = table.moves.clone();
                    played.push(table.write(reply));
                    let t = turn(&played, 3_000);
                    table = table.follow(&t).unwrap();
                    let begun = Instant::now();
                    assert!(table.move_for(&t, &AtomicBool::new(false)).is_some());
                    tx.send(begun.elapsed()).unwrap();
                    let left = table.engine.clock().time[0];
                    assert!(
                        (1_000..=3_000).contains(&left),
                        "the clock of this turn: {left}"
                    );
                };
                let thread = std::thread::Builder::new().stack_size(STACK);
                thread.spawn_scoped(threads, run).unwrap();
            });
            let took = rx.recv().unwrap();
            assert_eq!(took < Duration::from_millis(10), at_once, "{took:?}");
        }
    }

    /// With the book it answers at once while it lasts, and searches after it; a move that is
    /// not in the book leaves the next one to the search as well.
    #[test]
    fn it_plays_from_the_book_and_then_searches() {
        let Some(net) = net() else { return };
        let mut game = Arc::new(Search::new(net, 16, false).with_book(0)).new_game();
        let mut played = |moves: &str| {
            let t = turn(&list(moves), 60_000);
            let begun = Instant::now();
            assert!(game.play(&t).is_some());
            begun.elapsed()
        };
        let searched = Duration::from_millis(200);
        assert!(played("e2e4 e7e5") < searched);
        assert!(played("e2e4 e7e5 g1f3 b8c6") < searched);
        assert!(played("e2e4 e7e5 g1f3 b8c6 h2h4 a7a5") > searched);
    }

    /// FAILS IF: a first move takes as long as the clock allows, or a later one is cut short.
    #[test]
    fn a_first_move_does_not_keep_the_other_side_waiting() {
        let line = ["e2e4", "e7e5", "g1f3"].map(String::from);
        let most = |n: usize| limits(&turn(&line[..n], 180_000)).move_time;
        assert_eq!([0, 1, 2, 3].map(most), [FIRST_MS, FIRST_MS, 0, 0]);

        let Some(net) = net() else { return };
        // On this clock a move would get minutes.
        let clock = turn(&line[..1], HOURS_3_MS - 1);
        let begun = Instant::now();
        let mut game = Search::new(net, 16, false).game(false);
        assert!(game.play(&clock).is_some());
        let took = begun.elapsed().as_millis() as i64;
        assert!(
            (FIRST_MS / 2..FIRST_MS + 2_000).contains(&took),
            "{took} ms"
        );
    }

    /// The reserve is full on a good clock or with an increment, and leaves a fifth of
    /// a low clock to think.
    #[test]
    fn the_reserve_shrinks_on_a_low_clock() {
        let reserve = |left, increment| {
            let mut t = turn(&[], left);
            t.clock = Some([Clock { left, increment }; 2]);
            overhead(&t, 300)
        };
        assert_eq!([60_000, 29_500].map(|left| reserve(left, 0)), [300, 300]);
        assert_eq!(
            [23_000, 2_600, 0].map(|left| reserve(left, 0)),
            [200, 20, 0]
        );
        assert_eq!(reserve(2_000, 2_000), 300);
        assert_eq!(overhead(&turn(&[], 60_000), 10), 10);
        for left in (1_000..60_000).step_by(100) {
            assert!(52 * reserve(left, 0) <= left as i64 * 4 / 5, "{left}");
        }
    }

    /// The engine plans to think on a low clock, where the full reserve left it a
    /// millisecond.
    #[test]
    fn it_thinks_on_a_low_clock() {
        let planned = |left, reserve| {
            let mut plan = TimeManagement::default();
            // The time adjustment of a game that began with a minute.
            let mut adjust = 1.1;
            let mut limits = limits(&turn(&[], left));
            plan.init(&mut limits, 0, 60, (reserve, 0, false), &mut adjust);
            plan.optimum
        };
        for left in [5_000, 10_000, 15_000] {
            assert_eq!(planned(left, 300), 1);
            let plan = planned(left, overhead(&turn(&[], left), 300));
            assert!(plan > left as i64 / 300, "{plan} ms of {left}");
            assert!(plan < left as i64 / 50, "{plan} ms of {left}");
        }
    }

    /// Ten seconds stay out of the plan until time gets short. A clock with an
    /// increment is planned with whole.
    #[test]
    fn it_keeps_ten_seconds_of_a_clock_without_an_increment() {
        let plan = |left, increment| to_plan(Clock { left, increment }).left;
        let kept = [300_000, 30_000, 15_000, 9_000, 0].map(|left| plan(left, 0));
        assert_eq!(kept, [290_000, 20_000, 7_500, 4_500, 0]);
        assert_eq!(plan(300_000, 2_000), 300_000);
        assert_eq!(limits(&turn(&[], 300_000)).time, [290_000; 2]);
    }

    /// Five minutes without an increment last for a very long game, though every move
    /// loses 80 ms on its way and every tenth takes much longer than planned.
    #[test]
    fn five_minutes_last_for_two_hundred_moves() {
        let (mut left, mut adjust) = (300_000, -1.0);
        for n in 1..=200 {
            let t = turn(&[], left);
            let mut plan = TimeManagement::default();
            let reserve = (overhead(&t, 300), 0, false);
            plan.init(&mut limits(&t), 0, 2 * n, reserve, &mut adjust);
            let think = match n % 10 {
                0 => plan.maximum.min(4 * plan.optimum),
                _ => plan.optimum,
            };
            let used = think as u64 + 80;
            assert!(used < left, "out of time at move {n}");
            left -= used;
        }
    }

    /// Mate in one is played, there is no move after mate, and a takeback or a
    /// game picked up in the middle starts over from the moves given.
    #[test]
    fn it_follows_the_moves_it_is_given() {
        let Some(net) = net() else { return };
        let mut game = Arc::new(Search::new(net, 16, true)).new_game();
        let to_mate = list("e2e4 e7e5 d1h5 b8c6 f1c4 g8f6");
        let mate = |m: lichess_shakmaty::Move| m.to_string();
        let played = game.play(&turn(&to_mate, 5_000)).map(mate);
        assert_eq!(played.as_deref(), Some("Qh5xf7"));
        let mated = [to_mate.clone(), list("h5f7")].concat();
        assert_eq!(game.play(&turn(&mated, 5_000)), None);
        // Two moves back: Black to move is not mated and defends f7.
        let back = game.play(&turn(&to_mate[..5], 5_000)).expect("a move");
        assert!(turn(&to_mate[..5], 1).pos.legal_moves().contains(&back));
        let again = game.play(&turn(&to_mate, 5_000)).map(mate);
        assert_eq!(again.as_deref(), Some("Qh5xf7"));
    }

    #[test]
    fn castling_goes_both_ways_through_the_bridge() {
        let Some(net) = net() else { return };
        let net = Arc::new(net);
        let moves = list("e2e4 e7e5 g1f3 b8c6 f1c4 f8c5 e1g1 g8f6");
        let t = turn(&moves, 1_000);
        let mut table = Table::set_up(&net, how(0), &t).expect("a legal line");
        let castles = list("d2d3 e8g8");
        let after = turn(&[moves, castles].concat(), 1_000);
        table = table.follow(&after).expect("the game goes on");
        let fen = table.engine.game().fen();
        assert!(fen.starts_with("r1bq1rk1/pppp1ppp/2n2n2/"), "{fen}");
    }

    #[test]
    fn the_clock_becomes_limits() {
        let mut t = turn(&[], 5_000);
        let clocks = [(5_000, 2_000), (0, 2_000)];
        t.clock = Some(clocks.map(|(left, increment)| Clock { left, increment }));
        let l = limits(&t);
        let expected = ([5_000, 1], [2_000; 2], FIRST_MS);
        assert_eq!((l.time, l.inc, l.move_time), expected);
        for clock in [
            None,
            Some(
                [Clock {
                    left: HOURS_3_MS,
                    increment: 0,
                }; 2],
            ),
        ] {
            t.clock = clock;
            let l = limits(&t);
            assert_eq!((l.time, l.move_time), ([0; 2], UNTIMED_MS));
        }
    }

    /// The stake reaches the engine of the game, and is off unless it is set.
    #[test]
    fn the_stake_reaches_the_engine() {
        let Some(net) = net() else { return };
        for stake in [0, 60] {
            let t = turn(&[], 5_000);
            let table = Table::set_up(&net, how(stake), &t).expect("a legal line");
            assert_eq!(table.engine.temper.stake, stake);
        }
        assert_eq!(Search::new(net, 1, true).stake, 0);
    }

    /// FAILS IF: the setting does not reach the engine, or a game with several threads does not
    /// stop thinking ahead when it has to move.
    #[test]
    fn a_game_thinks_with_as_many_threads_as_it_is_told() {
        let Some(net) = net() else { return };
        for threads in [1, 3] {
            let how = How { threads, ..how(0) };
            let table = Table::set_up(&net, how, &turn(&[], 5_000)).expect("a legal line");
            assert_eq!(table.engine.threads(), threads);
        }
        let mut search = Search::new(net, 1, true);
        assert_eq!(search.threads, 1);
        search.threads = 3;
        let mut game = search.game(true);
        let mut moves = Vec::new();
        for _ in 0..8 {
            let t = turn(&moves, 3_000);
            let begun = Instant::now();
            let m = game.play(&t).expect("a move");
            assert!(begun.elapsed() < Duration::from_secs(3));
            moves.push(
                m.to_uci(lichess_shakmaty::CastlingMode::Standard)
                    .to_string(),
            );
            let pos = turn(&moves, 0).pos;
            let reply = pos.legal_moves().last().expect("a reply").clone();
            moves.push(
                reply
                    .to_uci(lichess_shakmaty::CastlingMode::Standard)
                    .to_string(),
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}
