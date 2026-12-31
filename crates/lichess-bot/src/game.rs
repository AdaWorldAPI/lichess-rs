//! Per-game loop: stream `gameFull`/`gameState` lines, reconstruct the
//! position with shakmaty, and when it is our turn ask the [`Engine`] for a
//! move and submit it.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use engine_adapter::{Clock, Engine, Finished, Game, Turn};
use futures_util::{FutureExt, StreamExt};
use shakmaty::{fen::Fen, uci::UciMove, CastlingMode, Chess, Color, Position};

use crate::api::{BotClient, BotError, GameFull, GameState, NdjsonLines};

/// Rebuild the position after `moves` (space-separated UCI) from
/// `initial_fen` (`"startpos"` or a FEN). Every move in the stream is
/// validated against shakmaty legality — a mismatch is a hard error, never a
/// silent skip (the stream is the ground truth; diverging from it means our
/// local board is wrong).
///
/// The moves come back beside the position, castling always written as the
/// king's move.
pub fn position_after(initial_fen: &str, moves: &str) -> Result<(Chess, Vec<String>), BotError> {
    let mut played = Vec::new();
    let mut pos: Chess = if initial_fen == "startpos" || initial_fen.is_empty() {
        Chess::default()
    } else {
        initial_fen
            .parse::<Fen>()
            .map_err(|e| BotError::Game(format!("bad initialFen {initial_fen:?}: {e}")))?
            .into_position(CastlingMode::Standard)
            .map_err(|e| BotError::Game(format!("illegal initialFen {initial_fen:?}: {e}")))?
    };
    for uci_str in moves.split_whitespace() {
        let uci: UciMove = uci_str
            .parse()
            .map_err(|e| BotError::Game(format!("bad UCI {uci_str:?}: {e}")))?;
        let m = uci
            .to_move(&pos)
            .map_err(|e| BotError::Game(format!("illegal UCI {uci_str:?}: {e}")))?;
        played.push(m.to_uci(CastlingMode::Standard).to_string());
        pos = pos
            .play(m)
            .map_err(|e| BotError::Game(format!("unplayable UCI {uci_str:?}: {e}")))?;
    }
    Ok((pos, played))
}

/// Human-readable description of one player slot (bot/human name, or the
/// Stockfish-AI level lichess substitutes when no account is behind a slot).
fn describe_player(p: &crate::api::GamePlayer) -> String {
    if let Some(name) = &p.name {
        name.clone()
    } else if let Some(level) = p.ai_level {
        format!("lichess-AI-level-{level}")
    } else {
        "<unknown>".to_string()
    }
}

/// Which color we hold in this game, from the `gameFull` player slots.
fn our_color(full: &GameFull, our_id: &str) -> Result<Color, BotError> {
    if full.white.id.as_deref() == Some(our_id) {
        Ok(Color::White)
    } else if full.black.id.as_deref() == Some(our_id) {
        Ok(Color::Black)
    } else {
        Err(BotError::Game(format!(
            "account {our_id:?} is neither player in game {}",
            full.id
        )))
    }
}

/// White's result and what to expect of it with these ratings, in thousandths of a point,
/// if the game was decided over the board. One on time or broken off says nothing about the
/// moves.
fn learned(state: &GameState, ratings: [Option<i32>; 2]) -> Option<(i32, i32)> {
    let result = match (state.status.as_str(), state.winner.as_deref()) {
        ("mate" | "resign", Some("white")) => 1000,
        ("mate" | "resign", Some("black")) => 0,
        ("draw" | "stalemate", _) => 500,
        _ => return None,
    };
    let expected = match ratings {
        [Some(white), Some(black)] => 1000.0 / (1.0 + 10f64.powf(f64::from(black - white) / 400.0)),
        _ => 500.0,
    };
    Some((result, expected.round() as i32))
}

/// What stays the same for a whole game.
struct Setup {
    initial_fen: String,
    color: Color,
    timed: bool,
    opponent: String,
    /// White's first.
    ratings: [Option<i32>; 2],
}

/// A game, and what of it outlasts a stream.
struct Played {
    bot: Arc<BotClient>,
    engine: Arc<dyn Engine + Send + Sync>,
    our_id: String,
    id: String,
    /// The engine's game, away while it thinks.
    game: Option<Box<dyn Game>>,
    /// The last answer of the engine, and the moves of the game it is for. When it could not
    /// be sent and the game still stands there, it is not thought about again.
    answer: Option<(String, String)>,
}

