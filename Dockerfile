FROM lukemathwalker/cargo-chef:latest-rust-1-bookworm AS chef
WORKDIR /usr/src/app

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /usr/src/app/recipe.json recipe.json
RUN cargo chef cook --release --no-build --recipe-path recipe.json && \
    printf '\n[lints.cargo]\nunused_dependencies = "allow"\n' >> Cargo.toml && \
    cargo build --release --locked

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY migrations ./migrations
COPY fonts ./fonts
COPY .sqlx ./.sqlx

ENV SQLX_OFFLINE=true
RUN cargo build --release --locked

FROM debian:bookworm-slim

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/*

RUN groupadd -r appgroup && useradd -r -g appgroup appuser && \
    mkdir -p /app/uploads && chown -R appuser:appgroup /app

WORKDIR /app

COPY --from=builder --chown=appuser:appgroup /usr/src/app/target/release/home-library-api ./home-library-api
COPY --from=builder --chown=appuser:appgroup /usr/src/app/fonts ./fonts

USER appuser

EXPOSE 3001

CMD ["./home-library-api"]
