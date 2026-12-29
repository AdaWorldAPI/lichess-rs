//! The deployable bot: the lichess-bot event loop driving [`Search`], the
//! Stockfish search on the NNUE net. Needs `LICHESS_BOT_TOKEN` (a `bot:play`
//! token of an upgraded BOT account) and `STOCKFISH_NET_2` (path to the `.nnue`
//! file); both come from the environment and are never committed.
//! `STOCKFISH_ENGINE=static` plays the old [`L1Static`], one move ahead without a
//! search, the floor of the measurement ladder.

use std::sync::Arc;

use engine_adapter_stockfish::{L1Error, L1Static, Search};
use lichess_bot::Engine;

fn engine() -> Result<Arc<dyn Engine + Send + Sync>, L1Error> {
    if std::env::var("STOCKFISH_ENGINE").as_deref() == Ok("static") {
        return Ok(Arc::new(L1Static::from_env()?));
    }
    Ok(Arc::new(Search::from_env()?))
}

#[tokio::main]
async fn main() {
    let engine = match engine() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("fatal: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = lichess_bot::run(engine).await {
        eprintln!("fatal: {e}");
        std::process::exit(1);
    }
}
