//! Playing in an arena tournament, off unless `LICHESS_TOURNAMENT` names one.
//!
//! The bot enters it as soon as it can and shortly before the start stops challenging and
//! accepting challenges, so that all its time goes to the tournament. lichess then pairs it
//! by itself, and the games arrive like any others. Only arenas whose organiser allows bots
//! can be entered, with the same `bot:play` token.
//!
//! For a team battle the bot has to be a member of the team it plays for. It does not join
//! one by itself.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::api::{Arena, BotClient, BotError};

/// Which tournament the bot plays in, and how it goes about it.
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    /// The team to play for, in a team battle.
    pub team: Option<String>,
    /// How long before the start the bot takes no other games any more.
    pub quiet: Duration,
    /// From one attempt to enter to the next. It is repeated while the tournament runs, as
    /// lichess lets a player rest who missed a game.
    pub again: Duration,
    /// The longest wait before the start is looked up again, as it can be moved.
    pub look: Duration,
}

impl Entry {
    pub fn new(id: &str, team: Option<&str>) -> Entry {
        Entry {
            id: id.to_string(),
            team: team.map(str::to_string),
            quiet: Duration::from_secs(15 * 60),
            again: Duration::from_secs(10 * 60),
            look: Duration::from_secs(60 * 60),
        }
    }

    /// `LICHESS_TOURNAMENT`: the id of the tournament, for a team battle followed by a colon
    /// and the id of the team, as they stand in the addresses of their pages.
    pub fn from_env() -> Result<Option<Entry>, BotError> {
        Self::read(&std::env::var("LICHESS_TOURNAMENT").unwrap_or_default())
    }

    fn read(set: &str) -> Result<Option<Entry>, BotError> {
        let set = set.trim();
        if set.is_empty() {
            return Ok(None);
        }
        let (id, team) = match set.split_once(':') {
            Some((id, team)) => (id, Some(team)),
            None => (set, None),
        };
        let fits = |s: &str| {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
            !s.is_empty() && s.chars().all(plain)
        };
        if !fits(id) || !team.is_none_or(fits) {
            return Err(BotError::Config(format!(
                "LICHESS_TOURNAMENT is {set:?}, not a tournament's id or id:team"
            )));
        }
        Ok(Some(Entry::new(id, team)))
    }
}

/// See the tournament through, from entering it to its end. `seats` are all taken while it
/// is on, which keeps every other game away.
pub(crate) async fn play(bot: Arc<BotClient>, seats: Arc<Semaphore>, all: usize, how: Entry) {
    println!("[{}] tournament: entering", how.id);
    let mut entered = false;
    // Until shortly before the start.
    loop {
        let wait = match look(&bot, &how).await {
            Ok(None) => return,
            Ok(Some(left)) if left <= how.quiet => break,
            Ok(Some(left)) => {
                let left = left - how.quiet;
                let result = if entered {
                    Ok(())
                } else {
                    enter(&bot, &how).await
                };
                entered = result.is_ok();
                match result {
                    Ok(()) => left.min(how.look),
                    Err(e) => refused(&how, &e).min(left),
                }
            }
            Err(e) => refused(&how, &e),
        };
        tokio::time::sleep(wait).await;
    }
    println!("[{}] tournament: no other games until it is over", how.id);
    let hold = async {
        let _seats = seats.acquire_many(all as u32).await;
        std::future::pending::<()>().await
    };
    let stay = async {
        loop {
            let result = match look(&bot, &how).await {
                Ok(None) => return,
                Ok(Some(_)) => enter(&bot, &how).await,
                Err(e) => Err(e),
            };
            let wait = result.map_or_else(|e| refused(&how, &e), |()| how.again);
            tokio::time::sleep(wait).await;
        }
    };
    tokio::select! {
        () = hold => {}
        () = stay => {}
    }
}

/// The time to the start, nothing when it is running. None when there is nothing to play in
/// any more.
async fn look(bot: &BotClient, how: &Entry) -> Result<Option<Duration>, BotError> {
    let arena: Arena = bot.tournament(&how.id).await?;
    if arena.is_finished {
        println!("[{}] tournament: over", how.id);
        return Ok(None);
    }
    if !arena.bots_allowed {
        eprintln!("[{}] tournament: it does not allow bots", how.id);
        return Ok(None);
    }
    let left = arena.seconds_to_start.unwrap_or(0);
    Ok(Some(Duration::from_secs(left)))
}

async fn enter(bot: &BotClient, how: &Entry) -> Result<(), BotError> {
    bot.join_tournament(&how.id, how.team.as_deref()).await?;
    println!("[{}] tournament: entered", how.id);
    Ok(())
}

/// Tell what went wrong, and how long to wait before the next request.
fn refused(how: &Entry, error: &BotError) -> Duration {
    eprintln!("[{}] tournament: {error}", how.id);
    match error {
        BotError::TooMany(least) => how.again.max(*least),
        _ => how.again,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_names_a_tournament_and_a_team() {
        let read = |set| {
            let entry = Entry::read(set).unwrap();
            entry.map(|e| (e.id, e.team))
        };
        assert_eq!(read(""), None);
        assert_eq!(read(" "), None);
        assert_eq!(read("aQaU3fx1"), Some(("aQaU3fx1".into(), None)));
        assert_eq!(
            read("aQaU3fx1:lichess-bots\n"),
            Some(("aQaU3fx1".into(), Some("lichess-bots".into())))
        );
        // Nothing that would end up as another address.
        for bad in [
            "a/b",
            "a:",
            ":team",
            "a:b:c",
            "https://lichess.org/tournament/a",
        ] {
            assert!(Entry::read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_refusal_waits_as_long_as_asked() {
        let how = Entry::new("t1", None);
        let long = Duration::from_secs(5000);
        assert_eq!(refused(&how, &BotError::TooMany(long)), long);
        assert_eq!(refused(&how, &BotError::Api("no".into())), how.again);
    }
}
