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
pub mod tournament;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use engine_adapter::Engine;
use futures_util::StreamExt;
use tokio::sync::Semaphore;

pub use api::BotError;
use api::{BotClient, Challenge, Declined, GameEventInfo, NdjsonLines};
use seek::Seek;
use tournament::Entry;

/// Pauses before the account event stream is opened again, in seconds: the first one, twice
/// as long after every stream that did not last, up to the last one. lichess asks for a
/// minute at least after "too many requests".
const PAUSES: (u64, u64, u64) = (2, 60, 15 * 60);

/// Ends when the process is told to end. As the first process of a container it has to
/// listen for that itself: the signal does nothing there otherwise, and the old bot would
/// go on closing the streams of the new one until it is killed.
async fn told_to_end() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut end) = signal(SignalKind::terminate()) {
            end.recv().await;
            return;
        }
    }
    std::future::pending().await
}

/// How long to wait before opening the event stream again, after `short` streams in a row
/// that did not last a minute. Another program with the same account, such as the old bot
/// while a new version starts, closes our stream and we close theirs; so a stream that
/// ends at once counts as a failure, too.
fn pause(short: u32, error: Option<&BotError>) -> Duration {
    let (first, refused, most) = PAUSES;
    let longer = |secs: u64| {
        secs.saturating_mul(1 << short.saturating_sub(1).min(20))
            .min(most)
    };
    match error {
        Some(BotError::TooMany(least)) => Duration::from_secs(longer(refused)).max(*least),
        _ => Duration::from_secs(longer(first)),
    }
}

/// Run the bot forever with `engine`: authenticate with `LICHESS_BOT_TOKEN`,
/// hold the account event stream open, play every accepted game. Returns
/// only on a configuration or authentication error. Told to end, it ends the process at once:
/// the next one goes on with the games from where they are.
pub async fn run(engine: Arc<dyn Engine + Send + Sync>) -> Result<(), BotError> {
    let token = std::env::var("LICHESS_BOT_TOKEN").map_err(|_| {
        BotError::Config(
            "LICHESS_BOT_TOKEN is not set. Create a `bot:play`-scoped token on an \
             upgraded BOT account and export it (env only — never commit it)."
                .to_string(),
        )
    })?;
    let entry = Entry::from_env()?;
    tokio::select! {
        result = run_with(BotClient::new(token), engine, Seek::from_env(), entry) => result,
        () = told_to_end() => {
            println!("told to end; running games go on with the next bot");
            // Not by returning, which would wait for the searches.
            std::process::exit(0)
        }
    }
}

/// [`run`] with a client of the caller's, such as one for a test server. With `seek` it
/// challenges other bots when it has no game; with `entry` it plays in that tournament.
pub async fn run_with(
    bot: BotClient,
    engine: Arc<dyn Engine + Send + Sync>,
    seek: Option<Seek>,
    entry: Option<Entry>,
) -> Result<(), BotError> {
    let bot = Arc::new(bot);
    let mut refused = 0;
    let account = loop {
        match bot.account().await {
            // Ending here would only mean to be started again, and to ask again.
            Err(e @ BotError::TooMany(_)) => {
                refused += 1;
                let pause = pause(refused, Some(&e));
                eprintln!("{e}; waiting {}s", pause.as_secs());
                tokio::time::sleep(pause).await;
            }
            account => break account?,
        }
    };
    println!(
        "authenticated as {} (id={}), engine={}",
        account.username,
        account.id,
        engine.name()
    );

    // Hold the account event stream open; reconnect with bounded backoff
    // (iron rule 6: never hammer the endpoint).
    let mut short = 0;
    let seats = Arc::new(Semaphore::new(max_games()));
    let playing = Playing::default();
    if let Some(seek) = seek {
        let (bot, free) = (Arc::clone(&bot), Arc::clone(&seats));
        tokio::spawn(seek::seek_games(bot, free, max_games(), seek));
    }
    if let Some(entry) = entry {
        let (bot, seats) = (Arc::clone(&bot), Arc::clone(&seats));
        tokio::spawn(tournament::play(bot, seats, max_games(), entry));
    }
    loop {
        let begun = Instant::now();
        let result = event_loop(&bot, &engine, &account.id, &seats, &playing).await;
        match &result {
            Ok(()) => println!("event stream closed cleanly"),
            Err(e) => eprintln!("event stream error: {e}"),
        }
        short = if begun.elapsed() < Duration::from_secs(60) {
            short + 1
        } else {
            0
        };
        // The old bot closes our stream while it is still there; the newer one insists.
        let pause = if result.is_ok() && bot.is_new() {
            Duration::from_secs(PAUSES.0)
        } else {
            pause(short, result.as_ref().err())
        };
        println!("reconnecting in {}s", pause.as_secs());
        tokio::time::sleep(pause).await;
    }
}

