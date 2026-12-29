# CLAUDE.md — lichess-rs

Read first, every session. This repo follows the AdaWorldAPI Rust standards
and the probe-first discipline of its siblings (`../stockfish-rs/CLAUDE.md`,
`../tesseract-rs/CLAUDE.md`).

## What this is

The **BOT ELO endgame harness**: a lichess BOT account plays real games with
`stockfish-rs`-backed engines; the rating that comes back is the measurement.
This repo is the live-rating vehicle — event loop, engine adapters, and (queued)
the measurement ledger + game-database layer. See `README.md`.

## Iron rules

1. **Consume, never re-implement.** shakmaty owns rules/movegen/FEN/UCI;
   `stockfish-rs` owns eval/search; `lance-graph-contract` owns shared types
   when they appear. No parallel board type, no local eval function, no
   hand-rolled movegen — a needed primitive that doesn't exist upstream is
   filed upstream, proven there, consumed here.
2. **ELO is measured, never asserted.** Every strength claim carries a game
   count and a rating deviation. "L1Static should be ~X ELO" is banned
   phrasing; "L1Static: rating R after N games, RD=D" is the only sanctioned
   shape. Code and docs claim mechanism, not strength.
3. **License: GPL-3.0.** This crate consumes `stockfish-rs` (GPL-3.0,
   derivative of Stockfish GPLv3 + shakmaty GPL-3.0), so lichess-rs is
   GPL-3.0. Never vendor code from this repo into non-GPL siblings.
4. **Scope cargo commands.** Default workspace: `-p lichess-bot` /
   `-p engine-adapter` (or `--workspace` — this workspace is self-contained,
   so `--workspace` is safe HERE, unlike in tesseract-rs). The stockfish arm
   is detached: always drive it via
   `cargo +1.95 <cmd> --manifest-path crates/engine-adapter-stockfish/Cargo.toml`
   and never let a cargo invocation walk into the sibling checkouts' own
   workspaces.
5. **No model identifier** in any committed artifact (chat only).
6. **Bot etiquette.** Respect lichess API rate limits (long-lived streams,
   never polling; on HTTP 429 honor `Retry-After` before ANY further call;
   reconnect with bounded backoff). BOT account only — the client speaks
   `/api/bot/*` + `/api/challenge/*` + `/api/account` + `/api/stream/event`, and
   `/api/tournament/{id}` + its `/join` for an arena that allows bots (owner
   decision, 2026-12-29), exclusively; Board API
   (`/api/board/*`) calls are forbidden in this codebase. Never masquerade as
   a human: no engine moves on a human account, ever.
7. **Secrets via env only.** `LICHESS_BOT_TOKEN` (scope `bot:play`) comes
   from the environment; it is never committed, logged, or echoed into a
   file. `.env` is gitignored as a backstop, not a sanctioned storage place.

## Layout facts a session needs

- **Two shakmaty packages exist in the stockfish arm's graph** — registry
  `=0.30.0` (the `Engine` trait's types, pinned in `engine-adapter`) and the
  AdaWorldAPI fork `0.30.1` (what `stockfish-rs` path-deps). Incompatible
  types; `L1Static` bridges via FEN/UCI strings and re-validates the move
  against the caller's position. Do not "simplify" the pin away: same
  name + same version from two sources is a cargo PackageId collision.
- **`crates/engine-adapter-stockfish` is excluded, not feature-gated**,
  because cargo loads optional path-dep manifests unconditionally — a missing
  sibling would break even the default `cargo check` (measured). The default
  workspace must always build with zero sibling checkouts.
- **Sibling layout** for the stockfish arm (symlinks are fine — see
  README § Building): `stockfish-rs`, `shakmaty`, `ndarray`, `lance-graph`
  side-by-side with this repo. Toolchain 1.95 (the ndarray manifest gate).
- **`evaluate()` is side-to-move POV** (internal units). Mover-POV score of
  a move `m` is `-evaluate(net, pos.play(m))`. This sign convention is
  proven by the net-gated `l1_static_takes_the_hanging_queen` test.
- Everything marked `TODO(probe-first)` is unverified against the live
  lichess API. The next deliverable for any such site is the probe (a live
  run with a real token), not more synthesis on top of it.
