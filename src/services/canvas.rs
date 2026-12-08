use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use flate2::{Compression, write::ZlibEncoder};
use laravel::storage;
use serde_json::json;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, broadcast};

use super::wire::{self, Pixel, Position, Profile, RosterEvent, Tick};

pub const SIZE: usize = 1000;
pub const PALETTE: [&str; 16] = [
    "#ffffff", "#e4e4e4", "#888888", "#222222", "#ffa7d1", "#e50000", "#e59500", "#a06a42", "#e5d900", "#94e044",
    "#02be01", "#00d3dd", "#0083c7", "#0000ea", "#cf6ee4", "#820080",
];
const SNAPSHOT: &str = "canvas-v3.bin";
/// The server's tick, and the shortest time between two broadcasts, in milliseconds.
pub const TICK: u32 = 25;
// One CPU core writes about this many frames a second, so larger crowds get fewer broadcasts each.
const FRAMES_PER_SECOND: u32 = 100_000;
// Every cursor goes to every visitor, so a crowd's moves take turns instead of growing each tick without bound.
// On a busy board every sync holds its own roster and snapshot, a few megabytes together.
// A wave of tabs that fell behind therefore syncs a few at a time.
const SYNCS: usize = 24;
const CURSORS_PER_TICK: usize = 256;

pub struct Canvas {
    state: Mutex<State>,
    changes: broadcast::Sender<Bytes>,
    // Tabs loaded before `/ws/v4` still read the `/ws/rgb-runs` messages. Remove once they have reloaded.
    legacy_changes: broadcast::Sender<Bytes>,
    snapshot: Mutex<Option<(u64, Arc<[Bytes]>)>>,
    // Held for a whole broadcast and while a connection subscribes, so a subscriber never receives
    // a tick that is older than the state it started from.
    broadcasting: Mutex<()>,
    syncing: Arc<Semaphore>,
}

struct State {
    pixels: Vec<u8>,
    pending: BTreeMap<usize, [u8; 3]>,
    visitors: BTreeMap<u32, Visitor>,
    next_visitor: u32,
    // Visitors who joined or changed their name or color, who left, and who moved, since the last broadcast.
    dirty: BTreeSet<u32>,
    left: BTreeSet<u32>,
    moved: BTreeSet<u32>,
    cursor_turn: u32,
    changed: u64,
    announced_changed: u64,
    saved_changed: Option<u64>,
    interval: u32,
    broadcast_at: Instant,
}

struct Visitor {
    name: String,
    named: bool,
    position: Position,
    color: u32,
}

/// What a new or lagging connection sends before it follows the broadcasts.
pub struct Sync {
    pub hello: Bytes,
    pub roster: Vec<Bytes>,
    pub snapshot: Arc<[Bytes]>,
    pub changes: broadcast::Receiver<Bytes>,
    // Dropping the sync lets the next connection start.
    _turn: OwnedSemaphorePermit,
}

impl State {
    fn presence(&self) -> Bytes {
        let visitors: Vec<_> = self.visitors.iter().map(|(id, visitor)| {
            json!({"id": id, "name": visitor.name, "x": visitor.position.map(|p| p.0), "y": visitor.position.map(|p| p.1), "color": visitor.color})
        }).collect();
        let mut bytes = vec![3];
        bytes.extend_from_slice(
            json!({"visitors": visitors, "changed": self.changed})
                .to_string()
                .as_bytes(),
        );
        bytes.into()
    }

    fn legacy_cursors(&self, cursors: &[(u32, Position)]) -> Bytes {
        let mut bytes = Vec::with_capacity(9 + cursors.len() * 8);
        bytes.push(5);
        bytes.extend_from_slice(&self.changed.to_le_bytes());
        for &(id, position) in cursors {
            let (x, y) = position.unwrap_or((u16::MAX, u16::MAX));
            bytes.extend_from_slice(&id.to_le_bytes());
            bytes.extend_from_slice(&x.to_le_bytes());
            bytes.extend_from_slice(&y.to_le_bytes());
        }
        bytes.into()
    }

    fn profile(&self, id: u32) -> Option<Profile> {
        let visitor = self.visitors.get(&id)?;
        Some(Profile {
            name: visitor.named.then(|| visitor.name.clone()),
            color: visitor.color,
            position: visitor.position,
        })
    }

    fn roster(&self) -> Vec<RosterEvent> {
        self.visitors.keys().map(|&id| (id, self.profile(id))).collect()
    }

