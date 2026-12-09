# syntax=docker/dockerfile:1

FROM lukemathwalker/cargo-chef:latest-rust-1-bookworm AS chef
WORKDIR /app

# Install sccache untuk mempercepat kompilasi ulang
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config ca-certificates && rm -rf /var/lib/apt/lists/*
RUN cargo install sccache --locked
ENV RUSTC_WRAPPER=sccache
ENV SCCACHE_DIR=/sccache

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
ARG BIN_NAME=mintol-api
COPY --from=planner /app/recipe.json recipe.json
RUN --mount=type=cache,target=/sccache \
    cargo chef cook --release --recipe-path recipe.json

COPY . .
RUN --mount=type=cache,target=/sccache \
    cargo build --release --bin "${BIN_NAME}"

FROM debian:bookworm-slim AS runtime
ARG BIN_NAME=mintol-api
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
RUN useradd --create-home --shell /bin/bash mintol
WORKDIR /app
COPY --from=builder "/app/target/release/${BIN_NAME}" /usr/local/bin/mintol-bin
USER mintol
EXPOSE 3000
ENTRYPOINT ["/usr/local/bin/mintol-bin"]
