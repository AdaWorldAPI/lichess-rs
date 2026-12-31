//! While the engine thinks, the game can go on without it: another bot with the same account
//! moves. What it thought of is then for a position that is gone, and is not sent.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use engine_adapter::Engine;
use lichess_bot::api::BotClient;
use shakmaty::uci::UciMove;
use shakmaty::{Chess, Move, Position};

mod server;

/// Thinks half a second. Its moves are legal in either position, but differ.
struct Slow(Arc<AtomicUsize>);

impl Engine for Slow {
    fn best_move(&self, pos: &Chess) -> Option<Move> {
        self.0.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(500));
        let uci: UciMove = ["a2a3", "b2b3"][pos.fullmoves().get() as usize - 1]
            .parse()
            .unwrap();
        uci.to_move(pos).ok()
    }
    fn name(&self) -> &str {
        "slow"
    }
}

/// The first move that is sent, and how often the engine thought, when `meanwhile` comes on
/// the stream while it thinks about the first position.
async fn sent(meanwhile: &[&str]) -> (String, usize) {
    let (base, event, line, mut posts, _) = server::start().await;
    let thought = Arc::new(AtomicUsize::new(0));
    let bot = BotClient::with_base("no-token".into(), base);
    let engine = Arc::new(Slow(Arc::clone(&thought)));
    tokio::spawn(lichess_bot::run_with(bot, engine, None, None));
    let start = r#"{"type":"gameStart","game":{"gameId":"g1","speed":"blitz"}}"#;
    event.send(start.into()).unwrap();
    line.send(full("")).unwrap();
    while thought.load(Ordering::Relaxed) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for text in meanwhile {
        line.send(text.to_string()).unwrap();
    }
    let post = tokio::time::timeout(Duration::from_secs(5), posts.recv()).await;
    let post = post.expect("a move").unwrap();
    let uci = post.strip_prefix("POST /api/bot/game/g1/move/").unwrap();
    (uci.to_string(), thought.load(Ordering::Relaxed))
}

fn full(moves: &str) -> String {
    format!(
        r#"{{"type":"gameFull","id":"g1","white":{{"id":"us"}},"black":{{"id":"them"}},"state":{{"status":"started","moves":"{moves}"}}}}"#
    )
}

fn state(moves: &str) -> String {
    format!(r#"{{"type":"gameState","status":"started","moves":"{moves}"}}"#)
}

const LATER: &str = "e2e4 e7e5";

#[tokio::test(flavor = "multi_thread")]
async fn a_move_for_a_position_that_is_gone_is_not_sent() {
    let (undisturbed, on_the_stream, taken) = (
        sent(&[]).await,
        sent(&[&state("e2e4"), &state(LATER)]).await,
        // The other bot has the stream; what happened there shows when ours is back.
        sent(&[server::TAKEN, &full(LATER)]).await,
    );
    assert_eq!(undisturbed, ("a2a3".to_string(), 1));
    assert_eq!(on_the_stream, ("b2b3".to_string(), 2));
    assert_eq!(taken, ("b2b3".to_string(), 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn when_nothing_has_changed_it_does_not_think_again() {
    // The connection broke, or the opponent offered a draw.
    let once = ("a2a3".to_string(), 1);
    assert_eq!(sent(&[server::TAKEN, &full("")]).await, once);
    assert_eq!(sent(&[server::BREAK, &full("")]).await, once);
    assert_eq!(sent(&[&state("")]).await, once);
}
