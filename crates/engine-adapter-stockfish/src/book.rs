//! The opening book: what strong players play, corrected by the bot's own results against
//! the same opponent (`opening_book`).

use std::sync::Mutex;

use engine_adapter::shakmaty::Color as LichessColor;
use engine_adapter::{Finished, Turn};
use opening_book::{Book, Experience, Taste};
use shakmaty::{Chess, Color, Position as _};

const BOOK: &str = include_str!("../../../../stockfish-rs/crates/opening-book/book.tsv");
/// The bot's games until the end of 2026, as `ask_book` of `opening_book` reads them.
const GAMES: &str = include_str!("../games.tsv");

/// The book, and the games to learn from.
pub(crate) struct Openings {
    book: Book,
    games: Mutex<Vec<Finished>>,
    taste: Taste,
}

impl Openings {
    /// `sharp` as in [`Taste`].
    pub(crate) fn new(sharp: i32) -> Self {
        Openings {
            book: Book::read(BOOK).expect("the book can be read"),
            games: Mutex::new(GAMES.lines().filter_map(game).collect()),
            taste: Taste {
                sharp,
                champion: None,
            },
        }
    }

    pub(crate) fn learn(&self, game: Finished) {
        if standard(&game.initial_fen) {
            self.games.lock().unwrap().push(game);
        }
    }

    /// The move of the book in UCI, if it has one here.
    pub(crate) fn choose(&self, turn: &Turn) -> Option<String> {
        if !standard(&turn.initial_fen) {
            return None;
        }
        let mut pos = Chess::default();
        for uci in &turn.moves {
            // Out of the book is out of it: nothing further on is looked at.
            self.book.find(&pos)?;
            let uci: shakmaty::uci::UciMove = uci.parse().ok()?;
            pos.play_unchecked(uci.to_move(&pos).ok()?);
        }
        self.book.find(&pos)?;
        let us = pos.turn();
        let mut mine = Experience::new(&self.book, us);
        for game in self.games.lock().unwrap().iter() {
            let same = game.opponent.eq_ignore_ascii_case(&turn.opponent);
            if same && side(game.us) == us {
                mine.add(&self.book, &game.moves, game.result, game.expected);
            }
        }
        let choice = mine.choose(&self.book, &pos, self.taste)?;
        let why = if choice.learned { "learned" } else { "usual" };
        println!("book: {} ({why}) {}", choice.uci, choice.name);
        Some(choice.uci)
    }
}

fn standard(fen: &str) -> bool {
    fen.is_empty() || fen == "startpos"
}

fn side(us: LichessColor) -> Color {
    Color::from_white(us == LichessColor::White)
}

/// A line of [`GAMES`].
fn game(line: &str) -> Option<Finished> {
    let parts: Vec<&str> = line.split('\t').collect();
    let [opponent, us, result, expected, moves] = parts[..] else {
        return None;
    };
    Some(Finished {
        opponent: opponent.into(),
        us: LichessColor::from_white(us == "white"),
        initial_fen: "startpos".into(),
        moves: moves.split(' ').map(String::from).collect(),
        result: result.parse().ok()?,
        expected: expected.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_adapter::shakmaty::uci::UciMove;
    use engine_adapter::shakmaty::{Chess, Position as _};

    fn turn(opponent: &str, fen: &str, moves: &str) -> Turn {
        let mut pos = Chess::default();
        let moves: Vec<String> = moves.split_whitespace().map(String::from).collect();
        for uci in &moves {
            let m = uci.parse::<UciMove>().unwrap().to_move(&pos).unwrap();
            pos.play_unchecked(m);
        }
        Turn {
            initial_fen: fen.into(),
            moves,
            pos,
            opponent: opponent.into(),
            clock: None,
        }
    }

    #[test]
    fn it_knows_the_games_played_so_far() {
        let games = Openings::new(0).games.into_inner().unwrap();
        assert_eq!(games.len(), GAMES.lines().count());
        assert!(games.iter().any(|g| g.us == LichessColor::Black));
        assert!(games.iter().all(|g| g.moves.len() > 10));
    }

    /// Lost games make it play something else, against that opponent and with that side only.
    #[test]
    fn it_learns_from_an_opponent_what_to_play_against_it() {
        let openings = Openings::new(0);
        let first = |who: &str| openings.choose(&turn(who, "startpos", "")).unwrap();
        let usual = first("somebody");
        for _ in 0..5 {
            openings.learn(Finished {
                opponent: "Somebody".into(),
                us: LichessColor::White,
                initial_fen: "startpos".into(),
                moves: vec![usual.clone(), "e7e5".into(), "a2a3".into()],
                result: 0,
                expected: 500,
            });
        }
        assert_ne!(first("somebody"), usual);
        assert_eq!(first("another"), usual);
        let black = |who| openings.choose(&turn(who, "startpos", "e2e4"));
        assert_eq!(black("somebody"), black("another"));
    }

    /// In the Berlin Defence most strong players castle, which is often drawn.
    #[test]
    fn a_sharper_book_leaves_the_usual_way() {
        let berlin = turn("x", "startpos", "e2e4 e7e5 g1f3 b8c6 f1b5 g8f6");
        let plays = |sharp| Openings::new(sharp).choose(&berlin).unwrap();
        assert_eq!(plays(0), "e1g1");
        assert_eq!(plays(200), "d2d3");
    }

    #[test]
    fn it_is_silent_where_it_knows_nothing() {
        let openings = Openings::new(0);
        let of = |fen, moves| openings.choose(&turn("x", fen, moves));
        assert!(of("startpos", "e2e4 e7e5").is_some());
        assert_eq!(of("startpos", "e2e4 a7a6 h2h4 h7h5"), None);
        let fen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w - - 0 1";
        assert_eq!(of(fen, ""), None);
    }
}
