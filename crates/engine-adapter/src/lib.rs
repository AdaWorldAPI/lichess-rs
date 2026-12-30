//! engine-adapter — the `Engine` trait every lichess-rs mover implements.
//!
//! This crate is deliberately dependency-light (crates.io `shakmaty` only) so
//! the default workspace builds standalone. Real strength lives in adapters:
//!
//! - [`MaterialGreedy`] (here) — a toy one-ply material grabber, the
//!   zero-dependency default that keeps the bot loop testable.
//! - `L1Static` (in `crates/engine-adapter-stockfish`, sibling-requiring) —
//!   argmax over legal moves of the mover-POV static NNUE eval from
//!   `stockfish-rs`.
//!
//! Iron rule 2 (see `CLAUDE.md`): no strength claim about any `Engine` impl
//! is asserted here or anywhere — ELO is measured on the live BOT account,
//! with game count + rating deviation attached.

// Re-exported so downstream adapters (engine-adapter-stockfish) can name THIS
// crate's shakmaty (registry =0.30.0) distinctly from the AdaWorldAPI fork
// (0.30.1) that stockfish-rs path-deps — the two are different packages with
// incompatible `Chess`/`Move` types, bridged at the adapter boundary.
pub use shakmaty;

use std::sync::Arc;

use shakmaty::{Chess, Color, Move, Position, Role};

/// What an engine is told when it has to move in a game.
#[derive(Clone, Debug)]
pub struct Turn {
    /// `startpos` or the FEN the game began with.
    pub initial_fen: String,
    /// All moves so far in UCI, castling as the king's move (`e1g1`).
    pub moves: Vec<String>,
    /// The position after them.
    pub pos: Chess,
    /// The other player's name.
    pub opponent: String,
    /// The time left and the increment, in milliseconds, White's first. `None`
    /// for a game without a clock.
    pub clock: Option<[Clock; 2]>,
}

/// A game that came to its end over the board, for an engine that learns from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    /// The other player's name.
    pub opponent: String,
    /// The side the engine played.
    pub us: Color,
    /// `startpos` or the FEN the game began with.
    pub initial_fen: String,
    /// All moves in UCI, as in [`Turn::moves`].
    pub moves: Vec<String>,
    /// White's result, in thousandths of a point.
    pub result: i32,
    /// What the ratings led to expect of White, in thousandths of a point.
    pub expected: i32,
}

/// One side's clock, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub left: u64,
    pub increment: u64,
}

impl Turn {
    /// The clock of the side to move.
    pub fn own_clock(&self) -> Option<Clock> {
        let [white, black] = self.clock?;
        Some(match self.pos.turn() {
            Color::White => white,
            Color::Black => black,
        })
    }
}

/// One game being played. It may think between two calls, on the opponent's
/// time; dropping it ends that.
pub trait Game: Send {
    /// The move to play, or `None` when there is none. Blocks while it thinks.
    fn play(&mut self, turn: &Turn) -> Option<Move>;
}

/// A game of an engine that only knows positions.
struct Plain<E: ?Sized>(Arc<E>);

impl<E: Engine + Send + Sync + ?Sized> Game for Plain<E> {
    fn play(&mut self, turn: &Turn) -> Option<Move> {
        self.0.best_move(&turn.pos)
    }
}

/// A chess mover: given a position, produce a move (or `None` when terminal).
///
/// Implementations must be pure with respect to the position argument — all
/// engine state (networks, tables, clocks) lives behind `&self`. The bot loop
/// holds engines as `Arc<dyn Engine + Send + Sync>`.
pub trait Engine {
    /// Best move for the side to move, or `None` if the position is terminal
    /// (checkmate/stalemate) or the engine cannot produce a legal move.
    fn best_move(&self, pos: &Chess) -> Option<Move>;

    /// Human-readable engine name (shows up in logs and, eventually, in the
    /// per-engine measurement ledger).
    fn name(&self) -> &str;

    /// Begin a game. An engine that remembers the game, or uses the clock, has
    /// its own; the default asks [`best_move`](Self::best_move) every time.
    fn new_game(self: Arc<Self>) -> Box<dyn Game>
    where
        Self: Send + Sync + 'static,
    {
        Box::new(Plain(self))
    }

    /// Learn from a game that is over. An engine that does not has nothing to do.
    fn finished(&self, _game: Finished) {}
}

/// Toy default engine: grab the most valuable capture/promotion available,
/// otherwise play the last legal move shakmaty generates. Exists so the
/// workspace builds and the bot loop is exercisable with zero sibling
/// checkouts and zero network weights. It is deliberately weak; its only
/// contract is "always returns a legal move in a non-terminal position".
pub struct MaterialGreedy;

impl MaterialGreedy {
    /// Material swing of a move: captured value ×10 plus promotion gain.
    /// Quiet moves score 0.
    fn gain(m: Move) -> i32 {
        let victim = m.capture().map(Self::value).unwrap_or(0);
        let promo = m.promotion().map(Self::value).unwrap_or(0);
        victim * 10 + promo
    }

    fn value(role: Role) -> i32 {
        match role {
            Role::Pawn => 1,
            Role::Knight | Role::Bishop => 3,
            Role::Rook => 5,
            Role::Queen => 9,
            Role::King => 100, // only reachable as a capture victim in broken positions
        }
    }
}

impl Engine for MaterialGreedy {
    fn best_move(&self, pos: &Chess) -> Option<Move> {
        pos.legal_moves()
            .iter()
            .copied()
            .max_by_key(|m| Self::gain(*m))
    }

    fn name(&self) -> &str {
        "material-greedy"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shakmaty::{fen::Fen, CastlingMode, Square};

    fn parse(fen: &str) -> Chess {
        fen.parse::<Fen>()
            .expect("valid FEN")
            .into_position(CastlingMode::Standard)
            .expect("legal position")
    }

    #[test]
    fn returns_a_legal_move_from_startpos() {
        let pos = Chess::default();
        let m = MaterialGreedy
            .best_move(&pos)
            .expect("startpos is not terminal");
        assert!(pos.legal_moves().contains(&m));
    }

    #[test]
    fn prefers_the_queen_capture() {
        // White Qd1 vs Black Qd5 on an open d-file: the greedy engine must
        // take the queen (same fixture stockfish-rs's search tests use).
        let pos = parse("4k3/8/8/3q4/8/8/8/3QK3 w - - 0 1");
        let m = MaterialGreedy.best_move(&pos).expect("moves exist");
        assert_eq!(m.to(), Square::D5);
        assert!(m.capture().is_some());
    }

    #[test]
    fn terminal_position_yields_none() {
        // Fool's mate final position: White is checkmated, no legal moves.
        let pos = parse("rnb1kbnr/pppp1ppp/8/4p3/6Pq/5P2/PPPPP2P/RNBQKBNR w KQkq - 1 3");
        assert!(MaterialGreedy.best_move(&pos).is_none());
    }
}
