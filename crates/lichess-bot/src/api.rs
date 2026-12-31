//! Typed Lichess Bot API surface: the ndjson event/game stream shapes and the
//! HTTP client for the four endpoints a minimal bot loop needs.
//!
//! Scope, deliberately (same bright line as the stockfish-web feasibility
//! memo): this module only ever talks to `/api/account`, `/api/stream/event`,
//! `/api/bot/*`, `/api/challenge/*`, and `/api/tournament/{id}` with its `/join`. There is no code path that could be
//! pointed at a human account's games — engine assistance is permitted ONLY
//! through a BOT account. Do not add Board API (`/api/board/*`) calls here.
//!
//! Field shapes below follow the documented Lichess API
//! (<https://lichess.org/api>). Where a shape has not been exercised against
//! the live API from this codebase, the struct carries an honest
//! `TODO(probe-first)` — this is a harness skeleton, not a claimed-working
//! bot.

use std::future::Future;
use std::time::{Duration, Instant};

use serde::Deserialize;

/// Default Lichess API origin; configurable so tests can point the client at
/// a mock server.
pub const DEFAULT_BASE: &str = "https://lichess.org";

/// How long to wait for a connection, and for the answer to a move.
const ANSWER: Duration = Duration::from_secs(10);

// ── ndjson event stream (`GET /api/stream/event`) ──────────────────────────

/// A `challenge` / `challengeCanceled` / `challengeDeclined` event's payload.
#[derive(Debug, Deserialize)]
pub struct Challenge {
    pub id: String,
    /// `true` for rated challenges. BOT accounts have real ratings on
    /// lichess — rated bot-vs-bot / bot-vs-human games are the ELO
    /// measurement vehicle this harness exists for.
    #[serde(default)]
    pub rated: bool,
    pub variant: Variant,
    #[serde(default)]
    pub speed: Speed,
    /// Challenger user, absent for open challenges.
    #[serde(default)]
    pub challenger: Option<ChallengeUser>,
}

/// `"bullet" | "blitz" | "rapid" | "classical" | "correspondence"`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(transparent)]
pub struct Speed(pub String);

impl Speed {
    /// Days for a move, or no clock at all: lichess calls both correspondence. Such a game
    /// takes hardly any time to play, but can go on for weeks when nobody moves.
    pub fn is_slow(&self) -> bool {
        self.0 == "correspondence"
    }
}

/// What a `challengeDeclined` event says about a challenge of ours, as far as it is logged.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Declined {
    pub dest_user: ChallengeUser,
    pub decline_reason: String,
}

#[derive(Debug, Deserialize)]
pub struct Variant {
    /// `"standard"`, `"chess960"`, `"atomic"`, ... — the accept gate keys on
    /// this.
    pub key: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct ChallengeUser {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
}

/// The `game` object carried by `gameStart` / `gameFinish` events.
///
/// TODO(probe-first): verify against live API — docs show the id under
/// `gameId` (with `fullId` alongside); older payloads used `id`. Both are
/// accepted here via alias until a live stream pins it.
#[derive(Debug, Deserialize)]
pub struct GameEventInfo {
    #[serde(alias = "id")]
    pub game_id: Option<String>,
    #[serde(rename = "gameId")]
    pub game_id_alt: Option<String>,
    #[serde(default)]
    pub speed: Speed,
}

impl GameEventInfo {
    /// The 8-char game id, from whichever field the payload used.
    pub fn id(&self) -> Option<&str> {
        self.game_id_alt.as_deref().or(self.game_id.as_deref())
    }
}

// ── ndjson game stream (`GET /api/bot/game/stream/{id}`) ───────────────────

/// First line of a game stream: the full initial state.
#[derive(Debug, Deserialize)]
pub struct GameFull {
    pub id: String,
    pub white: GamePlayer,
    pub black: GamePlayer,
    /// `"startpos"` or a FEN string.
    #[serde(rename = "initialFen", default = "startpos")]
    pub initial_fen: String,
    /// The embedded current state (moves so far, clocks, status).
    pub state: GameState,
    /// `null` or missing for a game without a clock.
    #[serde(default)]
    pub clock: Option<serde_json::Value>,
}

fn startpos() -> String {
    "startpos".to_string()
}

/// One player slot in `gameFull`. Bots appear with `id`/`name`; Stockfish AI
/// opponents appear as `aiLevel` only, so every field is optional.
#[derive(Debug, Deserialize)]
pub struct GamePlayer {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(rename = "aiLevel", default)]
    pub ai_level: Option<u32>,
    #[serde(default)]
    pub rating: Option<i32>,
}

