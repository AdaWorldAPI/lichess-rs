//! A game goes on when its connection breaks, goes silent, or a move is refused.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_adapter::{Engine, Finished, Game, Turn};
use lichess_bot::api::BotClient;
use shakmaty::{Chess, Move, Position};

mod server;

/// Plays the first legal move, counts the games it was asked for and keeps the finished ones.
#[derive(Default)]
struct First(AtomicUsize, Mutex<Vec<Finished>>);

impl Engine for First {
    fn best_move(&self, pos: &Chess) -> Option<Move> {
        pos.legal_moves().first().copied()
    }
    fn name(&self) -> &str {
        "first"
    }
    fn new_game(self: Arc<Self>) -> Box<dyn Game> {
        self.0.fetch_add(1, Relaxed);
        Box::new(FirstGame)
    }
    fn finished(&self, game: Finished) {
        self.1.lock().unwrap().push(game);
    }
}

struct FirstGame;

impl Game for FirstGame {
    fn play(&mut self, turn: &Turn) -> Option<Move> {
        turn.pos.legal_moves().first().copied()
    }
}

/// The first line of the game's stream; we are Black.
fn full(moves: &str, status: &str) -> String {
    format!(
        r#"{{"type":"gameFull","id":"g1","white":{{"id":"them","name":"Them"}},"black":{{"id":"us"}},"initialFen":"startpos","state":{{"type":"gameState","moves":"{moves}","status":"{status}"}}}}"#
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_goes_on_when_its_connection_does_not() {
    // Read by the loop when it starts; this is the only test in the program.
    std::env::set_var("LICHESS_MAX_GAMES", "1");
    let (base, event, line, mut posts, says) = server::start().await;
    let mut bot = BotClient::with_base("no-token".into(), base);
    bot.silence = Duration::from_secs(1);
    let engine = Arc::new(First::default());
    let player: Arc<dyn Engine + Send + Sync> = engine.clone();
    tokio::spawn(lichess_bot::run_with(bot, player, None, None));
    let mut next = async |most| {
        let post = tokio::time::timeout(Duration::from_secs(most), posts.recv());
        post.await.ok().map(|p| p.expect("the server runs"))
    };
    let is_move = |post: Option<String>| {
        let post = post.expect("the bot plays on");
        assert!(post.starts_with("POST /api/bot/game/g1/move/"), "{post}");
    };
    let start = r#"{"type":"gameStart","game":{"gameId":"g1"}}"#;

    event.send(start.into()).unwrap();
    line.send(full("e2e4", "started")).unwrap();
    is_move(next(5).await);

    // The first move is ours again each time the stream comes back.
    let mut moves = "e2e4 e7e5 g1f3".to_string();
    for (end, more) in [
        (server::BREAK, " b8c6 f1c4"),
        (server::SILENCE, " f8c5 b1c3"),
    ] {
        line.send(end.into()).unwrap();
        line.send(full(&moves, "started")).unwrap();
        is_move(next(8).await);
        moves += more;
    }
    assert_eq!(engine.0.load(Relaxed), 1, "the engine keeps its game");

    // The game is named again, as after a break of the event stream: it is not played twice.
    event.send(start.into()).unwrap();
    line.send(full(&moves, "started")).unwrap();
    is_move(next(8).await);
    assert_eq!(next(2).await, None);

    // A move is refused: the bot asks how the game stands, and it is still to be played.
    *says.lock().unwrap() = server::REFUSE.into();
    line.send(full(&moves, "started")).unwrap();
    is_move(next(8).await);
    says.lock().unwrap().clear();
    tokio::time::sleep(Duration::from_secs(1)).await;
    line.send(full(&moves, "started")).unwrap();
    is_move(next(8).await);
    // It ends, and the seat is free again.
    line.send(full(&moves, "draw")).unwrap();
    let ours = r#"{"type":"challenge","challenge":{"id":"c1","rated":true,"variant":{"key":"standard"},"speed":"blitz"}}"#;
    for _ in 0..20 {
        event.send(ours.into()).unwrap();
        let post = next(8).await.expect("an answer to the challenge");
        if post == "POST /api/challenge/c1/accept" {
            // The engine is told once how the game went.
            let finished = std::mem::take(&mut *engine.1.lock().unwrap());
            let game = Finished {
                opponent: "Them".into(),
                us: shakmaty::Color::Black,
                initial_fen: "startpos".into(),
                moves: moves.split(' ').map(String::from).collect(),
                result: 500,
                expected: 500,
            };
            assert_eq!(finished, [game]);
            return;
        }
        assert_eq!(post, "POST /api/challenge/c1/decline reason=later");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("the game never ends");
}
