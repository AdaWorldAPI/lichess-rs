//! lichess-bot — the BOT ELO endgame event loop (skeleton).
//!
//! Flow: `LICHESS_BOT_TOKEN` (env only, iron rule 7) → `GET /api/account`
//! (learn our id) → hold `GET /api/stream/event` open → accept standard
//! challenges → one tokio task per game driving the per-game stream through
//! the [`engine_adapter::Engine`] trait → submit moves.
//!
//! The engine is the caller's: [`run`] takes any `Arc<dyn Engine>`. The
//! `lichess-bot` binary passes [`engine_adapter::MaterialGreedy`]
//! (dependency-free toy, keeps the workspace standalone); the
//! `lichess-bot-stockfish` binary in the detached
//! `crates/engine-adapter-stockfish` passes the NNUE-backed `L1Static`.
//!
//! This is a harness SKELETON: everything marked `TODO(probe-first)` is
//! unverified against the live API. ELO claims come from played games only
//! (iron rule 2), never from this code existing.

pub mod api;
pub mod game;

use std::sync::Arc;

pub use engine_adapter::Engine;
use futures_util::StreamExt;

pub use api::BotError;
use api::{BotClient, Challenge, GameEventInfo, NdjsonLines};

/// Reconnect backoff for the account event stream, seconds.
const BACKOFF_SECS: [u64; 4] = [2, 4, 8, 16];

/// Run the bot forever with `engine`: authenticate with `LICHESS_BOT_TOKEN`,
/// hold the account event stream open, play every accepted game. Returns
/// only on a configuration or authentication error.
pub async fn run(engine: Arc<dyn Engine + Send + Sync>) -> Result<(), BotError> {
    let token = std::env::var("LICHESS_BOT_TOKEN").map_err(|_| {
        BotError::Config(
            "LICHESS_BOT_TOKEN is not set. Create a `bot:play`-scoped token on an \
             upgraded BOT account and export it (env only — never commit it)."
                .to_string(),
        )
    })?;
    let bot = Arc::new(BotClient::new(token));

    let account = bot.account().await?;
    println!(
        "authenticated as {} (id={}), engine={}",
        account.username,
        account.id,
        engine.name()
    );

    // Hold the account event stream open; reconnect with bounded backoff
    // (iron rule 6: never hammer the endpoint).
    let mut backoff = 0usize;
    loop {
        match event_loop(&bot, &engine, &account.id).await {
            Ok(()) => {
                println!("event stream closed cleanly; reconnecting");
                backoff = 0;
            }
            Err(e) => {
                eprintln!("event stream error: {e}");
                backoff = (backoff + 1).min(BACKOFF_SECS.len() - 1);
            }
        }
        let secs = BACKOFF_SECS[backoff];
        println!("reconnecting in {secs}s");
        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
    }
}

/// One pass over the account event stream, until it closes or errors.
async fn event_loop(
    bot: &Arc<BotClient>,
    engine: &Arc<dyn Engine + Send + Sync>,
    our_id: &str,
) -> Result<(), BotError> {
    let resp = bot.open_event_stream().await?;
    println!("event stream open");
    let mut stream = resp.bytes_stream();
    let mut lines = NdjsonLines::new();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| BotError::Http(e.to_string()))?;
        for line in lines.push(&chunk) {
            let v: serde_json::Value = serde_json::from_str(&line)?;
            match v.get("type").and_then(|t| t.as_str()) {
                Some("challenge") => {
                    let Some(payload) = v.get("challenge") else {
                        eprintln!("challenge event without payload: {line}");
                        continue;
                    };
                    let c: Challenge = serde_json::from_value(payload.clone())?;
                    on_challenge(bot, &c).await;
                }
                Some("gameStart") => {
                    let Some(payload) = v.get("game") else {
                        eprintln!("gameStart event without payload: {line}");
                        continue;
                    };
                    let info: GameEventInfo = serde_json::from_value(payload.clone())?;
                    let Some(game_id) = info.id().map(str::to_string) else {
                        eprintln!("gameStart without a game id: {line}");
                        continue;
                    };
                    println!("gameStart: {game_id}");
                    let bot = Arc::clone(bot);
                    let engine = Arc::clone(engine);
                    let our_id = our_id.to_string();
                    tokio::spawn(async move {
                        if let Err(e) = game::play_game(bot, engine, our_id, game_id.clone()).await
                        {
                            eprintln!("[{game_id}] game task failed: {e}");
                        }
                    });
                }
                Some("gameFinish") => {
                    // Rating movement lands on the account after this; the
                    // measurement ledger (game count + rating deviation) is
                    // queued work — see README § Measurement.
                    println!("gameFinish: {line}");
                }
                Some(other) => {
                    println!("ignoring event type={other}");
                }
                None => {
                    println!("ignoring untyped event line");
                }
            }
        }
    }
    Ok(())
}

/// Challenge policy (iron rule 6 — bot etiquette): accept standard-variant
/// challenges, decline everything else with an honest reason. Rated standard
/// challenges are the ELO measurement vehicle, so they are accepted.
async fn on_challenge(bot: &BotClient, c: &Challenge) {
    let who = c
        .challenger
        .as_ref()
        .map(|u| match &u.title {
            Some(title) => format!("{} ({title})", u.id),
            None => u.id.clone(),
        })
        .unwrap_or_else(|| "<open>".to_string());
    if c.variant.key == "standard" {
        println!(
            "accepting challenge {} from {who} (rated={}, speed={})",
            c.id, c.rated, c.speed
        );
        if let Err(e) = bot.accept_challenge(&c.id).await {
            eprintln!("accept {} failed: {e}", c.id);
        }
    } else {
        println!(
            "declining challenge {} from {who}: variant={}",
            c.id, c.variant.key
        );
        if let Err(e) = bot.decline_challenge(&c.id, "variant").await {
            eprintln!("decline {} failed: {e}", c.id);
        }
    }
}
