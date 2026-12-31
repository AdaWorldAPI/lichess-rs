//! With more seats the bot looks for games while others are on, keeps one seat for those who
//! challenge it, and a game without a clock takes none.

use std::sync::Arc;
use std::time::Duration;

use engine_adapter::MaterialGreedy;
use lichess_bot::api::BotClient;
use lichess_bot::seek::Seek;

mod server;

#[tokio::test(flavor = "multi_thread")]
async fn it_looks_for_games_while_others_are_on() {
    // Read by the loop when it starts; this is the only test in the program.
    std::env::set_var("LICHESS_MAX_GAMES", "3");
    let (base, event, _line, mut posts, _) = server::start().await;
    let ms = Duration::from_millis;
    let seek = Seek {
        per_day: 20,
        pause: ms(400),
        ..Seek::default()
    };
    let bot = BotClient::with_base("no-token".into(), base);
    let game = |id: &str, speed: &str| {
        format!(r#"{{"type":"gameStart","game":{{"gameId":"{id}","speed":"{speed}"}}}}"#)
    };
    let challenge = |id: &str, speed: &str| {
        format!(
            r#"{{"type":"challenge","challenge":{{"id":"{id}","variant":{{"key":"standard"}},"speed":"{speed}"}}}}"#
        )
    };
    // Two of three seats are taken; the games without a clock take none.
    for (id, speed) in [
        ("g1", "blitz"),
        ("s1", "correspondence"),
        ("s2", "correspondence"),
        ("s3", "correspondence"),
    ] {
        event.send(game(id, speed)).unwrap();
    }
    tokio::spawn(lichess_bot::run_with(
        bot,
        Arc::new(MaterialGreedy),
        Some(seek),
        None,
    ));
    let mut within = async |time| tokio::time::timeout(ms(time), posts.recv()).await.ok()?;
    let asked = within(5000).await.expect("a challenge while a game is on");
    assert!(asked.starts_with("POST /api/challenge/even "), "{asked}");

    // The last seat is not for games of its own, but for others.
    event.send(game("g2", "blitz")).unwrap();
    assert_eq!(within(1500).await, None);
    event.send(challenge("c1", "correspondence")).unwrap();
    let no = Some("POST /api/challenge/c1/decline reason=tooSlow".to_string());
    assert_eq!(within(5000).await, no);
    event.send(challenge("c2", "rapid")).unwrap();
    let yes = Some("POST /api/challenge/c2/accept".to_string());
    assert_eq!(within(5000).await, yes);
    event.send(game("g3", "rapid")).unwrap();
    tokio::time::sleep(ms(300)).await;
    event.send(challenge("c3", "blitz")).unwrap();
    let later = Some("POST /api/challenge/c3/decline reason=later".to_string());
    assert_eq!(within(5000).await, later);
}
