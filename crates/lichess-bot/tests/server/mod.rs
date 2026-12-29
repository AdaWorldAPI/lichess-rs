//! A server that speaks as much of the lichess Bot API as the bot uses, written from the
//! API's documentation.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// The bots that are online. We have no rating yet, so 1500 counts.
const BOTS: &str = r#"{"id":"us","username":"Us","title":"BOT","perfs":{"blitz":{"games":9,"rating":1500,"rd":45,"prog":0}}}
{"id":"strong","username":"Strong","title":"BOT","perfs":{"blitz":{"games":9,"rating":2900,"rd":45,"prog":0}}}
{"id":"tired","username":"Tired","title":"BOT","perfs":{"blitz":{"games":9,"rating":1700,"rd":45,"prog":0}}}
{"id":"even","username":"Even","title":"BOT","perfs":{"blitz":{"games":9,"rating":1510,"rd":45,"prog":0}}}
"#;

/// One stream the bot holds open: what is sent here arrives there as a line.
type Lines = Arc<Mutex<Option<UnboundedReceiver<String>>>>;

fn stream() -> (UnboundedSender<String>, Lines) {
    let (tx, rx) = unbounded_channel();
    (tx, Arc::new(Mutex::new(Some(rx))))
}

/// What the server says about the tournament `t1`.
type Arena = Arc<Mutex<String>>;

async fn serve(
    mut socket: TcpStream,
    events: Lines,
    game: Lines,
    posts: UnboundedSender<String>,
    arena: Arena,
) {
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
        let length = head.lines().find_map(|l| {
            let (name, value) = l.split_once(": ")?;
            let length = name.eq_ignore_ascii_case("content-length");
            length.then(|| value.parse::<usize>().unwrap())
        });
        let mut form = vec![0; length.unwrap_or(0)];
        socket.read_exact(&mut form).await.unwrap();
        let form = String::from_utf8(form).unwrap();
        let _ = posts.send(format!("{request} {form}").trim_end().to_string());
    }
    let arena = arena.lock().unwrap().clone();
    let (status, body) = match request.as_str() {
        "GET /api/bot/online?nb=100" => ("200 OK", BOTS),
        "POST /api/challenge/tired" => ("429 Too Many Requests", "{}"),
        "GET /api/tournament/t1" => ("200 OK", arena.as_str()),
        _ => ("200 OK", r#"{"id":"us","username":"Us","ok":true}"#),
    };
    let answer = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(answer.as_bytes()).await;
}

/// Start the server; what the bot posts arrives in the fourth part, with its form.
/// The last part is what it says about the tournament.
pub async fn start() -> (
    String,
    UnboundedSender<String>,
    UnboundedSender<String>,
    UnboundedReceiver<String>,
    Arena,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (event, events) = stream();
    let (line, game) = stream();
    let (posted, posts) = unbounded_channel();
    let arena = Arena::default();
    let says = Arc::clone(&arena);
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let (events, game) = (events.clone(), game.clone());
            tokio::spawn(serve(socket, events, game, posted.clone(), arena.clone()));
        }
    });
    (base, event, line, posts, says)
}
