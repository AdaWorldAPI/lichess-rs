//! The bot plays in a tournament: when it enters, and that it takes no other games then.

use std::sync::Arc;
use std::time::Duration;

use engine_adapter::MaterialGreedy;
use lichess_bot::api::BotClient;
use lichess_bot::tournament::Entry;

mod server;

#[tokio::test(flavor = "multi_thread")]
async fn it_enters_and_takes_no_other_games_until_the_end() {
    let (base, event, line, mut posts, arena) = server::start().await;
    let says = |json: &str| *arena.lock().unwrap() = json.to_string();
    let ms = Duration::from_millis;
    says(r#"{"secondsToStart":5000,"botsAllowed":true}"#);
    let entry = Entry {
        quiet: Duration::from_secs(900),
        again: ms(700),
        look: ms(100),
        ..Entry::new("t1", Some("bots"))
    };
    let bot = BotClient::with_base("no-token".into(), base);
    let engine = Arc::new(MaterialGreedy);
    tokio::spawn(lichess_bot::run_with(bot, engine, None, Some(entry)));
    let mut within = async |time| tokio::time::timeout(ms(time), posts.recv()).await.ok()?;
    let challenge = |id: &str| {
        let c = format!(
            r#"{{"type":"challenge","challenge":{{"id":"{id}","rated":true,"variant":{{"key":"standard"}},"speed":"blitz"}}}}"#
        );
        event.send(c).unwrap();
    };
    let some = |post: &str| Some(post.to_string());
    let join = some("POST /api/tournament/t1/join team=bots");

    // Entered long before the start, once, and other games go on.
    assert_eq!(within(5000).await, join);
    assert_eq!(within(1500).await, None);
    challenge("c1");
    assert_eq!(within(5000).await, some("POST /api/challenge/c1/accept"));

    // Shortly before the start: no other games any more.
    says(r#"{"secondsToStart":600,"botsAllowed":true}"#);
    assert_eq!(within(5000).await, join);
    challenge("c2");
    let later = some("POST /api/challenge/c2/decline reason=later");
    assert_eq!(within(500).await, later);

    // It runs: the bot keeps itself in, and plays the games it is given.
    says(r#"{"isStarted":true,"secondsToFinish":600,"botsAllowed":true}"#);
    assert_eq!(within(5000).await, join);
    event
        .send(r#"{"type":"gameStart","game":{"gameId":"g1"}}"#.into())
        .unwrap();
    line.send(
        r#"{"type":"gameFull","id":"g1","white":{"id":"us"},"black":{"id":"them"},"state":{"status":"started"}}"#
            .into(),
    )
    .unwrap();
    let played = within(500).await.expect("a move");
    assert!(
        played.starts_with("POST /api/bot/game/g1/move/"),
        "{played}"
    );
    line.send(r#"{"type":"gameState","moves":"","status":"resign"}"#.into())
        .unwrap();

    // Over: no more entering, and other games are welcome again.
    says(r#"{"isFinished":true,"botsAllowed":true}"#);
    // One or two attempts may be on their way still.
    let mut late = 0;
    while within(1500).await == join {
        late += 1;
        assert!(late < 3);
    }
    challenge("c3");
    assert_eq!(within(5000).await, some("POST /api/challenge/c3/accept"));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_stays_out_of_a_tournament_without_bots() {
    let (base, _event, _line, mut posts, arena) = server::start().await;
    *arena.lock().unwrap() = r#"{"secondsToStart":5000}"#.to_string();
    let bot = BotClient::with_base("no-token".into(), base);
    let entry = Entry {
        again: Duration::from_millis(100),
        look: Duration::from_millis(100),
        ..Entry::new("t1", None)
    };
    let engine = Arc::new(MaterialGreedy);
    tokio::spawn(lichess_bot::run_with(bot, engine, None, Some(entry)));
    let post = tokio::time::timeout(Duration::from_secs(2), posts.recv()).await;
    assert!(post.is_err(), "{post:?}");
}
