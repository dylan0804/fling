FROM lukemathwalker/cargo-chef:0.1.78-rust-1.100.1-trixie AS chef
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json -p fling-server
COPY . .
RUN cargo build --release -p fling-server

FROM debian:13.8-slim AS runtime
COPY --from=builder /app/target/release/fling-server /usr/local/bin/
ENTRYPOINT ["/usr/local/bin/fling-server"]
