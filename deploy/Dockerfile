# lichess-bot-stockfish — the Railway image for the lichess BOT with the
# NNUE-backed L1Static engine. A long-running worker: it holds the lichess
# event stream open and serves no HTTP port.
#
# The engine crate (crates/engine-adapter-stockfish) path-deps the AdaWorldAPI
# siblings as ../../../{stockfish-rs,shakmaty,ndarray}, and stockfish-rs's own
# manifest names ../lance-graph, so all four are cloned NEXT TO this repo. The
# builder already carries the account's GitHub credential for the clones; no
# token is passed into this build.
#
# The net (nn-36f9fbc7c134.nnue, a public Stockfish network) comes from
# ENGINE_NET_URL at build time and is checked against its sha256. A failed fetch
# fails the build: unlike stockfish-web, the bot has no eval-disabled mode.
#
# Runtime env:
#   LICHESS_BOT_TOKEN  `bot:play` token of an upgraded BOT account (secret)
#   STOCKFISH_NET_2    set below to the bundled net
#
# Local build (from the lichess-rs repo root):
#   docker build -f deploy/Dockerfile \
#     --build-arg ENGINE_NET_URL=https://tests.stockfishchess.org/api/nn/nn-36f9fbc7c134.nnue \
#     -t lichess-bot .

FROM rust:1.100-bookworm AS builder

RUN apt-get update && apt-get install -y --no-install-recommends git curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . /src/lichess-rs

ARG STOCKFISH_RS_REF="main"
ARG SHAKMATY_REF="main"
ARG NDARRAY_REF="master"
ARG LANCE_GRAPH_REF="main"
RUN set -eu; \
    clone() { \
      name="$1"; ref="$2"; \
      if [ -f "/src/$name/Cargo.toml" ]; then echo "using pre-supplied /src/$name"; return; fi; \
      git clone --depth 1 ${ref:+--branch "$ref"} \
        "https://github.com/AdaWorldAPI/$name.git" "/src/$name"; \
      echo "cloned $name @ ${ref:-default branch}"; \
    }; \
    clone stockfish-rs "$STOCKFISH_RS_REF"; \
    clone shakmaty "$SHAKMATY_REF"; \
    clone ndarray "$NDARRAY_REF"; \
    clone lance-graph "$LANCE_GRAPH_REF"

ARG ENGINE_NET_URL="https://tests.stockfishchess.org/api/nn/nn-36f9fbc7c134.nnue"
ARG NET_SHA256="36f9fbc7c134e5ab557ab187d80c688d64079380a2994bc875cd9733206df261"
RUN set -eu; \
    curl -fSL "$ENGINE_NET_URL" -o /net.nnue; \
    echo "$NET_SHA256  /net.nnue" | sha256sum -c -

WORKDIR /src/lichess-rs/crates/engine-adapter-stockfish
ENV CARGO_PROFILE_RELEASE_STRIP=true
RUN cargo build --release --bin lichess-bot-stockfish \
    && cp target/release/lichess-bot-stockfish /usr/local/bin/lichess-bot-stockfish

FROM debian:bookworm-slim AS runtime

# ca-certificates: reqwest uses rustls; the roots are for lichess.org TLS.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=builder /usr/local/bin/lichess-bot-stockfish /app/lichess-bot-stockfish
COPY --from=builder /net.nnue /app/net.nnue

RUN useradd --system --uid 10001 --no-create-home appuser
USER appuser

ENV STOCKFISH_NET_2=/app/net.nnue
CMD ["/app/lichess-bot-stockfish"]
