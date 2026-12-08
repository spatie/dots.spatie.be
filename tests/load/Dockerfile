# Builds the server and the load tool for `tests/load/run.sh`. Not used for deploys.
FROM rust:1.99-bookworm AS build
WORKDIR /app
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --locked --bin dots --example load \
    && cp target/release/dots target/release/examples/load /usr/local/bin/

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=build /usr/local/bin/dots /usr/local/bin/load /usr/local/bin/
COPY resources resources
COPY public public
