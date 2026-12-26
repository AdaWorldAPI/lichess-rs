//! The whole loop against a server that speaks as much of the lichess Bot API as
//! the bot uses. It shows that the loop fits this server, which was written from
//! the API's documentation, not that it fits lichess itself.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine_adapter::{Engine, Game, Turn};
use lichess_bot::api::BotClient;
use shakmaty::{Chess, Move, Position};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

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

/// One stream the bot holds open: what is sent here arrives there as a line.
type Lines = Arc<Mutex<Option<UnboundedReceiver<String>>>>;

fn stream() -> (UnboundedSender<String>, Lines) {
    let (tx, rx) = unbounded_channel();
    (tx, Arc::new(Mutex::new(Some(rx))))
}

async fn serve(mut socket: TcpStream, events: Lines, game: Lines, posts: UnboundedSender<String>) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if socket.read(&mut byte).await.unwrap_or(0) == 0 {
            return;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let request = head.split(" HTTP/").next().unwrap().to_string();
    let lines = match request.as_str() {
        "GET /api/stream/event" => events.lock().unwrap().take(),
        "GET /api/bot/game/stream/g1" => game.lock().unwrap().take(),
        _ => None,
    };
    if let Some(mut lines) = lines {
        let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        socket.write_all(head.as_bytes()).await.unwrap();
        while let Some(line) = lines.recv().await {
            let chunk = format!("{:x}\r\n{line}\n\r\n", line.len() + 1);
            if socket.write_all(chunk.as_bytes()).await.is_err() {
                return;
            }
        }
        return;
    }
    if request.starts_with("POST") {
        let _ = posts.send(request.clone());
    }
    let body = r#"{"id":"us","username":"Us","ok":true}"#;
    let answer = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(answer.as_bytes()).await;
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (event, events) = stream();
    let (line, game) = stream();
    let (posted, mut posts) = unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::spawn(serve(socket, events.clone(), game.clone(), posted.clone()));
        }
    });
    let turns = Arc::new(Mutex::new(Vec::new()));
    let bot = BotClient::with_base("no-token".into(), base);
    let engine = Arc::new(Recorder(Arc::clone(&turns)));
    tokio::spawn(lichess_bot::run_with(bot, engine));
    let mut next = async || {
        let post = tokio::time::timeout(Duration::from_secs(10), posts.recv());
        post.await
            .expect("the bot answers")
            .expect("the server runs")
    };

    event.send(challenge("c0", "atomic")).unwrap();
    assert_eq!(next().await, "POST /api/challenge/c0/decline");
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
    assert_eq!(next().await, "POST /api/challenge/c2/decline");
    line.send(r#"{"type":"gameState","moves":"","status":"resign"}"#.into())
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    event.send(challenge("c3", "standard")).unwrap();
    assert_eq!(next().await, "POST /api/challenge/c3/accept");
}