/// Whether one of these lines says how the game stands.
fn has_state(lines: &VecDeque<String>) -> bool {
    lines.iter().any(|l| l.contains(r#""gameState""#))
}

/// Failures in a row, after which a game is given up: some eight minutes of trying.
const MOST_FAILURES: u32 = 20;
/// A stream that lasted this long was a good one.
const LASTED: Duration = Duration::from_secs(10);

/// How long to wait before a game's stream is opened again. Our clock may be running, so
/// not long at first; but a minute at least after "too many requests", as lichess asks.
fn again(failures: u32, error: Option<&BotError>) -> Duration {
    match error {
        Some(BotError::TooMany(least)) => Duration::from_secs(60).max(*least),
        _ => Duration::from_secs((1 << failures.saturating_sub(1).min(5)).min(30)),
    }
}

/// Drive one game to its end. When the connection breaks, or a move is refused, the stream
/// is opened again: it begins with the whole game as it stands, so whatever was missed is
/// in there, also that the game is over.
pub async fn play_game(
    bot: Arc<BotClient>,
    engine: Arc<dyn Engine + Send + Sync>,
    our_id: String,
    game_id: String,
) -> Result<(), BotError> {
    let mut played = Played {
        bot,
        engine,
        our_id,
        id: game_id,
        game: None,
        answer: None,
    };
    let mut failures = 0;
    loop {
        let begun = Instant::now();
        let error = match played.follow().await {
            Ok(true) => return Ok(()),
            Ok(false) => None,
            Err(e @ (BotError::Http(_) | BotError::Api(_) | BotError::TooMany(_))) => Some(e),
            // It would be the same again.
            Err(e) => return Err(e),
        };
        // The old bot closes the stream while it is still there. The newer one insists, and
        // does not count these: our clock may be running.
        if error.is_none() && played.bot.is_new() {
            println!("[{}] the game's stream was taken; again in 1s", played.id);
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        failures = if begun.elapsed() >= LASTED {
            1
        } else {
            failures + 1
        };
        let pause = again(failures, error.as_ref());
        let error = error.unwrap_or(BotError::Http("the game's stream closed".into()));
        if failures >= MOST_FAILURES {
            return Err(error);
        }
        println!("[{}] {error}; again in {}s", played.id, pause.as_secs());
        tokio::time::sleep(pause).await;
    }
}

impl Played {
    /// Play for as long as the stream lasts. Whether the game is over.
    ///
    /// First line is `gameFull`; every subsequent line is `gameState` (or
    /// `chatLine`/`opponentGone`, which are ignored here).
    async fn follow(&mut self) -> Result<bool, BotError> {
        let resp = self.bot.open_game_stream(&self.id).await?;
        let mut stream = resp.bytes_stream();
        let mut lines = NdjsonLines::new();
        let mut waiting = VecDeque::new();
        let mut setup: Option<Setup> = None;
        let bot = Arc::clone(&self.bot);

        let lost = |e: reqwest::Error| BotError::Http(e.to_string());
        while let Some(chunk) = bot.heard(stream.next()).await? {
            waiting.extend(lines.push(&chunk.map_err(lost)?));
            while let Some(line) = waiting.pop_front() {
                let v: serde_json::Value = serde_json::from_str(&line)?;
                let state: GameState = match v.get("type").and_then(|t| t.as_str()) {
                    Some("gameFull") => {
                        let full: GameFull = serde_json::from_value(v)?;
                        let color = our_color(&full, &self.our_id)?;
                        println!(
                            "[{}] gameFull: {} vs {}, we are {color:?}, initialFen={}",
                            self.id,
                            describe_player(&full.white),
                            describe_player(&full.black),
                            full.initial_fen
                        );
                        let other = match color {
                            Color::White => &full.black,
                            Color::Black => &full.white,
                        };
                        setup = Some(Setup {
                            opponent: describe_player(other),
                            ratings: [full.white.rating, full.black.rating],
                            initial_fen: full.initial_fen,
                            color,
                            timed: full.clock.is_some(),
                        });
                        full.state
                    }
                    Some("gameState") => serde_json::from_value(v)?,
                    Some(other) => {
                        // chatLine / opponentGone / future kinds — observed, ignored.
                        println!("[{}] ignoring stream line type={other}", self.id);
                        continue;
                    }
                    None => {
                        println!("[{}] ignoring untyped stream line", self.id);
                        continue;
                    }
                };
                let Some(setup) = &setup else {
                    return Err(BotError::Game(
                        "gameState before gameFull on game stream".to_string(),
                    ));
                };
                if self.is_over(setup, &state)? {
                    return Ok(true);
                }
                if has_state(&waiting) {
                    continue; // it goes on from a later one
                }
                let Some(uci) = self.think(setup, &state).await? else {
                    continue;
                };
                // The game may have gone on while the engine thought: another bot with this
                // account may have moved, such as the old one when a new version starts. A
                // move for the old position can be legal in the new one, and lichess would
                // take it. So hear first what has come, and with the stream gone, ask.
                while let Some(chunk) = stream.next().now_or_never() {
                    let Some(chunk) = chunk else {
                        return Ok(false);
                    };
                    waiting.extend(lines.push(&chunk.map_err(lost)?));
                }
                if has_state(&waiting) {
                    continue;
                }
                println!(
                    "[{}] plays {uci} (wtime={}ms btime={}ms)",
                    self.id, state.wtime, state.btime
                );
                bot.play_move(&self.id, &uci).await?;
            }
        }
        Ok(false)
    }

    /// Whether the game is over; if so, the engine learns how it ended.
    fn is_over(&self, setup: &Setup, state: &GameState) -> Result<bool, BotError> {
        if !state.is_running() {
            println!("[{}] game over: status={}", self.id, state.status);
            if let Some((result, expected)) = learned(state, setup.ratings) {
                let (_, moves) = position_after(&setup.initial_fen, &state.moves)?;
                self.engine.finished(Finished {
                    opponent: setup.opponent.clone(),
                    us: setup.color,
                    initial_fen: setup.initial_fen.clone(),
                    moves,
                    result,
                    expected,
                });
            }
        }
        Ok(!state.is_running())
    }

    /// Our move, when it is our turn.
    async fn think(
        &mut self,
        setup: &Setup,
        state: &GameState,
    ) -> Result<Option<String>, BotError> {
        let (pos, moves) = position_after(&setup.initial_fen, &state.moves)?;
        if pos.turn() != setup.color {
            return Ok(None); // opponent to move; wait for the next line
        }
        if let Some((_, uci)) = self.answer.as_ref().filter(|(at, _)| *at == state.moves) {
            return Ok(Some(uci.clone()));
        }
        let clock = |left, increment| Clock { left, increment };
        let turn = Turn {
            initial_fen: setup.initial_fen.clone(),
            moves,
            pos: pos.clone(),
            opponent: setup.opponent.clone(),
            clock: setup.timed.then_some([
                clock(state.wtime, state.winc),
                clock(state.btime, state.binc),
            ]),
        };
        let kept = self.game.take();
        let mut game = kept.unwrap_or_else(|| Arc::clone(&self.engine).new_game());
        // A search takes seconds; the other games go on meanwhile.
        let (game, best) = tokio::task::spawn_blocking(move || {
            let best = game.play(&turn);
            (game, best)
        })
        .await
        .map_err(|e| BotError::Game(format!("the engine failed: {e}")))?;
        self.game = Some(game);
        let Some(best) = best else {
            // Terminal locally but stream says running — let the server's
            // next gameState resolve it rather than guessing.
            println!("[{}] no legal move locally; awaiting server state", self.id);
            return Ok(None);
        };
        let uci = best.to_uci(pos.castles().mode()).to_string();
        self.answer = Some((state.moves.clone(), uci.clone()));
        Ok(Some(uci))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shakmaty::Square;

    #[test]
    fn a_stream_is_opened_again_soon_but_not_against_a_refusal() {
        let seconds = |n, e: Option<&BotError>| again(n, e).as_secs();
        assert_eq!(
            [1, 2, 3, 5, 6, 20].map(|n| seconds(n, None)),
            [1, 2, 4, 16, 30, 30]
        );
        let refused = |least| BotError::TooMany(Duration::from_secs(least));
        assert_eq!(seconds(1, Some(&refused(0))), 60);
        assert_eq!(seconds(1, Some(&refused(90))), 90);
    }

    /// Only what was decided over the board counts, and against a stronger player a draw is
    /// more than expected.
    #[test]
    fn a_game_teaches_when_its_moves_decided_it() {
        let state = |status: &str, winner: Option<&str>| GameState {
            status: status.into(),
            winner: winner.map(String::from),
            ..serde_json::from_str("{}").unwrap()
        };
        let even = [Some(2800); 2];
        let of = |status, winner| learned(&state(status, winner), even).map(|l| l.0);
        assert_eq!(of("mate", Some("white")), Some(1000));
        assert_eq!(of("resign", Some("black")), Some(0));
        assert_eq!([of("draw", None), of("stalemate", None)], [Some(500); 2]);
        for status in ["outoftime", "aborted", "timeout", "started"] {
            assert_eq!(of(status, Some("white")), None, "{status}");
        }
        let draw = state("draw", None);
        assert_eq!(learned(&draw, [Some(2400), Some(2800)]), Some((500, 91)));
        assert_eq!(learned(&draw, [None, Some(2800)]), Some((500, 500)));
    }

    #[test]
    fn position_after_replays_moves() {
        let (pos, _) = position_after("startpos", "e2e4 e7e5 g1f3").expect("legal sequence");
        assert_eq!(pos.turn(), Color::Black);
        assert_eq!(
            pos.board().piece_at(Square::F3),
            Some(Color::White.knight())
        );
    }

    #[test]
    fn position_after_accepts_custom_fen() {
        let (pos, _) =
            position_after("4k3/8/8/3q4/8/8/8/3QK3 w - - 0 1", "d1d5").expect("legal capture");
        assert_eq!(pos.turn(), Color::Black);
        assert_eq!(pos.board().piece_at(Square::D5), Some(Color::White.queen()));
    }

    /// lichess may write castling either way; the engine gets one.
    #[test]
    fn castling_is_always_the_kings_move() {
        let before = "e2e4 e7e5 g1f3 g8f6 f1c4 f8c5";
        for castles in ["e1g1", "e1h1"] {
            let (pos, moves) =
                position_after("startpos", &format!("{before} {castles}")).expect("legal sequence");
            assert_eq!(moves.last().map(String::as_str), Some("e1g1"));
            assert_eq!(pos.board().king_of(Color::White), Some(Square::G1));
        }
    }

    #[test]
    fn position_after_rejects_illegal_stream_moves() {
        assert!(position_after("startpos", "e2e5").is_err());
        assert!(position_after("not a fen", "").is_err());
    }
}