    /// The moved cursors whose turn it is, sorted by id. The others stay queued for a later broadcast.
    fn take_cursors(&mut self) -> Vec<(u32, Position)> {
        let turn = self.cursor_turn;
        let ids: Vec<u32> = self
            .moved
            .range(turn..)
            .chain(self.moved.range(..turn))
            .copied()
            .take(CURSORS_PER_TICK)
            .collect();
        let mut cursors = Vec::with_capacity(ids.len());
        for id in ids {
            self.moved.remove(&id);
            self.cursor_turn = id.wrapping_add(1);
            // A changed visitor's position already travels with the roster.
            if !self.dirty.contains(&id)
                && let Some(visitor) = self.visitors.get(&id)
            {
                cursors.push((id, visitor.position));
            }
        }
        cursors.sort_unstable_by_key(|&(id, _)| id);
        cursors
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PlacementError {
    #[error("Pixel batch, coordinates or color are invalid")]
    Invalid,
}

impl Canvas {
    pub async fn load() -> laravel::Result<Self> {
        let (pixels, changed, saved_changed) = match storage::get(SNAPSHOT).await {
            Ok(bytes) if bytes.len() == 8 + SIZE * SIZE * 3 => {
                let changed = u64::from_le_bytes(bytes[..8].try_into()?);
                (bytes[8..].to_vec(), changed, Some(changed))
            }
            Ok(_) => {
                return Err(laravel::abort_with(
                    500,
                    "Canvas snapshot is corrupt; refusing to overwrite it",
                ));
            }
            Err(error) if error.is::<storage::NotFound>() => (vec![255; SIZE * SIZE * 3], 0, None),
            Err(error) => return Err(error),
        };

        Ok(Self {
            state: Mutex::new(State {
                pixels,
                pending: BTreeMap::new(),
                visitors: BTreeMap::new(),
                next_visitor: 0,
                dirty: BTreeSet::new(),
                left: BTreeSet::new(),
                moved: BTreeSet::new(),
                cursor_turn: 0,
                changed,
                announced_changed: changed,
                saved_changed,
                interval: TICK,
                broadcast_at: Instant::now(),
            }),
            changes: broadcast::channel(256).0,
            legacy_changes: broadcast::channel(64).0,
            snapshot: Mutex::new(None),
            broadcasting: Mutex::new(()),
            syncing: Arc::new(Semaphore::new(SYNCS)),
        })
    }

    // Any snapshot taken after subscribing is safe, because later batches only repeat changes it already holds.
    // Concurrent callers wait for one compression and share it instead of each compressing the board.
    pub async fn subscribe(&self, visitor: u32) -> Sync {
        let turn = self
            .syncing
            .clone()
            .acquire_owned()
            .await
            .expect("The semaphore is never closed");
        let (hello, roster, changed, changes) = {
            let _order = self.broadcasting.lock().await;
            let state = self.state.lock().await;
            (
                wire::hello(visitor, state.announced_changed, state.interval),
                wire::roster_parts(&state.roster()),
                state.changed,
                self.changes.subscribe(),
            )
        };
        Sync {
            hello,
            roster,
            snapshot: self.snapshot_parts(changed).await,
            changes,
            _turn: turn,
        }
    }

    pub async fn subscribe_legacy(&self) -> (Bytes, Bytes, broadcast::Receiver<Bytes>) {
        let (changed, presence, receiver) = {
            let _order = self.broadcasting.lock().await;
            let state = self.state.lock().await;
            (state.changed, state.presence(), self.legacy_changes.subscribe())
        };
        let parts = self.snapshot_parts(changed).await;
        (legacy_snapshot(&parts), presence, receiver)
    }

    async fn snapshot_parts(&self, changed: u64) -> Arc<[Bytes]> {
        let mut cached = self.snapshot.lock().await;
        if let Some((taken_at, parts)) = &*cached
            && *taken_at >= changed
        {
            return parts.clone();
        }
        let (pixels, taken_at) = {
            let state = self.state.lock().await;
            (state.pixels.clone(), state.changed)
        };
        let parts: Arc<[Bytes]> = tokio::task::spawn_blocking(move || wire::snapshot_parts(&compressed(&pixels)))
            .await
            .expect("Compressing a snapshot cannot panic")
            .into();
        *cached = Some((taken_at, parts.clone()));
        parts
    }

    pub async fn pixels(&self) -> Vec<u8> {
        self.state.lock().await.pixels.clone()
    }

    pub async fn visitor_name(&self, id: u32) -> String {
        self.state
            .lock()
            .await
            .visitors
            .get(&id)
            .map(|visitor| visitor.name.clone())
            .unwrap_or_default()
    }

    pub async fn clear(&self) -> laravel::Result<()> {
        {
            let _order = self.broadcasting.lock().await;
            let mut state = self.state.lock().await;
            let changed = state
                .pixels
                .as_chunks::<3>()
                .0
                .iter()
                .filter(|pixel| **pixel != [255, 255, 255])
                .count();
            state.pixels.fill(255);
            state.pending.clear();
            state.changed += changed as u64;
            let parts = wire::snapshot_parts(&compressed(&state.pixels));
            let _ = self.legacy_changes.send(legacy_snapshot(&parts));
            for part in parts {
                let _ = self.changes.send(part);
            }
        }
        self.snapshot().await
    }

    pub async fn pixels_if_changed(&self, changed: Option<u64>) -> Option<(Vec<u8>, u64)> {
        let state = self.state.lock().await;
        if Some(state.changed) == changed {
            return None;
        }
        Some((state.pixels.clone(), state.changed))
    }

    /// Place six-byte entries: a three-byte little-endian index, then RGB.
    pub async fn place(&self, data: &[u8]) -> Result<(), PlacementError> {
        if data.is_empty() || data.len() > wire::UPLOAD_PIXELS * 6 || !data.len().is_multiple_of(6) {
            return Err(PlacementError::Invalid);
        }
        for pixel in data.as_chunks::<6>().0 {
            let index = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]) as usize;
            if index >= SIZE * SIZE {
                return Err(PlacementError::Invalid);
            }
        }

        let mut state = self.state.lock().await;
        for pixel in data.as_chunks::<6>().0 {
            let index = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]) as usize;
            let color = [pixel[3], pixel[4], pixel[5]];
            let offset = index * 3;
            if state.pixels[offset..offset + 3] == color {
                continue;
            }
            state.pixels[offset..offset + 3].copy_from_slice(&color);
            state.pending.insert(index, color);
            state.changed += 1;
        }
        Ok(())
    }

    pub async fn join(&self) -> u32 {
        let mut state = self.state.lock().await;
        state.next_visitor += 1;
        let id = state.next_visitor;
        state.visitors.insert(
            id,
            Visitor {
                name: format!("Player {id}"),
                named: false,
                position: None,
                color: wire::DEFAULT_COLOR,
            },
        );
        state.dirty.insert(id);
        id
    }

    pub async fn leave(&self, id: u32) {
        let mut state = self.state.lock().await;
        state.visitors.remove(&id);
        state.dirty.remove(&id);
        state.moved.remove(&id);
        state.left.insert(id);
    }

    pub async fn update_visitor(&self, id: u32, name: &str, position: Position, color: u32) -> bool {
        if position.is_some_and(|(x, y)| x as usize >= SIZE || y as usize >= SIZE) {
            return false;
        }
        if self.update_profile(id, name, color).await.is_none() {
            return false;
        }
        self.move_cursor(id, position).await;
        true
    }

    /// Store a visitor's name and color, and return the name as stored. `None` means the input is not valid.
    pub async fn update_profile(&self, id: u32, name: &str, color: u32) -> Option<String> {
        if color > 0xffffff {
            return None;
        }
        let mut state = self.state.lock().await;
        let visitor = state.visitors.get_mut(&id)?;
        let name: String = name.trim().chars().filter(|c| !c.is_control()).take(24).collect();
        let default = format!("Player {id}");
        let named = !name.is_empty() && name != default;
        let name = if named { name } else { default };
        if name != visitor.name || color != visitor.color {
            visitor.name.clone_from(&name);
            visitor.named = named;
            visitor.color = color;
            state.dirty.insert(id);
        }
        Some(name)
    }

    /// `position` must be on the board.
    pub async fn move_cursor(&self, id: u32, position: Position) {
        let mut state = self.state.lock().await;
        if let Some(visitor) = state.visitors.get_mut(&id)
            && visitor.position != position
        {
            visitor.position = position;
            state.moved.insert(id);
        }
    }

    pub async fn presence(&self) -> Bytes {
        self.state.lock().await.presence()
    }

    /// Broadcast what changed since the last broadcast, unless the crowd's interval has not passed yet.
    pub async fn flush(&self) {
        let _order = self.broadcasting.lock().await;
        let (interval, changed, roster, cursors, pixels, legacy) = {
            let mut state = self.state.lock().await;
            let interval = interval(state.visitors.len());
            // Ticks arrive a little early or late, so a broadcast may run half a tick before it is due.
            let waited = state.broadcast_at.elapsed() + Duration::from_millis(u64::from(TICK) / 2);
            if interval > TICK && waited < Duration::from_millis(u64::from(interval)) {
                return;
            }
            state.broadcast_at = Instant::now();

            let cursors = state.take_cursors();
            let mut roster: BTreeMap<u32, Option<Profile>> = BTreeMap::new();
            for id in std::mem::take(&mut state.dirty) {
                roster.insert(id, state.profile(id));
            }
            for id in std::mem::take(&mut state.left) {
                roster.insert(id, None);
            }
            let roster: Vec<RosterEvent> = roster.into_iter().collect();
            let changed = state.changed - state.announced_changed;
            state.announced_changed = state.changed;
            let legacy = (self.legacy_changes.receiver_count() > 0).then(|| {
                if !roster.is_empty() {
                    Some(state.presence())
                } else if !cursors.is_empty() || changed > 0 {
                    Some(state.legacy_cursors(&cursors))
                } else {
                    None
                }
            });
            let interval = (interval != state.interval).then(|| {
                state.interval = interval;
                interval
            });
            let pixels: Vec<Pixel> = std::mem::take(&mut state.pending)
                .into_iter()
                .map(|(index, color)| (index as u32, color))
                .collect();
            (interval, changed, roster, cursors, pixels, legacy)
        };

        if interval.is_some() || changed > 0 || !roster.is_empty() || !cursors.is_empty() || !pixels.is_empty() {
            let tick = Tick {
                interval,
                changed,
                roster: &roster,
                cursors: &cursors,
                pixels: &pixels,
            };
            for frame in wire::tick_frames(&tick) {
                let _ = self.changes.send(frame);
            }
        }
        if let Some(presence) = legacy {
            if let Some(presence) = presence {
                let _ = self.legacy_changes.send(presence);
            }
            if !pixels.is_empty() {
                let _ = self.legacy_changes.send(batch_message(&pixels));
            }
        }
    }

    pub async fn snapshot(&self) -> laravel::Result<()> {
        let (snapshot, changed) = {
            let state = self.state.lock().await;
            if Some(state.changed) == state.saved_changed {
                return Ok(());
            }
            let mut snapshot = Vec::with_capacity(8 + state.pixels.len());
            snapshot.extend_from_slice(&state.changed.to_le_bytes());
            snapshot.extend_from_slice(&state.pixels);
            (snapshot, state.changed)
        };

        storage::put(SNAPSHOT, snapshot).await?;
        self.state.lock().await.saved_changed = Some(changed);
        tracing::info!(changed, "Saved canvas snapshot");
        Ok(())
    }
}

