# Dots

A small collaborative pixel canvas at https://dots.spatie.be, built with Laravel for Rust 0.1.6 and raw Axum WebSockets. Initialized with the official Laravel CLI (`laravel new dots --rust`). No database, Redis, managed Reverb, or frontend build is needed.

## Run locally

Install Rust 1.99+ and the [Laravel CLI](https://laravel.com/rust/docs/installation), then:

```sh
cp .env.example .env
laravel key:generate
cargo run -- serve
```

Open the address printed by the server. Local snapshots live in `storage/app/private/canvas-v1.bin`.

```sh
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features --locked -- -D warnings
```

## How it works

- One process owns a 500 × 500 byte array. The palette has 16 colors.
- `/ws` sends a binary snapshot on connect, then broadcasts changes every 50 ms. Repeated changes to one pixel in a batch collapse to the last color.
- Placement is limited to once every three seconds per encrypted cookie session, including across tabs and reconnects. Clearing cookies creates a new session; this is a POC, not bot protection.
- The client draws accepted changes, reconnects with backoff, and resynchronizes from a full snapshot. Slow receivers also get a fresh snapshot.
- A five-second server Ping keeps Cloud's proxy from closing idle connections. The browser responds with Pong automatically.
- Dirty canvases are snapshotted every five seconds and on graceful shutdown. Boot loads the snapshot and refuses corrupt data or storage errors instead of silently starting over.
- The page is plain HTML/CSS/JavaScript compiled into the Rust binary. Drag to pan, scroll/pinch to zoom, or place by coordinates using the keyboard.

### Binary protocol

All indices are row-major (`y * 500 + x`), unsigned, little-endian.

| Direction | Bytes |
| --- | --- |
| Client → server | Three-byte pixel index, one-byte palette index |
| Snapshot | `0`, then 250,000 palette bytes |
| Batch | `1`, then repeated three-byte indices and one-byte colors |
| Cooldown / placement acknowledgement | `2`, then two-byte remaining milliseconds |

## Laravel Cloud

The production environment uses one `flex-512mb` app instance in Frankfurt. Autoscaling and hibernation are disabled, with `HTTP_AUTOSCALING_DISABLED=true`. Do not increase replicas: clients on separate processes would see different canvases. No scheduler or queue worker is needed; Laravel process ticks do the batching and snapshots.

Build: `cargo build --release`. Start: `/var/www/bin/dots`. No migrations or deploy commands.

The private EU bucket `dots-canvas` is attached as the default `canvas` disk. Cloud supplies its credentials. Keep `SESSION_DRIVER=cookie`, `CACHE_STORE=memory`, and `QUEUE_CONNECTION=sync`.

DNS at DigitalOcean is an A record for `dots.spatie.be` pointing to Cloud's assigned `103.133.1.1`.

### POC limits

Snapshots are not a write-ahead log. A crash can lose changes since the last successful snapshot, normally up to five seconds. Rolling deployment overlap can also lose the last unsnapshotted edits; avoid drawing during deploys. Session cooldowns restart with the process. This is intended for a small experiment, not hostile traffic or r/place-scale concurrency.

Cloud's HTTP upgrade and binary frames were tested on the deployed app. A connection without traffic closed after roughly 20 seconds. Two app connections stayed open for 130 seconds with 28 native server Pings and no application traffic. Browser clients synchronized pixels in both directions, and a fresh browser load after a successful redeploy restored the saved red, blue, and green pixels from object storage. No managed broadcasting service is used.
