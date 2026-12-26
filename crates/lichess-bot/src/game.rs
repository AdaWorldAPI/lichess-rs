//! Per-game loop: stream `gameFull`/`gameState` lines, reconstruct the
//! position with shakmaty, and when it is our turn ask the [`Engine`] for a
//! move and submit it.

use std::sync::Arc;

use engine_adapter::{Clock, Engine, Game, Turn};
use futures_util::StreamExt;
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

/// What stays the same for a whole game.
struct Setup {
    initial_fen: String,
    color: Color,
    timed: bool,
}

/// React to one `gameState`: if the game is running and it is our turn,
/// compute and submit a move. Returns the engine's game while it goes on.
async fn on_state(
    bot: &BotClient,
    mut game: Box<dyn Game>,
    game_id: &str,
    setup: &Setup,
    state: &GameState,
) -> Result<Option<Box<dyn Game>>, BotError> {
    if !state.is_running() {
        println!("[{game_id}] game over: status={}", state.status);
        return Ok(None);
    }
    let (pos, moves) = position_after(&setup.initial_fen, &state.moves)?;
    if pos.turn() != setup.color {
        return Ok(Some(game)); // opponent to move; wait for the next line
    }
    let clock = |left, increment| Clock { left, increment };
    let turn = Turn {
        initial_fen: setup.initial_fen.clone(),
        moves,
        pos: pos.clone(),
        clock: setup.timed.then_some([
            clock(state.wtime, state.winc),
            clock(state.btime, state.binc),
        ]),
    };
    // A search takes seconds; the other games go on meanwhile.
    let (game, best) = tokio::task::spawn_blocking(move || {
        let best = game.play(&turn);
        (game, best)
    })
    .await
    .map_err(|e| BotError::Game(format!("the engine failed: {e}")))?;
    match best {
        Some(m) => {
            let uci = m.to_uci(pos.castles().mode()).to_string();
            println!(
                "[{game_id}] plays {uci} (wtime={}ms btime={}ms)",
                state.wtime, state.btime
            );
            bot.play_move(game_id, &uci).await?;
        }
        None => {
            // Terminal locally but stream says running — let the server's
            // next gameState resolve it rather than guessing.
            println!("[{game_id}] no legal move locally; awaiting server state");
        }
    }
    Ok(Some(game))
}

/// Drive one game to completion over its ndjson stream.
///
/// First line is `gameFull`; every subsequent line is `gameState` (or
/// `chatLine`/`opponentGone`, which are ignored here).
/// TODO(probe-first): verify against live API that `gameFull` is always the
/// first line on (re)connect, including mid-game reconnects.
pub async fn play_game(
    bot: Arc<BotClient>,
    engine: Arc<dyn Engine + Send + Sync>,
    our_id: String,
    game_id: String,
) -> Result<(), BotError> {
    let resp = bot.open_game_stream(&game_id).await?;
    let mut stream = resp.bytes_stream();
    let mut lines = NdjsonLines::new();

    let mut game = engine.new_game();
    let mut setup: Option<Setup> = None;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| BotError::Http(e.to_string()))?;
        for line in lines.push(&chunk) {
            let v: serde_json::Value = serde_json::from_str(&line)?;
            match v.get("type").and_then(|t| t.as_str()) {
                Some("gameFull") => {
                    let full: GameFull = serde_json::from_value(v)?;
                    let color = our_color(&full, &our_id)?;
                    println!(
                        "[{game_id}] gameFull: {} vs {}, we are {color:?}, initialFen={}",
                        describe_player(&full.white),
                        describe_player(&full.black),
                        full.initial_fen
                    );
                    let s = setup.insert(Setup {
                        initial_fen: full.initial_fen,
                        color,
                        timed: full.clock.is_some(),
                    });
                    match on_state(&bot, game, &game_id, s, &full.state).await? {
                        Some(on) => game = on,
                        None => return Ok(()),
                    }
                }
                Some("gameState") => {
                    let Some(setup) = &setup else {
                        return Err(BotError::Game(
                            "gameState before gameFull on game stream".to_string(),
                        ));
                    };
                    let state: GameState = serde_json::from_value(v)?;
                    match on_state(&bot, game, &game_id, setup, &state).await? {
                        Some(on) => game = on,
                        None => return Ok(()),
                    }
                }
                Some(other) => {
                    // chatLine / opponentGone / future kinds — observed, ignored.
                    println!("[{game_id}] ignoring stream line type={other}");
                }
                None => {
                    println!("[{game_id}] ignoring untyped stream line");
                }
            }
        }
    }
    // Stream closed without a terminal status: the caller's event loop will
    // see gameFinish (or a re-gameStart) on the account stream.
    println!("[{game_id}] game stream closed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use shakmaty::Square;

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
