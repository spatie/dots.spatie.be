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
- Freehand drawing and straight lines have no pixel cooldown. The browser interpolates continuous strokes and sends compact batches of up to 1,024 pixels, with immediate local feedback.
- Names and cursor positions are shared over the same WebSocket, updated at most 20 times per second. The online count measures connected tabs, not unique people. Names are unverified, limited to 24 characters, and remembered in the browser.
- Live stats show the connected player count and the number of non-white pixels. Clearing a pixel with white decreases the painted count.
- The client reconnects with backoff and resynchronizes from a full snapshot. Slow receivers also get a fresh snapshot. Unsynced optimistic strokes can be lost on disconnection.
- A five-second server Ping keeps Cloud's proxy from closing idle connections. The browser responds with Pong automatically.
- Dirty canvases are snapshotted every five seconds and on graceful shutdown. Boot loads the snapshot and refuses corrupt data or storage errors instead of silently starting over.
- The page is plain HTML/CSS/JavaScript compiled into the Rust binary. It has a flat 8-bit style, a minimap, pencil/line/pan tools, and scroll/pinch zoom. Drawing works at every zoom, including the full-canvas overview. Arrow keys move a keyboard target; Enter paints it. Coordinates offer another keyboard-accessible placement path without changing the zoom.

### Binary protocol

All indices are row-major (`y * 500 + x`), unsigned, little-endian.

| Direction | Bytes |
| --- | --- |
| Client → server (binary) | Repeated three-byte pixel indices and one-byte palette indices, 4–4,096 bytes |
| Client → server (text) | JSON `{name, x, y, color}`; null coordinates hide a cursor |
| Snapshot | `0`, then 250,000 palette bytes |
| Batch | `1`, then repeated three-byte indices and one-byte colors |
| Placement acknowledgement | `2` |
| Presence and stats | `3`, then UTF-8 JSON `{visitors: [{id, name, x, y, color}], painted}` |
| Connection identity | `4`, then a four-byte connection ID |

## Laravel Cloud

The production environment uses one `flex-512mb` app instance in Frankfurt. Autoscaling and hibernation are disabled, with `HTTP_AUTOSCALING_DISABLED=true`. Do not increase replicas: clients on separate processes would see different canvases. No scheduler or queue worker is needed; Laravel process ticks do the batching and snapshots.

Build: `cargo build --release`. Start: `/var/www/bin/dots`. No migrations or deploy commands.

The private EU bucket `dots-canvas` is attached as the default `canvas` disk. Cloud supplies its credentials. Keep `SESSION_DRIVER=cookie`, `CACHE_STORE=memory`, and `QUEUE_CONNECTION=sync`.

DNS at DigitalOcean is an A record for `dots.spatie.be` pointing to Cloud's assigned `103.133.1.1`.

### POC limits

Snapshots are not a write-ahead log. A crash can lose changes since the last successful snapshot, normally up to five seconds. Rolling deployment overlap can also lose the last unsnapshotted edits; avoid drawing during deploys. Presence resets with the process. Drawing is deliberately unrestricted, with no accounts or moderation. This is intended for a small experiment, not hostile traffic or r/place-scale concurrency.

Cloud's HTTP upgrade and binary frames were tested on the deployed app. A connection without traffic closed after roughly 20 seconds. Two app connections stayed open for 310 seconds with 63 native server Pings each and no application traffic. Browser clients synchronized pixels in both directions, and a fresh browser load after a successful redeploy restored saved pixels from object storage. No managed broadcasting service is used.
