//! The bot challenges others: whom, with what, and when not.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use engine_adapter::MaterialGreedy;
use lichess_bot::api::BotClient;
use lichess_bot::seek::Seek;

mod server;

#[tokio::test(flavor = "multi_thread")]
async fn it_challenges_when_idle_and_stops_when_refused() {
    let (base, event, line, mut posts, _) = server::start().await;
    let ms = Duration::from_millis;
    let seek = Seek {
        per_day: 20,
        pause: ms(200),
        refused: ms(1500),
        ..Seek::default()
    };
    let bot = BotClient::with_base("no-token".into(), base);
    tokio::spawn(lichess_bot::run_with(
        bot,
        Arc::new(MaterialGreedy),
        Some(seek),
        None,
    ));
    // The next request within this time.
    let mut within = async |time| tokio::time::timeout(ms(time), posts.recv()).await.ok()?;

    // A game is on: no challenge, however long it takes.
    event
        .send(r#"{"type":"gameStart","game":{"gameId":"g1"}}"#.into())
        .unwrap();
    assert_eq!(within(1000).await, None);
    line.send(
        r#"{"type":"gameFull","id":"g1","white":{"id":"them"},"black":{"id":"us"},"state":{"status":"resign"}}"#
            .into(),
    )
    .unwrap();

    let form = "rated=true&clock.limit=180&clock.increment=2&color=random&variant=standard";
    let to = |id| Some(format!("POST /api/challenge/{id} {form}"));
    assert_eq!(within(5000).await, to("even"));
    // Our own challenge comes back as an event; it is not ours to answer.
    event
        .send(r#"{"type":"challenge","challenge":{"id":"c1","rated":true,"variant":{"key":"standard"},"speed":"blitz","challenger":{"id":"us"}}}"#.into())
        .unwrap();
    assert_eq!(within(5000).await, to("tired"));
    // That was one too many: a long pause, then the last one, then nobody is left.
    assert_eq!(within(1000).await, None);
    // While somebody was left, the list was read once.
    assert_eq!(within(5000).await, to("strong"));
    let listed = || server::LISTED.load(Ordering::Relaxed);
    assert_eq!(listed(), 1);
    // Now it is read again at every look, in case somebody has come.
    assert_eq!(within(1000).await, None);
    assert!((3..=6).contains(&listed()), "{}", listed());
}
