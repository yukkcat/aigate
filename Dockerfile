# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS builder

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# Pre-cache dependencies with a stub target before copying full source
RUN mkdir -p src && \
    echo "pub fn _stub() {}" > src/lib.rs && \
    echo "fn main() {}" > src/main.rs && \
    cargo build --release --locked && \
    rm -rf src target/release/.fingerprint/aigate* target/release/deps/aigate* target/release/deps/libaigate* target/release/aigate*

COPY assets ./assets
COPY rules ./rules
COPY examples ./examples
COPY src ./src
RUN find src assets rules examples -exec touch {} + && \
    cargo build --release --locked --bin aigate

FROM debian:bookworm-slim AS runtime

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates tzdata curl && \
    rm -rf /var/lib/apt/lists/*

ENV TZ=Asia/Shanghai \
    RUN_MODE=all \
    HOST=0.0.0.0 \
    PORT=18787 \
    DIRECT_PEER_HOST=0.0.0.0 \
    DIRECT_PEER_PORT=18780 \
    MONITOR_HOST=0.0.0.0 \
    MONITOR_PORT=18788 \
    DATA_DIR=/app/data \
    TASKS_DIR=/app/tasks \
    LOCAL_STORAGE_DIR=/app/storage

WORKDIR /app
RUN mkdir -p /app/data /app/tasks /app/storage

COPY --from=builder /src/target/release/aigate /usr/local/bin/aigate
COPY config.example.toml /app/config.example.toml
COPY rules /app/rules
COPY examples /app/examples

EXPOSE 18787 18780 18788

HEALTHCHECK --interval=15s --timeout=3s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:${PORT}/healthz || curl -fsS http://127.0.0.1:${MONITOR_PORT}/ops/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/aigate"]