/// Milliseconds between broadcasts for a crowd of this size, in whole ticks.
pub fn interval(visitors: usize) -> u32 {
    let needed = (visitors as u64 * 1000).div_ceil(u64::from(FRAMES_PER_SECOND)) as u32;
    needed.max(TICK).div_ceil(TICK) * TICK
}

fn compressed(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).expect("Writing to memory cannot fail");
    encoder.finish().expect("Writing to memory cannot fail")
}

fn legacy_snapshot(parts: &[Bytes]) -> Bytes {
    let mut message = vec![0];
    for part in parts {
        message.extend_from_slice(&part[1..]);
    }
    message.into()
}

// The `/ws/rgb-runs` batch: each run of consecutive indices is a varint gap from the end of the previous run,
// a varint length, then its colors, all zlib-compressed.
pub(crate) fn batch_message(pixels: &[Pixel]) -> Bytes {
    let mut runs = Vec::with_capacity(pixels.len() * 3 + 16);
    let mut next = 0;
    let mut rest = pixels;
    while let Some(&(start, _)) = rest.first() {
        let length = rest
            .iter()
            .zip(start..)
            .take_while(|((index, _), expected)| index == expected)
            .count();
        wire::write_varint(&mut runs, u64::from(start - next));
        wire::write_varint(&mut runs, length as u64);
        for (_, color) in &rest[..length] {
            runs.extend_from_slice(color);
        }
        next = start + length as u32;
        rest = &rest[length..];
    }
    let mut message = vec![1];
    message.extend_from_slice(&compressed(&runs));
    message.into()
}
