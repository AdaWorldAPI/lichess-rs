//! Challenging other bots, off unless `LICHESS_CHALLENGE=1`.
//!
//! A new bot gets few challenges, and without games there is no rating. So while it has
//! room, the bot asks another one for a rated game of standard chess at 3+2. Of its seats
//! one stays free for those who challenge it; with two or fewer, that is when no game is on.
//!
//! It is meant to be a quiet guest: one challenge at a time, no more than [`Seek::per_day`] in 24 hours, the same bot at most once in that
//! time whatever it answered, and a long pause as soon as lichess says "too many
//! requests". Only bots are asked, from lichess's own list of those online.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

use crate::api::{BotClient, BotError, User};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// lichess lets a bot play 100 games a day against other bots, as the community of bot
/// developers has it; the API's documentation gives no number.
const MOST_PER_DAY: usize = 100;
/// Nobody further from our rating than this is asked. At 400 points the better one is
/// expected to take ten points of eleven; beyond that a game says little about either.
const FAR: u32 = 400;
/// The clock of a challenge: seconds, and seconds for every move.
pub const CLOCK: (u32, u32) = (180, 2);

/// How the bot looks for games.
#[derive(Clone, Copy, Debug)]
pub struct Seek {
    /// Challenges in 24 hours. The count starts again when the bot does.
    pub per_day: usize,
    /// From one challenge, or one look at the seats, to the next. More than the 20 seconds
    /// after which lichess lets a challenge expire.
    pub pause: Duration,
    /// The first pause after a refusal for too many requests; every further one in a row
    /// doubles it, up to a day.
    pub refused: Duration,
    /// How long the list of bots and the own rating are used while somebody on it can be
    /// asked. With nobody left, it is read again at every look: bots come and go.
    pub list_age: Duration,
}

impl Default for Seek {
    fn default() -> Self {
        Seek {
            per_day: 20,
            pause: Duration::from_secs(5 * 60),
            refused: Duration::from_secs(15 * 60),
            list_age: Duration::from_secs(30 * 60),
        }
    }
}

impl Seek {
    /// Off, unless `LICHESS_CHALLENGE` is `1`. `LICHESS_CHALLENGES_PER_DAY` changes the
    /// number, up to 100.
    pub fn from_env() -> Option<Seek> {
        let var = |name| std::env::var(name).ok();
        Self::read(var("LICHESS_CHALLENGE"), var("LICHESS_CHALLENGES_PER_DAY"))
    }

    fn read(on: Option<String>, per_day: Option<String>) -> Option<Seek> {
        if on.as_deref() != Some("1") {
            return None;
        }
        let mut seek = Seek::default();
        if let Some(n) = per_day.and_then(|n| n.parse().ok()) {
            seek.per_day = n;
        }
        seek.per_day = seek.per_day.min(MOST_PER_DAY);
        Some(seek)
    }
}

/// Whom the bot has challenged, and when.
#[derive(Default)]
struct Asked(HashMap<String, Instant>);

impl Asked {
    /// The bot to ask next: the one with the rating nearest to ours that has a settled
    /// rating itself, not more than [`FAR`] away, and was not asked in the last 24 hours.
    /// None when enough were asked, or nobody is left.
    fn next<'a>(
        &mut self,
        per_day: usize,
        us: &User,
        online: &'a [User],
        now: Instant,
    ) -> Option<&'a User> {
        self.0.retain(|_, at| now.duration_since(*at) < DAY);
        if self.0.len() >= per_day {
            return None;
        }
        let ours = us.perfs.blitz.rating;
        let far = |u: &&User| u.perfs.blitz.rating.abs_diff(ours);
        let fit = |u: &&User| {
            u.id != us.id
                && u.title.as_deref() == Some("BOT")
                && !u.tos_violation
                && !u.disabled
                && u.perfs.blitz.games > 0
                && !u.perfs.blitz.prov
                && far(u) <= FAR
                && !self.0.contains_key(&u.id)
        };
        online.iter().filter(fit).min_by_key(far)
    }
}

