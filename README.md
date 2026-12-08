# Dots

A small collaborative pixel canvas at https://dots.spatie.be, built with Laravel for Rust 0.1.6 and raw Axum WebSockets. Initialized with the official Laravel CLI (`laravel new dots --rust`). No database, Redis, managed Reverb, or frontend build is needed.

## Run locally

Install Rust 1.99+, FFmpeg, and the [Laravel CLI](https://laravel.com/rust/docs/installation), then:

```sh
cp .env.example .env
laravel key:generate
cargo run -- serve
```

Open the address printed by the server. Local snapshots live in `storage/app/private/canvas-v3.bin`.

```sh
cargo test
node --test tests/*.test.mjs
cargo fmt --check
cargo clippy --all-targets --all-features --locked -- -D warnings
```

The JavaScript tests need Node.js 18+ and no npm packages.

### Measure performance

```sh
cargo build --release --examples
cargo run --release --example encoders
ulimit -n 65536
target/release/examples/load --scenario heavy --connections 1000 --server target/release/dots
tests/load/run.sh light 10000
```

`encoders` prints the size and speed of every batch format on the pixel batches in `tests/fixtures/batches`. `load` starts the server, opens the sockets, and prints traffic per message type, paint-to-echo latency, and the server's CPU and memory as JSON. `tests/load/run.sh` does the same against a Docker container limited to one CPU and 512 MB.

## How it works

- One process owns a 1,000 × 1,000 RGB array, using 3 MB for pixel data regardless of how many different colors are used. The UI has 16 preset colors and a native picker for all 16,777,216 RGB colors. Without a snapshot, the board starts white.
- `/ws/v4` sends the roster and a zlib-compressed snapshot on connect, then one message per broadcast with everything that changed: who joined, left or renamed, which cursors moved, and the changed pixels as runs of neighboring pixels per color. The server builds each broadcast once and sends the same bytes to every connection. Repeated changes to one pixel in a broadcast collapse to the last color. The compressed snapshot is cached until a pixel changes, so a wave of new or lagging connections shares one compression, which runs off the async workers. Each format change gets a new endpoint so older open tabs never misread messages. Tabs loaded before `/ws/v4` temporarily keep working on `/ws/rgb-runs`.
- The server is built to hold 10,000 connections on one CPU core with 512 MB of memory. No message is longer than 4 KiB, because a WebSocket's write buffer keeps the size of the largest message it ever sent; the snapshot and the roster are therefore sent in parts. Broadcasts go out every 25 ms up to 2,500 connections and less often above that (100 ms at 10,000), so the server writes at most about 100,000 messages a second. At most 256 cursor moves go into one broadcast; in a crowd the others wait their turn. The framework accepts 8,192 connections by default, so set `SERVER_MAX_CONNECTIONS` to go higher.
- Freehand drawing and straight lines have no pixel cooldown. The browser interpolates continuous strokes and sends batches of up to 1,024 pixels once per broadcast interval, with immediate local feedback.
- Names and cursor positions are shared over the same WebSocket, updated at most 20 times per second. The online count measures connected tabs, not unique people. Names are unverified, limited to 24 characters, and remembered in the browser.
- Live stats show the connected player count and total pixel color changes. Erasing counts as a change; repainting the same color does not. The change counter starts at zero when introduced and is saved atomically with the pixels in the v3 snapshot's eight-byte header.
- The client reconnects with backoff and resynchronizes from a full snapshot. Slow receivers also get a fresh snapshot. Unsynced optimistic strokes can be lost on disconnection.
- A five-second server Ping keeps Cloud's proxy from closing idle connections. The browser responds with Pong automatically.
- Dirty canvases are snapshotted every five seconds and on graceful shutdown. Boot loads the snapshot and refuses corrupt data or storage errors instead of silently starting over.
- `/history` displays PNG captures, newest first, loading 100 at a time as you scroll, with a Load older captures button for keyboard access and retries. Timestamp cursors keep older batches stable when captures are added or removed. Off-screen thumbnails release their image sources and reload on return. New captures use RGB PNGs to preserve custom colors; existing images are unchanged. Captures run every 10 minutes. A server tick checks every minute and saves at most one capture per clock-aligned interval. Intervals with no pixel color changes since the last saved capture are skipped; presence updates and repainting the same color do not count. The index saves the captured change counter together with the timestamps, so unchanged canvases are also skipped after restarts. Images and their index are kept in `history/` on the existing default storage disk; captures older than six calendar months are hidden and deleted by the tick, even when no new image is needed. Missed intervals are not backfilled. The homepage countdown uses the server clock and advances after a successful capture or an unchanged interval check; failed writes are retried. No separate scheduler, database, or browser process is needed.
- The server also records a timelapse as one growing HLS stream. A one-second tick pipes the raw RGB board into an `ffmpeg` process, which encodes H.264 4:2:0 at CRF 20, played back at 30 frames per second, with a keyframe every 10 minutes, so each segment is one keyframe and its changes. 4:2:0 plays in every browser, including Firefox, which can't decode 4:4:4; colors stay accurate on strokes but soften slightly on single pixels. Every clock-aligned 10 minutes, the finished fragmented MP4 segment is uploaded to `timelapse/YYYY-MM-DD/HH-MM-SS.mp4` on the default disk, and `timelapse/index-v2.json` records its start time, frame count, and byte ranges; a failed upload is retried with the next segment. Shutdown saves the partial segment. Each index write merges the stored index first, so the segment a server saves while a deploy replaces it stays listed. Every 10 minutes, a tick re-encodes and indexes segment files at least 20 minutes old that the index doesn't list: 4:4:4 segments from `index-v1.json`, and segments whose index entry was lost. Segment URLs include `v2`, so caches never mix the two encodings. `/history/timelapse.m3u8?from=<unix time>` returns a closed VOD playlist of up to two days of segments starting at that moment, so players can seek; each request includes newly saved segments, so the newest 10 minutes are not playable yet. `/timelapse` plays the whole recording as one stream. Its timeline spans every recorded day, from `spans` in `/history/timelapse`, with the 10 minutes being recorded sketched in; it zooms from an hour to everything, and hovering or dragging previews the nearest 10-minute capture before the video seeks. The page plays a window of up to two days around the current moment and loads another one when you move outside it, keeps the moment in `?at=` so links open there, and has skip, speed, frame-step, and board zoom controls with keyboard shortcuts. On `/history`, captures from the first recorded second onwards link to the player at that moment. Chrome and Safari play HLS natively; other browsers load hls.js 1.7.4 from jsDelivr with subresource integrity. Videos have no retention limit. Simulations from a real day of captures estimate 100 to 200 MB per day. FFmpeg uses about 200 MB of memory beside the app. When FFmpeg can't start, recording pauses until the next 10-minute mark. The 10-minute PNG captures continue independently.
- The page is plain HTML/CSS/JavaScript, with no frontend build. The HTML is compiled into the Rust binary; the brush simulation is served from `public/brush-motion.mjs`. Tools sit beside the board on desktop and in a tabbed bottom tray on small screens, never over the artwork. Fit board shows the entire canvas. Pencil/line/pan, Space-drag panning, scroll/pinch zoom, and 1–20 px strokes work at every zoom. Arrow keys move a keyboard target; Enter paints or launches the selected brush.
- Ball is a client-side physics brush: drag to aim and release to launch. Balls lose energy on bounces and stop at rest or after eight seconds. Each tab holds at most twelve balls and stores no trail history. Stop motion or Escape ends local effects without erasing pixels. Hidden tabs, disconnects, and network backpressure cancel motion; physics contributes at most 8,192 queued pixels at a time.
- Rainbow changes color along your stroke. Mirror reflects each painted pixel left to right; Radial repeats it with eight-way symmetry around the board center. Mirror and Radial use the selected color. These brushes add pixels rather than transforming existing artwork, work with the keyboard and 1–20 px widths, and queue at most 8,192 pixels. All brushes use the existing RGB pixel protocol, so other clients need no new message types.
- Smudge drags existing colors along your stroke. It picks up the colors under a round footprint the size of the stroke width (up to 40 px for Smudge only; switching to another tool clamps it back to 20 px), then repaints each pixel with the color it carries with 60% probability, falling off toward the rim, so edges stay soft and dithered. It replaces pixels without blending RGB values and has no strength control. Smudge needs a pointer drag; Enter does nothing with it.

Cloud serves public modules with a one-year immutable cache. After changing a module in `public/`, update its import's `v` query in `resources/views/canvas.html` to the first 12 characters of the file's SHA-256 hash so returning visitors load the matching code.

### Binary protocol

All indices are row-major (`y * 1000 + x`). Colors are three bytes in red, green, blue order. A varint is an unsigned LEB128 number. A position is three little-endian bytes holding `x | y << 10`; `0xfffff` means the cursor is off the board. `src/services/wire.rs` and `public/canvas-wire.mjs` implement the format, and `tests/fixtures/wire.json` holds example messages that both are tested against.

| Server → client | Bytes |
| --- | --- |
| Hello | `0`, then varints: your connection ID, the change counter, and the broadcast interval in milliseconds. Starts every sync, also after a tab fell behind |
| Roster part | `3`, then roster entries for everyone online |
| Snapshot part | `1`, then the next part of the snapshot: 3,000,000 RGB bytes compressed with zlib |
| Snapshot end | `2`, then the last part |
| Broadcast | `4`, a flags byte, then the body. Flag 1: the body is compressed with raw deflate. Flag 2: the body starts with a varint, the new broadcast interval. Then a varint of pixels changed since the last broadcast, a varint byte length followed by that many bytes of roster entries, a varint count followed by cursor moves (varint ID distance from the previous one, then a position), and a pixel section |
| Acknowledgement | `5`, then a varint: how many uploads were accepted since the last one |

| Client → server | Bytes |
| --- | --- |
| Pixels | `0`, then a pixel section of 1 to 1,024 pixels |
| Cursor | `1`, then a position |
| Name and color | `2`, three color bytes, then the name as UTF-8 |

A roster entry is a varint ID distance from the previous entry and a flags byte. Flag 8 means the visitor left. Otherwise a name follows with flag 1 (a length byte, then UTF-8), a color with flag 2, and a position with flag 4; without them the visitor is called `Player {id}`, uses `#e50000`, and has no cursor on the board.

A pixel section is a varint color count, then for each color: its three bytes, a varint run count, and its runs. A run is a varint distance from the start of the previous run and a varint length minus one. A color's first run is measured from the first run of the color before it. Colors are ordered by their first pixel.

## Laravel Cloud

The production environment uses one `flex-512mb` app instance in Frankfurt. Autoscaling and hibernation are disabled, with `HTTP_AUTOSCALING_DISABLED=true`. Do not increase replicas: clients on separate processes would see different canvases. No scheduler or queue worker is needed; Laravel process ticks do the batching and snapshots.

Build: `cargo build --release`. Start: `/var/www/bin/dots`. No migrations or deploy commands. The FFmpeg build add-on must be enabled in the environment's General settings for the timelapse.

The private EU bucket `dots-canvas` is attached as the default `canvas` disk. Cloud supplies its credentials. Keep `SESSION_DRIVER=cookie`, `CACHE_STORE=memory`, and `QUEUE_CONNECTION=sync`.

DNS at DigitalOcean is an A record for `dots.spatie.be` pointing to Cloud's assigned `103.133.1.1`.

### Private moderation

Run `/var/www/bin/dots canvas:moderate <action>` through a private Cloud command. There is no public moderation endpoint and no WebSocket protocol change. The server reads controls from `moderation/settings.json` on the private default disk every five seconds.

- `status` shows controls; `pause` and `resume` stop and restore drawing.
- `clear` replaces the live board with white, broadcasts a fresh snapshot, and persists it. A saved receipt prevents replaying the clear after a restart.
- `ban <ip>` and `unban <ip>` manage server-resolved IP bans. Bans reject new connections and disconnect existing ones within five seconds. Cloud's trusted proxy handling supplies the IP; never use a player name as proof of identity.
- `activity` prints the last persisted 128 pixel batches, including exact pixel bytes, connection ID, server-resolved IP, time, unverified name, and whether the batch was accepted. The server saves this bounded private buffer every five seconds when dirty. Connections are also logged privately; individual batches are logged only at debug level. This records new activity, not historical attribution; heavy traffic can evict evidence quickly.
- `evidence` lists private per-IP drawing layers; `evidence <ip>` exports that sender's PNG as JSON `png_hex`. Untouched pixels are transparent, so the image shows only that IP's accepted submissions. Layers accumulate the last submitted color per pixel during the current server process, even after another player overwrites the board or evicts the recent batch log. Names remain unverified and people sharing an IP share a layer. Clearing the live board does not destroy evidence. After a restart, stored images remain available until replaced, but new live layers start empty.
- Evidence has hard limits: eight most-recently-active in-memory layers use at most 32 MB of raw pixels. The tick copies and encodes one 4 MB layer at a time outside the drawing lock. Only sixteen saved IP images are retained. The 128-batch log stores at most 786,432 raw pixel bytes, rather than a JSON value for every byte. Very busy traffic from more than eight IPs can evict a layer before it is saved; this is bounded evidence collection, not a complete audit log.
- `delete-captures <from> <to>` selects existing captures between inclusive UTC Unix timestamps. The server deletes those PNGs and updates the archive index, leaving other captures unchanged. Purge their `/history/images/` edge cache entries after removal. Already downloaded browser copies cannot be recalled. Timelapse segments are separate: add a `[from, to]` pair to the list in `timelapse/cuts.json` in the bucket, creating `[[from, to]]` if it doesn't exist; the server drops overlapping segments within 10 minutes. Purge their `/history/timelapse/v2/segments/` edge cache entries after removal.

Run control commands sequentially. These storage-backed controls share the canvas's single-process constraint. Do not publish the activity file or IP addresses.

### Automatic content check

With `OPENAI_API_KEY` set, the server sends the board to OpenAI's free `omni-moderation-latest` model once a minute, only when pixels changed since the last check. A board counts as flagged when the model flags `sexual` or `violence/graphic` content. Without the key, nothing is checked.

By default this is a dry run. Each changed board that gets flagged logs a `Flagged canvas content` warning to Flare, and the first clean check after it logs `Flagged canvas content stretch ended` with the stretch's `from` and `to` times. Both include a `review` link to `/timelapse?at=<unix seconds>`, which plays the timelapse from that moment. Footage shows up there once its 10-minute segment is saved.

Set `CONTENT_CHECK_CUT=true` to also cut flagged stretches, from the last clean check until the next clean check: overlapping timelapse segments are deleted, cuts are listed in `timelapse/cuts.json` so later saves, merges, and re-encodes drop them too, and PNG captures in that stretch are removed. The live board is left alone. Edge caches may still serve removed files until they are purged.

### POC limits

Snapshots are not a write-ahead log. A crash can lose changes since the last successful snapshot, normally up to five seconds. Rolling deployment overlap can also lose the last unsnapshotted edits; avoid drawing during deploys. Presence resets with the process. There are no accounts or rate limits, and automatic content detection covers only the archive. IP bans can affect people sharing an address and do not prevent reconnecting from another IP. This is intended for a small experiment, not r/place-scale concurrency.

Cloud's HTTP upgrade and binary frames were tested on the deployed app. A connection without traffic closed after roughly 20 seconds. Two app connections stayed open for 310 seconds with 63 native server Pings each and no application traffic. Browser clients synchronized pixels in both directions, and a fresh browser load after a successful redeploy restored saved pixels from object storage. No managed broadcasting service is used.
