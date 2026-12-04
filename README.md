# Dots

A small collaborative pixel canvas at https://dots.spatie.be, built with Laravel for Rust 0.1.6 and raw Axum WebSockets. Initialized with the official Laravel CLI (`laravel new dots --rust`). No database, Redis, managed Reverb, or frontend build is needed.

## Run locally

Install Rust 1.99+ and the [Laravel CLI](https://laravel.com/rust/docs/installation), then:

```sh
cp .env.example .env
laravel key:generate
cargo run -- serve
```

Open the address printed by the server. Local snapshots live in `storage/app/private/canvas-v3.bin`.

```sh
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features --locked -- -D warnings
```

## How it works

- One process owns a 1,000 × 1,000 RGB array, using 3 MB for pixel data regardless of how many different colors are used. The UI has 16 preset colors and a native picker for all 16,777,216 RGB colors. On the first boot without a v3 snapshot, the v2 palette snapshot is converted to RGB with its change counter preserved. If only the original 500 × 500 v1 drawing exists, it is centered on the larger board. Both older snapshots are left untouched.
- `/ws/rgb` sends a binary snapshot on connect, then broadcasts changes every 50 ms. Repeated changes to one pixel in a batch collapse to the last color. The separate RGB endpoint prevents older open tabs from sending palette bytes as RGB; those tabs need a reload after deployment.
- Freehand drawing and straight lines have no pixel cooldown. The browser interpolates continuous strokes and sends compact batches of up to 1,024 pixels, with immediate local feedback.
- Names and cursor positions are shared over the same WebSocket, updated at most 20 times per second. The online count measures connected tabs, not unique people. Names are unverified, limited to 24 characters, and remembered in the browser.
- Live stats show the connected player count and total pixel color changes. Erasing counts as a change; repainting the same color does not. The change counter starts at zero when introduced and is saved atomically with the pixels in the v3 snapshot's eight-byte header.
- The client reconnects with backoff and resynchronizes from a full snapshot. Slow receivers also get a fresh snapshot. Unsynced optimistic strokes can be lost on disconnection.
- A five-second server Ping keeps Cloud's proxy from closing idle connections. The browser responds with Pong automatically.
- Dirty canvases are snapshotted every five seconds and on graceful shutdown. Boot loads the snapshot and refuses corrupt data or storage errors instead of silently starting over.
- `/history` displays PNG captures, newest first, with 100 captures per page. New captures use RGB PNGs to preserve custom colors; existing images are unchanged. Captures run every 10 minutes on 4 December 2026, switching to every 30 minutes at midnight on 5 December in Europe/Brussels. A server tick checks every minute and saves at most one capture per clock-aligned interval. Intervals with no pixel color changes since the last saved capture are skipped; presence updates and repainting the same color do not count. The index saves the captured change counter together with the timestamps, so unchanged canvases are also skipped after restarts. Existing array-only indexes still load and get one baseline capture in the first eligible interval to establish the counter. Images and their index are kept in `history/` on the existing default storage disk; captures older than six calendar months are hidden and deleted by the tick, even when no new image is needed. Missed intervals are not backfilled. The homepage countdown uses the server clock and advances after a successful capture or an unchanged interval check; failed writes are retried. No separate scheduler, database, or browser process is needed.
- The page is plain HTML/CSS/JavaScript compiled into the Rust binary. It has a flat 8-bit style, a minimap, pencil/line/pan tools, Space-drag panning, and scroll/pinch zoom. Drawing works at every zoom, including the full-canvas overview. Arrow keys move a keyboard target; Enter paints it.

### Binary protocol

All indices are row-major (`y * 1000 + x`), unsigned, little-endian. Colors are three bytes in red, green, blue order; JSON colors are integers `0x000000` through `0xffffff`.

| Direction | Bytes |
| --- | --- |
| Client → server (binary) | Repeated three-byte pixel indices and three-byte RGB colors, 6–6,144 bytes |
| Client → server (text) | JSON `{name, x, y, color}`; null coordinates hide a cursor |
| Snapshot | `0`, then 3,000,000 RGB bytes |
| Batch | `1`, then repeated three-byte indices and three-byte RGB colors |
| Placement acknowledgement | `2` |
| Presence and stats | `3`, then UTF-8 JSON `{visitors: [{id, name, x, y, color}], changed}` |
| Connection identity | `4`, then a four-byte connection ID |

## Laravel Cloud

The production environment uses one `flex-512mb` app instance in Frankfurt. Autoscaling and hibernation are disabled, with `HTTP_AUTOSCALING_DISABLED=true`. Do not increase replicas: clients on separate processes would see different canvases. No scheduler or queue worker is needed; Laravel process ticks do the batching and snapshots.

Build: `cargo build --release`. Start: `/var/www/bin/dots`. No migrations or deploy commands.

The private EU bucket `dots-canvas` is attached as the default `canvas` disk. Cloud supplies its credentials. Keep `SESSION_DRIVER=cookie`, `CACHE_STORE=memory`, and `QUEUE_CONNECTION=sync`.

DNS at DigitalOcean is an A record for `dots.spatie.be` pointing to Cloud's assigned `103.133.1.1`.

### POC limits

Snapshots are not a write-ahead log. A crash can lose changes since the last successful snapshot, normally up to five seconds. Rolling deployment overlap can also lose the last unsnapshotted edits; avoid drawing during deploys. Presence resets with the process. Drawing is deliberately unrestricted, with no accounts or moderation. This is intended for a small experiment, not hostile traffic or r/place-scale concurrency.

Cloud's HTTP upgrade and binary frames were tested on the deployed app. A connection without traffic closed after roughly 20 seconds. Two app connections stayed open for 310 seconds with 63 native server Pings each and no application traffic. Browser clients synchronized pixels in both directions, and a fresh browser load after a successful redeploy restored saved pixels from object storage. No managed broadcasting service is used.
