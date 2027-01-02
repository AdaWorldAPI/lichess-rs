# lichess-rs — the BOT ELO endgame harness

> A lichess BOT account plays real games; the rating that comes back is the
> measurement. This repo is the live-rating vehicle for the `stockfish-rs`
> engine ladder — **ELO is measured, never asserted** (iron rule 2, see
> `CLAUDE.md`). Operator-seeded 2026-07-12 ("scaffold a rust harness for the
> BOT ELO endgame").

## The measurement landscape

The whole point of this repo is that there is exactly one place an engine can
acquire a *live, third-party, longitudinal* rating:

| Anchor | What it gives an engine | Access |
|---|---|---|
| **lichess Bot API** (`/api/bot/*`) | A real, public, Glicko-2 rating on a BOT account, earned in real games against humans and other bots. The only live rating anchor open to engines. | Free; a dedicated account upgraded via `POST /api/bot/account/upgrade` (irreversible, requires zero games played) + a `bot:play` token. |
| **lichess open database** (`database.lichess.org`) | Offline anchors: 4M+ rating-labeled puzzles (CSV, CC0) for strength curves by rating bucket and tactical theme; monthly PGN dumps for calibration. | Free static downloads, no account, no rate limit. |
| **fishnet** | Offline anchor: Stockfish's own distributed analysis network — a reference eval to diff against, not a rating. | Open source. |
| **chess.com** | Nothing, for us: its API is gated to human players; engine/bot accounts have no sanctioned rating path. | Closed to engines. |

So: live rating = lichess BOT account; everything else is an offline
calibration signal. A strength claim in this workspace carries a game count
and a rating deviation, or it does not get made.

## Architecture

```
                    lichess.org
                        │  ndjson streams + REST (rustls only)
        ┌───────────────┴───────────────┐
        │  crates/lichess-bot (bin)     │  event loop:
        │  api.rs   typed stream shapes │  /api/stream/event → accept standard
        │  game.rs  per-game task       │  challenges → per-game stream →
        │  main.rs  challenge policy    │  position replay (shakmaty) →
        └───────────────┬───────────────┘  Game::play → POST move
                        │ Arc<dyn Engine + Send + Sync>
        ┌───────────────┴───────────────┐
        │  crates/engine-adapter (lib)  │  the Engine trait
        │  MaterialGreedy               │  zero-dep default (toy)
        └───────────────┬───────────────┘
                        │ detached (excluded) crate, sibling checkouts
        ┌───────────────┴───────────────────────────┐
        │  crates/engine-adapter-stockfish           │
        │  Search = Stockfish's search on the clock, │
        │    thinking ahead on the opponent's time   │
        │  L1Static = argmax mover-POV static NNUE   │
        │    eval: -evaluate(net, pos.play(m))       │
        │  (stockfish-rs → shakmaty fork + ndarray)  │
        └────────────────────────────────────────────┘
```

The engine ladder starts at a known floor and climbs: `MaterialGreedy` (toy)
→ `L1Static` (static NNUE eval, no search) → `Search` (Stockfish's search as
ported in `stockfish_rs::sf`, with `stockfish_rs::ahead` on the opponent's
time). Each rung gets its own BOT-account measurement window. Two rungs can be
compared offline first:
`cargo run --release --example match -- ahead search 24 10`.

- **Token**: `LICHESS_BOT_TOKEN` env var, scope `bot:play`, never committed.
- **Etiquette** (iron rule 6): long-lived streams (never polling), bounded
  reconnect backoff, `Retry-After` honored on 429, BOT account only —
  the client has no code path to the Board API.
- **Skeleton honesty**: everything unverified against the live API carries a
  `TODO(probe-first)` marker in source. The next step for those sites is a
  live probe with a real token, not more code.

## Building

Default workspace — self-contained, crates.io deps only, stable toolchain:

```sh
cargo check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
LICHESS_BOT_TOKEN=... cargo run -p lichess-bot   # needs a real BOT token
```

The stockfish arm (`crates/engine-adapter-stockfish`) path-deps the
AdaWorldAPI sibling forks per the workspace P0 fork policy, laid out
side-by-side (the same sibling-checkout convention tesseract-rs CI uses with
lance-graph, and stockfish-rs CI uses with shakmaty/ndarray):

```
<workspace>/
├── lichess-rs/       # this repo
├── stockfish-rs/     # AdaWorldAPI/stockfish-rs  (→ pulls the two below)
├── shakmaty/         # AdaWorldAPI/shakmaty      (crate at shakmaty/shakmaty)
├── ndarray/          # AdaWorldAPI/ndarray
└── lance-graph/      # AdaWorldAPI/lance-graph   (stockfish-rs dev-dep)
```

Symlinks to existing checkouts work (kernel path resolution follows the link
before resolving `..`, so the forks' own `../` path deps land correctly):

```sh
ln -s /home/user/stockfish-rs /workspace/stockfish-rs   # etc.
cargo +1.95 check --manifest-path crates/engine-adapter-stockfish/Cargo.toml
cargo +1.95 test  --manifest-path crates/engine-adapter-stockfish/Cargo.toml
```

Toolchain 1.95 for that arm (the ndarray manifest gate). The net-gated test
reads `nn-36f9fbc7c134.nnue` via `$STOCKFISH_NET_2` (or
`/workspace/networks/`) and skips when absent, same convention as
stockfish-rs.

Why the stockfish arm is a **detached excluded crate** rather than a cargo
feature: cargo loads optional path-dep manifests unconditionally, so a
feature-gated `stockfish-rs` dep inside a workspace member would break even
the default `cargo check` whenever the sibling is absent (measured, not
assumed). Excluding the crate keeps the default workspace standalone.

Two shakmaty packages meet inside the stockfish arm — registry `=0.30.0`
(the `Engine` trait's types) and the fork `0.30.1` (stockfish-rs's types).
`L1Static` bridges them losslessly at the trait boundary via FEN/UCI strings
and re-validates the returned move against the caller's position.

## Deploying (Railway)

`deploy/Dockerfile` builds `lichess-bot-stockfish`, the bot loop driving the
`Search` engine. It clones the four siblings next to this repo, fetches
the public net `nn-36f9fbc7c134.nnue` from `ENGINE_NET_URL` and checks its sha256. The
image is a worker: it serves no HTTP port.

On the Railway service: Dockerfile path `deploy/Dockerfile`, and one secret,
`LICHESS_BOT_TOKEN` (a `bot:play` token of an upgraded BOT account). Without
the token the bot exits at start-up with a config error, so set it before the
first deploy.

Every game in progress keeps one core busy, on the opponent's time as well.
These variables are optional:

- `LICHESS_MAX_GAMES`: games at once, 2 by default. Further challenges are
  declined with "later". Games without a clock are always declined, and one that is there
  takes no seat.
- `LICHESS_CHALLENGE=1`: while two seats are free, challenge the bot with the nearest
  rating, at most 400 points away, to a rated game at 3+2; one seat stays for those who
  challenge the bot. Off by default. At most `LICHESS_CHALLENGES_PER_DAY` times in 24
  hours, 20 unless set, and the same bot once.
- `LICHESS_TOURNAMENT=id` or `id:team`: play in this arena tournament. Its organiser must
  allow bots ("Bot players are allowed" on its page). The bot enters it as soon as it can, and
  from 15 minutes before the start until the end it neither challenges nor accepts
  challenges. A team battle needs the team as well, and the bot must be a member already:
  sign in as the bot in a browser and join the team. Taking the variable away does not
  withdraw the bot from a tournament it has entered; do that on the tournament's page.
- `STOCKFISH_PONDER=0`: do not think on the opponent's time.
- `STOCKFISH_HASH_MB`: the transposition table of each game, 64 by default.
- `STOCKFISH_THREADS`: the threads of each game, 1 by default. They also think on the
  opponent's time, so a game uses that many cores all the time, and two games twice as many.
- `STOCKFISH_STAKE`: an experiment, 0 (off) by default. What a move may cost, a pawn
  being 208, to be played for development, tempo and space. No gain was measured.
- `STOCKFISH_BOOK=1`: play the opening from the book of `stockfish-rs`, which learns from the
  bot's results against the same opponent. Off by default. It begins with the games in
  `crates/engine-adapter-stockfish/games.tsv`; what it learns after that is gone when the
  bot restarts.
- `STOCKFISH_BOOK_SHARP`: how much the book prefers moves after which strong players drew less
  often, in thousandths of a point; 200 by default, 0 plays what scored best. Measured over 600
  games each of 3 s and 0.03 s a move against the search without a book at half the time, its
  first two moves as strong players play them: +129 Elo with 200 (95 %: 114 to 145), +104 with 0
  (90 to 119), +100 without a book (86 to 114).
- `STOCKFISH_ENGINE=static`: play `L1Static` instead.

The engine is compiled for the CPU of the machine that builds the image
(`crates/engine-adapter-stockfish/.cargo/config.toml`); it does not start on an
older one.

The plain `lichess-bot` binary in the default workspace still plays the toy
`MaterialGreedy`; both binaries share `lichess_bot::run(engine)`.

## Game-database layer (design, operator-directed)

**Status: design/queued — none of this is implemented.**

Categorized game databases (openings by ECO, endgame classes, tactical-theme
puzzle buckets, per-rating-band human games) will be **lazy-loaded from baked
release files**, following the shipped precedent in lance-graph
`crates/bgz-tensor` (`src/hydrate.rs` + `data/manifest.json`):

- **Baked shards as GitHub release assets** — the repo carries only a
  `manifest.json` (source, shard list, byte sizes, release tag); the binary
  data lives on a release (bgz-tensor precedent: 41 shards, 685 MB, tag
  `v0.1.0-bgz-data`).
- **sha256 per shard in the manifest**; a `--verify` path recomputes and
  compares before any shard is trusted.
- **`--download / --reindex / --verify` hydrate binary** — download pulls
  enabled shards from the release; reindex rebuilds shards locally from the
  upstream source (for us: the CC0 lichess database dumps); verify checks
  integrity. Feature flags select which categories hydrate, zero download by
  default.
- **Eventually JIT-compiled access paths**: hot query shapes over the baked
  databases (opening-book probe, endgame-class lookup, puzzle-battery
  iteration) compiled at runtime via jitson/Cranelift through
  lance-graph-planner, the same JIT seam the planner already exposes.

Sequencing: the puzzle battery (offline strength curve from the CC0 puzzle
CSV) is the first consumer and needs only the manifest + verify + download
paths; the JIT layer waits until a measured hot path justifies it
(probe-first — no mechanism lands without a measurement gate).

## License

GPL-3.0 — forced and embraced: lichess-rs consumes `stockfish-rs`, which is
GPL-3.0 as a derivative of both Stockfish (GPLv3) and shakmaty (GPL-3.0).
Full text in `LICENSE`. Never vendor this code into non-GPL siblings.
