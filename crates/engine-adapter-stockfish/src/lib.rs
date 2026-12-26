//! L1Static — the first stockfish-rs-backed [`Engine`]: argmax over legal
//! moves of the mover-POV static NNUE evaluation. No search, no clock — the
//! deliberately-weakest NNUE rung of the ELO ladder, so the measurement
//! curve starts from a known floor (iron rule 2: the rating is measured,
//! never asserted; this doc claims nothing about strength).
//!
//! ## POV convention (from the real stockfish-rs API)
//!
//! `stockfish_rs::eval::network_eval::evaluate(net, pos)` returns the NNUE
//! value in internal units, positive favouring the SIDE TO MOVE. After we
//! play move `m`, the side to move is the opponent — so the mover-POV score
//! of `m` is `-evaluate(net, pos.play(m))`.
//!
//! ## The two-shakmaty boundary
//!
//! `engine-adapter`'s trait speaks registry shakmaty `=0.30.0`;
//! `stockfish-rs` speaks the AdaWorldAPI fork (`0.30.1`, path dep). Same
//! name, different packages, incompatible types. The bridge is textual and
//! lossless: position crosses as FEN, the chosen move crosses back as UCI
//! and is re-validated against the caller's position. Deeper integrations
//! (search, clocks) should instead unify on the fork end to end — queued.

use engine_adapter::shakmaty as lichess_shakmaty; // registry =0.30.0 (trait types)
use engine_adapter::Engine;
use sf::Position as _;
use shakmaty as sf; // AdaWorldAPI fork 0.30.1 (stockfish-rs types)
use stockfish_rs::eval::network_eval::evaluate;
use stockfish_rs::net::loader::Network;

mod search;
pub use search::Search;

/// Errors constructing an [`L1Static`].
#[derive(Debug)]
pub enum L1Error {
    /// `STOCKFISH_NET` unset and no default net path exists.
    NetNotFound(String),
    /// Reading the net file failed.
    Io(String),
    /// `Network::from_bytes` rejected the container.
    Load(String),
}

impl std::fmt::Display for L1Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            L1Error::NetNotFound(m) => write!(f, "net not found: {m}"),
            L1Error::Io(m) => write!(f, "net read error: {m}"),
            L1Error::Load(m) => write!(f, "net load error: {m}"),
        }
    }
}

impl std::error::Error for L1Error {}

/// The net at `$STOCKFISH_NET` (the same env contract stockfish-rs's own
/// net-gated tests use).
fn load_net() -> Result<Network, L1Error> {
    let path = std::env::var("STOCKFISH_NET")
        .map_err(|_| L1Error::NetNotFound("STOCKFISH_NET is not set".to_string()))?;
    let bytes = std::fs::read(&path).map_err(|e| L1Error::Io(format!("{path}: {e}")))?;
    Network::from_bytes(&bytes).map_err(|e| L1Error::Load(format!("{e:?}")))
}

/// The registry's move for `uci`, validated against the caller's position, so a
/// bridge bug can never emit an illegal move.
fn uci_move(uci: &str, pos: &lichess_shakmaty::Chess) -> Option<lichess_shakmaty::Move> {
    let uci: lichess_shakmaty::uci::UciMove = uci.parse().ok()?;
    uci.to_move(pos).ok()
}

/// Static-eval argmax engine over the loaded NNUE network.
pub struct L1Static {
    net: Network,
}

impl L1Static {
    /// Load the net from `$STOCKFISH_NET` (the same env contract
    /// stockfish-rs's own net-gated tests use).
    pub fn from_env() -> Result<Self, L1Error> {
        Ok(Self { net: load_net()? })
    }

    /// Parse a `.nnue` byte image (delegates to the proven
    /// `stockfish_rs::net::loader::Network::from_bytes`, which asserts the
    /// container walks to EOF byte-exact).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, L1Error> {
        let net = Network::from_bytes(bytes).map_err(|e| L1Error::Load(format!("{e:?}")))?;
        Ok(Self { net })
    }
}

impl Engine for L1Static {
    fn best_move(&self, pos: &lichess_shakmaty::Chess) -> Option<lichess_shakmaty::Move> {
        // Registry position -> FEN -> fork position.
        let fen_str =
            lichess_shakmaty::fen::Fen::from_position(pos, lichess_shakmaty::EnPassantMode::Legal)
                .to_string();
        let sf_pos: sf::Chess = fen_str
            .parse::<sf::fen::Fen>()
            .ok()?
            .into_position(sf::CastlingMode::Standard)
            .ok()?;

        // Argmax of mover-POV static eval (evaluate() is side-to-move POV,
        // hence the negation on the child position).
        let mut best: Option<(i32, sf::Move)> = None;
        for m in sf_pos.legal_moves() {
            let Ok(child) = sf_pos.clone().play(m) else {
                continue; // legal_moves guarantees legality; stay graceful
            };
            let score = -evaluate(&self.net, &child);
            if best.is_none_or(|(s, _)| score > s) {
                best = Some((score, m));
            }
        }
        let (_, sf_move) = best?;

        // Fork move -> UCI -> registry move.
        uci_move(&sf_move.to_uci(sf_pos.castles().mode()).to_string(), pos)
    }

    fn name(&self) -> &str {
        "l1-static-nnue"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net_path() -> Option<std::path::PathBuf> {
        if let Ok(p) = std::env::var("STOCKFISH_NET") {
            let pb = std::path::PathBuf::from(p);
            return pb.exists().then_some(pb);
        }
        let pb = std::path::PathBuf::from("/workspace/networks/nn-1b6a82263149.nnue");
        pb.exists().then_some(pb)
    }

    /// Net-gated (skips when the gitignored 90 MB net is absent, same
    /// convention as stockfish-rs). L1Static must grab the hanging queen —
    /// the static eval alone suffices for a one-ply material win.
    #[test]
    fn l1_static_takes_the_hanging_queen() {
        let Some(path) = net_path() else {
            eprintln!("SKIP l1_static_takes_the_hanging_queen: net not found");
            return;
        };
        let bytes = std::fs::read(&path).expect("read net");
        let engine = L1Static::from_bytes(&bytes).expect("load net");

        let pos: lichess_shakmaty::Chess = "4k3/8/8/3q4/8/8/8/3QK3 w - - 0 1"
            .parse::<lichess_shakmaty::fen::Fen>()
            .expect("valid FEN")
            .into_position(lichess_shakmaty::CastlingMode::Standard)
            .expect("legal position");

        let m = engine.best_move(&pos).expect("moves exist");
        assert_eq!(m.to(), lichess_shakmaty::Square::D5, "takes the queen");
        assert!(m.capture().is_some());
    }
}
