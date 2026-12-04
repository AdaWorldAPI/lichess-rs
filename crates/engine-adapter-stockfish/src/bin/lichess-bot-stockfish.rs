//! The deployable bot: the lichess-bot event loop driving the NNUE-backed
//! [`L1Static`] engine. Needs `LICHESS_BOT_TOKEN` (a `bot:play` token of an
//! upgraded BOT account) and `STOCKFISH_NET` (path to the `.nnue` file);
//! both come from the environment and are never committed.

use std::sync::Arc;

use engine_adapter_stockfish::L1Static;

#[tokio::main]
async fn main() {
    let engine = match L1Static::from_env() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("fatal: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = lichess_bot::run(Arc::new(engine)).await {
        eprintln!("fatal: {e}");
        std::process::exit(1);
    }
}