/// A `gameState` line (also embedded as `gameFull.state`).
#[derive(Debug, Deserialize)]
pub struct GameState {
    /// Space-separated UCI moves for the whole game so far, e.g.
    /// `"e2e4 e7e5 g1f3"`. Turn detection = move-count parity vs our color.
    #[serde(default)]
    pub moves: String,
    /// White/Black remaining clock, milliseconds.
    #[serde(default)]
    pub wtime: u64,
    #[serde(default)]
    pub btime: u64,
    /// White/Black increment per move, milliseconds.
    #[serde(default)]
    pub winc: u64,
    #[serde(default)]
    pub binc: u64,
    /// `"started"`, `"mate"`, `"resign"`, `"draw"`, `"aborted"`, ...
    #[serde(default)]
    pub status: String,
    /// `"white"` or `"black"`, once somebody has won.
    #[serde(default)]
    pub winner: Option<String>,
}

impl GameState {
    /// The game is still in progress.
    ///
    /// TODO(probe-first): verify against live API whether any other status
    /// keyword (e.g. `"created"`) can appear on a bot game stream before
    /// `"started"`.
    pub fn is_running(&self) -> bool {
        self.status == "started" || self.status == "created"
    }
}

/// `GET /api/account`, our own id for color detection, and a line of
/// `GET /api/bot/online`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub perfs: Perfs,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub tos_violation: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Perfs {
    #[serde(default)]
    pub blitz: Perf,
}

/// A rating. `prov` only appears while it is provisional.
#[derive(Clone, Debug, Deserialize)]
pub struct Perf {
    pub games: u32,
    pub rating: u32,
    #[serde(default)]
    pub prov: bool,
}

/// What lichess starts everybody with.
impl Default for Perf {
    fn default() -> Self {
        Perf {
            games: 0,
            rating: 1500,
            prov: true,
        }
    }
}

/// What `GET /api/tournament/{id}` says about an arena, as far as the bot needs it.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Arena {
    /// Only before the start.
    pub seconds_to_start: Option<u64>,
    pub is_finished: bool,
    pub bots_allowed: bool,
}

// ── errors ──────────────────────────────────────────────────────────────────

/// Bot-level error. Small on purpose; the loop's failure mode is
/// log-and-reconnect, not fine-grained recovery.
#[derive(Debug)]
pub enum BotError {
    /// Missing/invalid configuration (e.g. `LICHESS_BOT_TOKEN` unset).
    Config(String),
    /// Transport failure (network, TLS, timeout).
    Http(String),
    /// Lichess answered with a non-success status.
    Api(String),
    /// Lichess answered "too many requests"; wait at least this long, if it said so.
    TooMany(Duration),
    /// A stream line did not parse as the expected JSON shape.
    Json(String),
    /// Local chess-logic failure (illegal move in stream, bad FEN).
    Game(String),
}

impl std::fmt::Display for BotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BotError::Config(m) => write!(f, "config error: {m}"),
            BotError::Http(m) => write!(f, "http error: {m}"),
            BotError::Api(m) => write!(f, "lichess api error: {m}"),
            BotError::TooMany(_) => write!(f, "too many requests"),
            BotError::Json(m) => write!(f, "json error: {m}"),
            BotError::Game(m) => write!(f, "game error: {m}"),
        }
    }
}

impl std::error::Error for BotError {}

impl From<reqwest::Error> for BotError {
    fn from(e: reqwest::Error) -> Self {
        BotError::Http(e.to_string())
    }
}

impl From<serde_json::Error> for BotError {
    fn from(e: serde_json::Error) -> Self {
        BotError::Json(e.to_string())
    }
}

// ── ndjson line assembly ────────────────────────────────────────────────────

/// Incremental ndjson splitter: feed raw byte chunks from
/// `Response::bytes_stream()`, get back complete non-empty lines. Lichess
/// sends bare `\n` keep-alives on idle streams; those are dropped here.
#[derive(Default)]
pub struct NdjsonLines {
    buf: Vec<u8>,
}

impl NdjsonLines {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a chunk; return every complete line it closed (trimmed,
    /// keep-alive blanks removed). Bytes after the last `\n` stay buffered.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            if !line.is_empty() {
                out.push(line.to_string());
            }
        }
        out
    }
}

// ── the HTTP client ─────────────────────────────────────────────────────────

/// Minimal Lichess Bot API client: one shared `reqwest::Client` (connection
/// pooling), bearer token, configurable origin.
pub struct BotClient {
    client: reqwest::Client,
    token: String,
    base: String,
    /// How long a stream may say nothing before it counts as broken. lichess sends an empty
    /// line every few seconds when there is nothing else.
    pub silence: Duration,
    /// How long the bot is new, see [`is_new`](Self::is_new).
    pub new_for: Duration,
    begun: Instant,
}

