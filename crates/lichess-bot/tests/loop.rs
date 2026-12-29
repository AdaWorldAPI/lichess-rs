//! The whole loop against a server that speaks as much of the lichess Bot API as
//! the bot uses. It shows that the loop fits this server, not that it fits lichess itself.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_adapter::{Engine, Game, Turn};
use lichess_bot::api::BotClient;
use shakmaty::{Chess, Move, Position};

mod server;

/// Plays the first legal move and keeps every turn it was given.
struct Recorder(Arc<Mutex<Vec<Turn>>>);

impl Engine for Recorder {
    fn best_move(&self, pos: &Chess) -> Option<Move> {
        pos.legal_moves().first().copied()
    }
    fn name(&self) -> &str {
        "recorder"
    }
    fn new_game(self: Arc<Self>) -> Box<dyn Game> {
        Box::new(RecordedGame(self))
    }
}

struct RecordedGame(Arc<Recorder>);

impl Game for RecordedGame {
    fn play(&mut self, turn: &Turn) -> Option<Move> {
        self.0 .0.lock().unwrap().push(turn.clone());
        self.0.best_move(&turn.pos)
    }
}

fn challenge(id: &str, variant: &str) -> String {
    format!(
        r#"{{"type":"challenge","challenge":{{"id":"{id}","rated":true,"variant":{{"key":"{variant}"}},"speed":"blitz"}}}}"#
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_is_played_on_its_clock_and_a_full_house_declines() {
    // Read by the loop when it starts; this is the only test in the program.
    std::env::set_var("LICHESS_MAX_GAMES", "1");
    let (base, event, line, mut posts, _) = server::start().await;
    let turns = Arc::new(Mutex::new(Vec::new()));
    let bot = BotClient::with_base("no-token".into(), base);
    let engine = Arc::new(Recorder(Arc::clone(&turns)));
    tokio::spawn(lichess_bot::run_with(bot, engine, None, None));
    let mut next = async || {
        let post = tokio::time::timeout(Duration::from_secs(10), posts.recv());
        post.await
            .expect("the bot answers")
            .expect("the server runs")
    };

    event.send(challenge("c0", "atomic")).unwrap();
    assert_eq!(
        next().await,
        "POST /api/challenge/c0/decline reason=variant"
    );
    event.send(challenge("c1", "standard")).unwrap();
    assert_eq!(next().await, "POST /api/challenge/c1/accept");
    event
        .send(r#"{"type":"gameStart","game":{"gameId":"g1"}}"#.into())
        .unwrap();

    // We are Black; White has castled in the notation of the king taking his rook.
    let before = "e2e4 e7e5 g1f3 g8f6 f1c4 f8c5";
    let state = |moves: &str| {
        format!(
            r#""moves":"{moves}","wtime":60000,"btime":50000,"winc":2000,"binc":1000,"status":"started""#
        )
    };
    let full = format!(
        r#"{{"type":"gameFull","id":"g1","white":{{"id":"them"}},"black":{{"id":"us"}},"initialFen":"startpos","clock":{{"initial":60000,"increment":2000}},"state":{{"type":"gameState",{}}}}}"#,
        state(before)
    );
    line.send(full).unwrap();
    // White is to move: nothing to do. After White's move it is our turn.
    let moves = format!("{before} e1h1");
    line.send(format!(r#"{{"type":"gameState",{}}}"#, state(&moves)))
        .unwrap();
    let played = next().await;
    assert!(
        played.starts_with("POST /api/bot/game/g1/move/"),
        "{played}"
    );
    {
        let turns = turns.lock().unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].moves.last().unwrap(), "e1g1");
        let own = turns[0].own_clock().unwrap();
        assert_eq!((own.left, own.increment), (50_000, 1_000));
        let white = turns[0].clock.unwrap()[0];
        assert_eq!((white.left, white.increment), (60_000, 2_000));
        let uci = played.rsplit('/').next().unwrap();
        let first = turns[0].pos.legal_moves()[0];
        assert_eq!(
            uci,
            first.to_uci(shakmaty::CastlingMode::Standard).to_string()
        );
    }

    // The only seat is taken until the game is over.
    event.send(challenge("c2", "standard")).unwrap();
    assert_eq!(next().await, "POST /api/challenge/c2/decline reason=later");
    line.send(r#"{"type":"gameState","moves":"","status":"resign"}"#.into())
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    event.send(challenge("c3", "standard")).unwrap();
    assert_eq!(next().await, "POST /api/challenge/c3/accept");
}
