# Build stage (pure-Rust crypto & rustls — no pkg-config or libssl-dev needed!)
FROM rust:1.100-slim AS builder
WORKDIR /app

# Cache Cargo workspace dependency compilation separately from application source edits
COPY Cargo.toml Cargo.lock ./
COPY src/macros ./src/macros
RUN mkdir -p src tests/benches \
    && echo "fn main() {}" > src/main.rs \
    && echo "fn main() {}" > tests/benches/perf.rs \
    && cargo build --release \
    && rm -rf src/main.rs tests target/release/enterprise-coin-flip target/release/deps/enterprise_coin_flip*

COPY . .
RUN cargo build --release

# Final stage (hardened non-root runtime, zero libssl3 dependency)
FROM debian:bookworm-slim
# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get upgrade -y \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 appuser \
    && useradd --system --uid 10001 --gid appuser --no-create-home --shell /usr/sbin/nologin appuser
WORKDIR /app
COPY --from=builder --chown=appuser:appuser /app/target/release/enterprise-coin-flip /usr/local/bin/enterprise-coin-flip
USER appuser:appuser
EXPOSE 8080
CMD ["enterprise-coin-flip"]