impl BotClient {
    /// Token must carry the `bot:play` scope and belong to an account already
    /// upgraded via `POST /api/bot/account/upgrade` (irreversible; requires
    /// zero games played). Sourced from `LICHESS_BOT_TOKEN` — env only, never
    /// committed (iron rule 7).
    pub fn new(token: String) -> Self {
        Self::with_base(token, DEFAULT_BASE.to_string())
    }

    pub fn with_base(token: String, base: String) -> Self {
        Self {
            client: reqwest::Client::builder()
                // lichess may refuse requests that do not say what sends them.
                .user_agent(concat!("lichess-bot/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(ANSWER)
                .build()
                .expect("a client with a name and a timeout"),
            token,
            base,
            silence: Duration::from_secs(30),
            new_for: Duration::from_secs(60),
            begun: Instant::now(),
        }
    }

    /// Whether the bot that ran before may still be there. lichess gives a stream only to
    /// the last one that opened it, so the two close each other's.
    pub fn is_new(&self) -> bool {
        self.begun.elapsed() < self.new_for
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    /// `GET /api/account` — who are we (id drives color detection).
    pub async fn account(&self) -> Result<User, BotError> {
        let resp = self.get("/api/account").send().await?;
        Ok(success("GET /api/account", resp).await?.json().await?)
    }

    /// `GET /api/bot/online`: the bots that are online, as many as
    /// lichess lists. They come in no order of rating: of the first hundred only a few are near ours.
    pub async fn online_bots(&self) -> Result<Vec<User>, BotError> {
        let resp = self.get("/api/bot/online?nb=512").send().await?;
        let text = success("GET /api/bot/online", resp).await?.text().await?;
        let lines = text.lines().filter(|l| !l.trim().is_empty());
        Ok(lines.map(serde_json::from_str).collect::<Result<_, _>>()?)
    }

    /// `POST /api/challenge/{username}`: a rated game of standard chess. The clock is in
    /// seconds, and seconds for every move. Not accepted, it expires after 20 seconds.
    ///
    /// TODO(probe-first): written from the API's documentation, not yet sent to lichess.
    pub async fn challenge(&self, username: &str, clock: (u32, u32)) -> Result<(), BotError> {
        let form = [
            ("rated", "true".to_string()),
            ("clock.limit", clock.0.to_string()),
            ("clock.increment", clock.1.to_string()),
            ("color", "random".to_string()),
            ("variant", "standard".to_string()),
        ];
        let path = format!("/api/challenge/{username}");
        let resp = self.post(&path).form(&form).send().await?;
        success(&format!("POST {path}"), resp).await?;
        Ok(())
    }

    /// `GET /api/tournament/{id}`: when an arena starts, and whether it is over.
    pub async fn tournament(&self, id: &str) -> Result<Arena, BotError> {
        let path = format!("/api/tournament/{id}");
        let resp = self.get(&path).send().await?;
        Ok(success(&format!("GET {path}"), resp).await?.json().await?)
    }

    /// `POST /api/tournament/{id}/join`, for a team in a team battle. The documentation asks
    /// for a token with `tournament:write`; lichess's own code takes `bot:play` as well.
    ///
    /// TODO(probe-first): not yet sent to lichess.
    pub async fn join_tournament(&self, id: &str, team: Option<&str>) -> Result<(), BotError> {
        let path = format!("/api/tournament/{id}/join");
        let form: Vec<_> = team.map(|team| ("team", team)).into_iter().collect();
        let resp = self.post(&path).form(&form).send().await?;
        success(&format!("POST {path}"), resp).await?;
        Ok(())
    }

    /// `GET /api/stream/event` — open the long-lived account event stream.
    /// The caller owns line splitting + reconnect.
    pub async fn open_event_stream(&self) -> Result<reqwest::Response, BotError> {
        self.open("/api/stream/event").await
    }

    /// `GET /api/bot/game/stream/{id}` — open the per-game stream.
    pub async fn open_game_stream(&self, game_id: &str) -> Result<reqwest::Response, BotError> {
        self.open(&format!("/api/bot/game/stream/{game_id}")).await
    }

    async fn open(&self, path: &str) -> Result<reqwest::Response, BotError> {
        let resp = self.heard(self.get(path).send()).await??;
        success(&format!("GET {path}"), resp).await
    }

    /// Wait for a stream, but no longer than [`Self::silence`].
    pub(crate) async fn heard<T>(&self, stream: impl Future<Output = T>) -> Result<T, BotError> {
        let heard = tokio::time::timeout(self.silence, stream).await;
        heard.map_err(|_| BotError::Http(format!("silent for {:?}", self.silence)))
    }

    /// `POST /api/challenge/{id}/accept`.
    pub async fn accept_challenge(&self, challenge_id: &str) -> Result<(), BotError> {
        let resp = self
            .post(&format!("/api/challenge/{challenge_id}/accept"))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(BotError::Api(format!(
                "POST /api/challenge/{challenge_id}/accept: {}",
                resp.status()
            )));
        }
        Ok(())
    }

    /// `POST /api/challenge/{id}/decline`.
    ///
    /// TODO(probe-first): verify against live API — the documented body is a
    /// form field `reason` with a fixed keyword set (`"variant"`,
    /// `"generic"`, ...). Unverified from this codebase.
    pub async fn decline_challenge(
        &self,
        challenge_id: &str,
        reason: &str,
    ) -> Result<(), BotError> {
        let resp = self
            .post(&format!("/api/challenge/{challenge_id}/decline"))
            .form(&[("reason", reason)])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(BotError::Api(format!(
                "POST /api/challenge/{challenge_id}/decline: {}",
                resp.status()
            )));
        }
        Ok(())
    }

    /// `POST /api/bot/game/{id}/move/{uci}` — submit our move.
    ///
    /// Without an answer in time it is unknown whether the move was played; the game's
    /// stream tells when it is opened again.
    pub async fn play_move(&self, game_id: &str, uci: &str) -> Result<(), BotError> {
        let path = format!("/api/bot/game/{game_id}/move/{uci}");
        let resp = self.post(&path).timeout(ANSWER).send().await?;
        success(&format!("POST {path}"), resp).await.map(drop)
    }
}

/// The response, if it is one of success. For 429 how long to wait at least: the
/// documentation asks for a minute, and a `Retry-After` counts when there is one. Any other
/// refusal comes with the reason that lichess gives, or the beginning of it.
async fn success(request: &str, resp: reqwest::Response) -> Result<reqwest::Response, BotError> {
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let after = resp.headers().get(reqwest::header::RETRY_AFTER);
        let after = after.and_then(|v| v.to_str().ok()?.parse().ok());
        return Err(BotError::TooMany(Duration::from_secs(after.unwrap_or(0))));
    }
    if !resp.status().is_success() {
        let status = resp.status();
        let reason: String = resp.text().await.unwrap_or_default();
        let reason: String = reason.chars().take(200).collect();
        return Err(BotError::Api(format!("{request}: {status} {reason}")));
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndjson_splits_lines_and_drops_keepalives() {
        let mut lines = NdjsonLines::new();
        // One complete line, a keep-alive blank, and a partial tail.
        let got = lines.push(b"{\"a\":1}\n\n{\"b");
        assert_eq!(got, vec!["{\"a\":1}".to_string()]);
        // The tail completes on the next chunk.
        let got = lines.push(b"\":2}\n");
        assert_eq!(got, vec!["{\"b\":2}".to_string()]);
        // Nothing buffered afterwards.
        assert!(lines.push(b"").is_empty());
    }

    #[test]
    fn game_state_line_parses() {
        // Shape from the documented Bot API game stream.
        let line = r#"{"type":"gameState","moves":"e2e4 e7e5","wtime":60000,"btime":59000,"winc":0,"binc":0,"status":"started"}"#;
        let gs: GameState = serde_json::from_str(line).expect("parses");
        assert_eq!(gs.moves, "e2e4 e7e5");
        assert!(gs.is_running());
    }

    #[test]
    fn challenge_event_payload_parses() {
        let payload = r#"{"id":"abcdefgh","rated":true,"variant":{"key":"standard"},"speed":"blitz","challenger":{"id":"somebot","title":"BOT"}}"#;
        let c: Challenge = serde_json::from_str(payload).expect("parses");
        assert_eq!(c.variant.key, "standard");
        assert!(c.rated);
        assert_eq!(c.challenger.expect("present").id, "somebot");
    }

    #[test]
    fn a_declined_challenge_says_by_whom_and_why() {
        let payload = r#"{"id":"H9fIRZUk","destUser":{"id":"bobby","name":"Bobby","title":"BOT"},"declineReason":"This time control is too fast for me","declineReasonKey":"toofast"}"#;
        let c: Declined = serde_json::from_str(payload).expect("parses");
        assert_eq!(c.dest_user.id, "bobby");
        assert_eq!(c.decline_reason, "This time control is too fast for me");
    }

    #[test]
    fn game_event_info_accepts_both_id_spellings() {
        let a: GameEventInfo = serde_json::from_str(r#"{"gameId":"12345678"}"#).expect("parses");
        assert_eq!(a.id(), Some("12345678"));
        let b: GameEventInfo = serde_json::from_str(r#"{"id":"87654321"}"#).expect("parses");
        assert_eq!(b.id(), Some("87654321"));
    }
}