/// Look for games as long as the bot runs. One of the seats is left for
/// others; `seats` are all free when no game is on.
pub(crate) async fn seek_games(bot: Arc<BotClient>, seats: Arc<Semaphore>, all: usize, how: Seek) {
    println!(
        "challenging other bots, at most {} times a day",
        how.per_day
    );
    let mut asked = Asked::default();
    let mut known: Option<(Instant, User, Vec<User>)> = None;
    let mut refused = 0;
    let mut wait = how.pause;
    loop {
        tokio::time::sleep(wait).await;
        wait = how.pause;
        if seats.available_permits() < all.min(2) {
            continue;
        }
        let result = async {
            let now = Instant::now();
            if known
                .as_ref()
                .is_none_or(|(at, ..)| now.duration_since(*at) >= how.list_age)
            {
                known = Some((now, bot.account().await?, bot.online_bots().await?));
            }
            let (_, us, online) = known.as_ref().expect("just read");
            let Some(them) = asked.next(how.per_day, us, online, now) else {
                if asked.0.len() < how.per_day {
                    known = None;
                }
                return Ok(());
            };
            asked.0.insert(them.id.clone(), now);
            println!(
                "challenging {} (blitz {})",
                them.id, them.perfs.blitz.rating
            );
            bot.challenge(&them.id, CLOCK).await
        }
        .await;
        match result {
            Ok(()) => refused = 0,
            Err(BotError::TooMany(least)) => {
                wait = (how.refused * 2u32.pow(refused)).min(DAY).max(least);
                refused = (refused + 1).min(8);
                eprintln!("too many requests; no challenge for {}s", wait.as_secs());
            }
            Err(e) => eprintln!("challenge failed: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: &str, rating: u32) -> User {
        let line = format!(
            r#"{{"id":"{id}","username":"{id}","title":"BOT","perfs":{{"blitz":{{"games":9,"rating":{rating},"rd":45,"prog":0}}}}}}"#
        );
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn it_is_off_unless_switched_on() {
        let read = |on: Option<&str>, n: Option<&str>| {
            let seek = Seek::read(on.map(String::from), n.map(String::from));
            seek.map(|s| s.per_day)
        };
        for off in [None, Some(""), Some("0"), Some("yes")] {
            assert_eq!(read(off, Some("5")), None, "{off:?}");
        }
        assert_eq!(read(Some("1"), None), Some(20));
        assert_eq!(read(Some("1"), Some("5")), Some(5));
        assert_eq!(read(Some("1"), Some("5000")), Some(MOST_PER_DAY));
    }

    #[test]
    fn it_asks_the_nearest_bot_and_each_one_once_a_day() {
        let us = user("us", 2000);
        let mut online = vec![us.clone(), user("far", 1600), user("near", 2100)];
        // None of these is asked, though all are nearer.
        let mut not = |id: &str, change: fn(&mut User)| {
            let mut u = user(id, 2000);
            change(&mut u);
            online.push(u);
        };
        not("human", |u| u.title = None);
        not("closed", |u| u.disabled = true);
        not("marked", |u| u.tos_violation = true);
        not("new", |u| u.perfs.blitz.prov = true);
        not("unplayed", |u| u.perfs.blitz.games = 0);
        // Nor are these, though nobody else is left at the end.
        online.extend([user("weak", 1599), user("strong", 2401)]);

        let mut asked = Asked::default();
        let start = Instant::now();
        let mut ask = |per_day, now| {
            let them = asked.next(per_day, &us, &online, now)?.id.clone();
            asked.0.insert(them.clone(), now);
            Some(them)
        };
        assert_eq!(ask(1, start).as_deref(), Some("near"));
        assert_eq!(ask(1, start), None, "enough for a day");
        assert_eq!(ask(9, start).as_deref(), Some("far"));
        assert_eq!(ask(9, start), None, "nobody left");
        assert_eq!(ask(9, start + DAY / 2), None);
        assert_eq!(ask(9, start + DAY).as_deref(), Some("near"));
    }
}