/// How many games are played at once, `LICHESS_MAX_GAMES` or 2. A searching
/// engine keeps one core busy for each, on the opponent's time as well.
fn max_games() -> usize {
    let set = std::env::var("LICHESS_MAX_GAMES").ok();
    set.and_then(|n| n.parse().ok()).unwrap_or(2)
}

/// The games that are being played.
#[derive(Clone, Default)]
struct Playing(Arc<Mutex<HashSet<String>>>);

/// One of them, until it is dropped.
struct Begun(Playing, String);

impl Playing {
    /// None when the game is being played already.
    fn begin(&self, id: &str) -> Option<Begun> {
        let new = self
            .0
            .lock()
            .expect("no panic with the lock")
            .insert(id.into());
        new.then(|| Begun(self.clone(), id.into()))
    }
}

impl Drop for Begun {
    fn drop(&mut self) {
        let mut games = self.0 .0.lock().expect("no panic with the lock");
        games.remove(&self.1);
    }
}

/// One pass over the account event stream, until it closes or errors.
async fn event_loop(
    bot: &Arc<BotClient>,
    engine: &Arc<dyn Engine + Send + Sync>,
    our_id: &str,
    seats: &Arc<Semaphore>,
    playing: &Playing,
) -> Result<(), BotError> {
    let resp = bot.open_event_stream().await?;
    println!("event stream open");
    let mut stream = resp.bytes_stream();
    let mut lines = NdjsonLines::new();

    while let Some(chunk) = bot.heard(stream.next()).await? {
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
                    // lichess names the running games again whenever the stream is opened.
                    let Some(this) = playing.begin(&game_id) else {
                        continue;
                    };
                    println!("gameStart: {game_id}");
                    let bot = Arc::clone(bot);
                    let engine = Arc::clone(engine);
                    let our_id = our_id.to_string();
                    // A game that has started is played even when the seats are
                    // taken: two challenges may have been accepted at once, and a
                    // tournament keeps all of them.
                    // A game without a clock takes none, so that it keeps no others away.
                    let seat =
                        (!info.speed.is_slow()).then(|| Arc::clone(seats).try_acquire_owned());
                    tokio::spawn(async move {
                        let (_seat, _this) = (seat, this);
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
                Some("challengeDeclined") => {
                    let c = v.get("challenge").cloned().unwrap_or_default();
                    let c: Declined = serde_json::from_value(c).unwrap_or_default();
                    println!("declined by {}: {}", c.dest_user.id, c.decline_reason);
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
/// challenges with a clock, decline everything else with an honest reason. Rated standard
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
    if c.speed.is_slow() {
        println!("declining challenge {} from {who}: it has no clock", c.id);
        if let Err(e) = bot.decline_challenge(&c.id, "tooSlow").await {
            eprintln!("decline {} failed: {e}", c.id);
        }
    } else if !free {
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
            c.id, c.rated, c.speed.0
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_game_is_played_once_at_a_time() {
        let playing = Playing::default();
        let first = playing.begin("g1");
        assert!(first.is_some() && playing.begin("g1").is_none());
        assert!(playing.begin("g2").is_some());
        drop(first);
        assert!(playing.begin("g1").is_some());
    }

    #[test]
    fn the_pauses_grow_while_streams_do_not_last() {
        let after = |short, error: Option<BotError>| pause(short, error.as_ref()).as_secs();
        assert_eq!([0, 1, 2, 3, 6].map(|n| after(n, None)), [2, 2, 4, 8, 64]);
        let lost = || Some(BotError::Http("lost".into()));
        assert_eq!((after(2, lost()), after(40, lost())), (4, 900));
        let refused = |least| Some(BotError::TooMany(Duration::from_secs(least)));
        assert_eq!(
            [0, 1, 2, 9].map(|n| after(n, refused(0))),
            [60, 60, 120, 900]
        );
        assert_eq!((after(1, refused(5)), after(1, refused(4000))), (60, 4000));
    }
}
