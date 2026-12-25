# Maze Wars — Multiplayer FPS

A lightweight Rust multiplayer FPS built from scratch with a client–server
architecture over UDP. The game includes a raycast renderer, minimap, multiple
levels, bots, procedural maze generation, and a simple level editor.

## Quick start

### Option 1: Docker

```bash
docker compose up --build
```

This starts the server on UDP port 34254.

To test the connection from another terminal:

```bash
docker compose run --rm testclient
```

### Option 2: Run locally with Rust

Start the server:

```bash
cargo run --release --bin server
```

You can also choose a specific map mode when starting the server:

- Built-in level 1:

```bash
cargo run --release --bin server -- --level 1
```

- Built-in level 2:

```bash
cargo run --release --bin server -- --level 2
```

- Built-in level 3:

```bash
cargo run --release --bin server -- --level 3
```

- Custom map file:

```bash
cargo run --release --bin server -- --map levels/arena.txt
```

- Generated map:

```bash
cargo run --release --bin server -- --gen hard --seed 42
```

Start the client:

```bash
cargo run --release --bin client
```

You will be asked for:
- the server IP/port
- a username

You can also skip the prompts:

```bash
cargo run --release --bin client 127.0.0.1:34254 alice
```

Run the test suite:

```bash
cargo test
```

## How to play

Controls:
- Move: W/A/S/D (or arrow keys for forward/back)
- Turn: mouse, left/right arrows, or Q/E
- Shoot: left mouse or Space
- Scoreboard: Tab
- Minimap size: M
- Pause: Esc

The client shows:
- a 3D raycast view
- a minimap with the full maze
- an FPS counter
- health, score, and kill feed

## Project structure

- shared/: shared rules, maze format, protocol, mechanics
- server/: authoritative game server and bot logic
- client/: graphical client and UI
- tools/editor/: simple text-based level editor
- levels/: example map files

## Extra features

- 3 built-in levels with increasing difficulty
- procedural maze generation
- AI bots so the game can be played solo
- level editing and validation

## Notes

- The server is authoritative and runs at a fixed 60 Hz tick rate.
- The game uses UDP, so the protocol handles reconnects, dropped packets, and out-of-order input safely.
- Default server port: 34254
