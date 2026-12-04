//! lichess-bot with the dependency-free `MaterialGreedy` engine. The NNUE
//! engine runs through the `lichess-bot-stockfish` binary in the detached
//! `crates/engine-adapter-stockfish` (it needs the sibling checkouts).

use std::sync::Arc;

use engine_adapter::MaterialGreedy;

#[tokio::main]
async fn main() {
    if let Err(e) = lichess_bot::run(Arc::new(MaterialGreedy)).await {
        eprintln!("fatal: {e}");
        std::process::exit(1);
    }
}
