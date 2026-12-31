//! One bot takes over from another: the new one insists on its streams, and the old one goes
//! when it is told to.

use std::sync::Arc;
use std::time::{Duration, Instant};

use engine_adapter::MaterialGreedy;
use lichess_bot::api::BotClient;

mod server;

#[tokio::test(flavor = "multi_thread")]
async fn a_new_bot_insists_on_its_streams() {
    let (base, event, line, mut posts, _) = server::start().await;
    let bot = BotClient::with_base("no-token".into(), base);
    assert!(bot.is_new());
    tokio::spawn(lichess_bot::run_with(
        bot,
        Arc::new(MaterialGreedy),
        None,
        None,
    ));
    let start = r#"{"type":"gameStart","game":{"gameId":"g1","speed":"blitz"}}"#;
    event.send(start.into()).unwrap();
    // It is our move every time the stream comes back, and the stream is taken at once.
    let full = r#"{"type":"gameFull","id":"g1","white":{"id":"us"},"black":{"id":"them"},"state":{"status":"started"}}"#;
    let begun = Instant::now();
    for _ in 0..6 {
        line.send(full.into()).unwrap();
        let post = tokio::time::timeout(Duration::from_secs(4), posts.recv()).await;
        let post = post.expect("the bot comes back soon").unwrap();
        assert!(post.starts_with("POST /api/bot/game/g1/move/"), "{post}");
        line.send(server::TAKEN.into()).unwrap();
    }
    assert!(
        begun.elapsed() < Duration::from_secs(9),
        "{:?}",
        begun.elapsed()
    );
}

/// The program itself, before it has reached lichess: its requests go to a proxy that never
/// answers.
#[cfg(unix)]
#[test]
fn it_goes_when_it_is_told_to() {
    use std::process::{Command, Stdio};
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", silent.local_addr().unwrap());
    let mut bot = Command::new(env!("CARGO_BIN_EXE_lichess-bot"))
        .env("LICHESS_BOT_TOKEN", "no-token")
        .envs(["HTTPS_PROXY", "https_proxy", "ALL_PROXY"].map(|v| (v, proxy.as_str())))
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    // It has asked for its account, so it listens.
    let _asked = silent.accept().unwrap();
    let told = Command::new("kill").arg(bot.id().to_string()).status();
    assert!(told.unwrap().success());
    let begun = Instant::now();
    let end = loop {
        if let Some(end) = bot.try_wait().unwrap() {
            break end;
        }
        if begun.elapsed() > Duration::from_secs(5) {
            bot.kill().unwrap();
            panic!("it goes on");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // By itself, not by the signal, which does nothing to the first process of a container.
    assert_eq!(end.code(), Some(0), "{end}");
}
