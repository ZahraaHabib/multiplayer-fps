# --- Build stage: compile the Rust workspace in release mode ---
FROM rust:1.83-slim AS builder

WORKDIR /app

# Cargo insists every workspace member's manifest exists before it will build
# anything, so all four are copied even though only three binaries are built —
# the graphical client needs system GL libraries this image has no use for.
COPY Cargo.toml Cargo.lock ./
COPY shared ./shared
COPY server ./server
COPY client ./client
COPY tools ./tools

RUN cargo build --release --bin server --bin testclient --bin editor

# --- Runtime stage: a slim image with just the binaries ---
FROM debian:bookworm-slim

# The Rust binaries are dynamically linked against glibc, already present in
# the bookworm base that matches the rust:slim builder.
COPY --from=builder /app/target/release/server /usr/local/bin/server
COPY --from=builder /app/target/release/testclient /usr/local/bin/testclient
COPY --from=builder /app/target/release/editor /usr/local/bin/editor

# Listen on all interfaces so clients on other machines can connect.
ENV BIND_ADDR=0.0.0.0:34254
EXPOSE 34254/udp

ENTRYPOINT ["server"]
