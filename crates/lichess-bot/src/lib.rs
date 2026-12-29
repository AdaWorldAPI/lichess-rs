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
//! `crates/engine-adapter-stockfish` passes an NNUE-backed engine.
//!
//! This is a harness SKELETON: everything marked `TODO(probe-first)` is
//! unverified against the live API. ELO claims come from played games only
//! (iron rule 2), never from this code existing.

pub mod api;
pub mod game;
pub mod seek;

use std::sync::Arc;

pub use engine_adapter::Engine;
use futures_util::StreamExt;
use tokio::sync::Semaphore;

pub use api::BotError;
use api::{BotClient, Challenge, GameEventInfo, NdjsonLines};
use seek::Seek;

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
    run_with(BotClient::new(token), engine, Seek::from_env()).await
}

/// [`run`] with a client of the caller's, such as one for a test server. With `seek` it
/// challenges other bots when it has no game.
pub async fn run_with(
    bot: BotClient,
    engine: Arc<dyn Engine + Send + Sync>,
    seek: Option<Seek>,
) -> Result<(), BotError> {
    let bot = Arc::new(bot);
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
    let seats = Arc::new(Semaphore::new(max_games()));
    if let Some(seek) = seek {
        let (bot, free) = (Arc::clone(&bot), Arc::clone(&seats));
        tokio::spawn(seek::seek_games(bot, free, max_games(), seek));
    }
    loop {
        match event_loop(&bot, &engine, &account.id, &seats).await {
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

/// How many games are played at once, `LICHESS_MAX_GAMES` or 2. A searching
/// engine keeps one core busy for each, on the opponent's time as well.
fn max_games() -> usize {
    let set = std::env::var("LICHESS_MAX_GAMES").ok();
    set.and_then(|n| n.parse().ok()).unwrap_or(2)
}

/// One pass over the account event stream, until it closes or errors.
async fn event_loop(
    bot: &Arc<BotClient>,
    engine: &Arc<dyn Engine + Send + Sync>,
    our_id: &str,
    seats: &Arc<Semaphore>,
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
                    // Our own challenges come back as events, too.
                    if c.challenger.as_ref().is_some_and(|u| u.id == our_id) {
                        continue;
                    }
                    on_challenge(bot, &c, seats.available_permits() > 0).await;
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
                    // A game that has started is played even when the seats are
                    // taken: two challenges may have been accepted at once.
                    let seat = Arc::clone(seats).try_acquire_owned();
                    tokio::spawn(async move {
                        let _seat = seat;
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
async fn on_challenge(bot: &BotClient, c: &Challenge, free: bool) {
    let who = c
        .challenger
        .as_ref()
        .map(|u| match &u.title {
            Some(title) => format!("{} ({title})", u.id),
            None => u.id.clone(),
        })
        .unwrap_or_else(|| "<open>".to_string());
    if !free {
        println!(
            "declining challenge {} from {who}: all seats are taken",
            c.id
        );
        if let Err(e) = bot.decline_challenge(&c.id, "later").await {
            eprintln!("decline {} failed: {e}", c.id);
        }
    } else if c.variant.key == "standard" {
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
