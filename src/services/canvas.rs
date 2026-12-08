use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use axum::body::Bytes;
use flate2::{Compression, write::ZlibEncoder};
use laravel::storage;
use serde_json::json;
use tokio::sync::{Mutex, broadcast};

pub const SIZE: usize = 1000;
pub const PALETTE: [&str; 16] = [
    "#ffffff", "#e4e4e4", "#888888", "#222222", "#ffa7d1", "#e50000", "#e59500", "#a06a42", "#e5d900", "#94e044",
    "#02be01", "#00d3dd", "#0083c7", "#0000ea", "#cf6ee4", "#820080",
];
const SNAPSHOT: &str = "canvas-v3.bin";

pub struct Canvas {
    state: Mutex<State>,
    changes: broadcast::Sender<Bytes>,
    // Tabs loaded before `/ws/rgb-runs` still decode six-byte batches. Remove once they have reloaded.
    legacy_changes: broadcast::Sender<Bytes>,
    snapshot: Mutex<Option<(u64, Bytes)>>,
}

struct State {
    pixels: Vec<u8>,
    pending: BTreeMap<usize, [u8; 3]>,
    visitors: BTreeMap<u32, Visitor>,
    next_visitor: u32,
    roster_dirty: bool,
    moved: BTreeSet<u32>,
    changed: u64,
    announced_changed: u64,
    saved_changed: Option<u64>,
}

struct Visitor {
    name: String,
    position: Option<(u16, u16)>,
    color: u32,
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

    fn cursors(&self) -> Bytes {
        let mut bytes = Vec::with_capacity(9 + self.moved.len() * 8);
        bytes.push(5);
        bytes.extend_from_slice(&self.changed.to_le_bytes());
        for (id, visitor) in self.moved.iter().filter_map(|id| Some((id, self.visitors.get(id)?))) {
            let (x, y) = visitor.position.unwrap_or((u16::MAX, u16::MAX));
            bytes.extend_from_slice(&id.to_le_bytes());
            bytes.extend_from_slice(&x.to_le_bytes());
            bytes.extend_from_slice(&y.to_le_bytes());
        }
        bytes.into()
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
            Err(error) if error.is::<storage::NotFound>() => {
                let (pixels, changed) = load_palette_canvas().await?;
                (pixels, changed, None)
            }
            Err(error) => return Err(error),
        };

        Ok(Self {
            state: Mutex::new(State {
                pixels,
                pending: BTreeMap::new(),
                visitors: BTreeMap::new(),
                next_visitor: 0,
                roster_dirty: false,
                moved: BTreeSet::new(),
                changed,
                announced_changed: changed,
                saved_changed,
            }),
            changes: broadcast::channel(64).0,
            legacy_changes: broadcast::channel(64).0,
            snapshot: Mutex::new(None),
        })
    }

    // Presence and receiver are read under one lock so no queued cursor delta is older than the presence it follows.
    // Any snapshot taken after subscribing is safe, because later batches only repeat changes it already holds.
    // Concurrent callers wait for one compression and share it instead of each compressing the board.
    pub async fn subscribe(&self) -> (Bytes, Bytes, broadcast::Receiver<Bytes>) {
        self.subscribe_to(&self.changes).await
    }

    pub async fn subscribe_legacy(&self) -> (Bytes, Bytes, broadcast::Receiver<Bytes>) {
        self.subscribe_to(&self.legacy_changes).await
    }

    async fn subscribe_to(&self, changes: &broadcast::Sender<Bytes>) -> (Bytes, Bytes, broadcast::Receiver<Bytes>) {
        let (changed, presence, receiver) = {
            let state = self.state.lock().await;
            (state.changed, state.presence(), changes.subscribe())
        };
        let mut cached = self.snapshot.lock().await;
        if let Some((taken_at, snapshot)) = &*cached
            && *taken_at >= changed
        {
            return (snapshot.clone(), presence, receiver);
        }
        let (pixels, taken_at) = {
            let state = self.state.lock().await;
            (state.pixels.clone(), state.changed)
        };
        let snapshot = tokio::task::spawn_blocking(move || snapshot_message(&pixels))
            .await
            .expect("Compressing a snapshot cannot panic");
        *cached = Some((taken_at, snapshot.clone()));
        (snapshot, presence, receiver)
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
            self.broadcast(snapshot_message(&state.pixels));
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

    pub async fn place(&self, data: &[u8]) -> Result<(), PlacementError> {
        if data.is_empty() || data.len() > 6144 || !data.len().is_multiple_of(6) {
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
                position: None,
                color: 0xe50000,
            },
        );
        state.roster_dirty = true;
        id
    }

    pub async fn leave(&self, id: u32) {
        let mut state = self.state.lock().await;
        state.visitors.remove(&id);
        state.moved.remove(&id);
        state.roster_dirty = true;
    }

    pub async fn update_visitor(&self, id: u32, name: &str, position: Option<(u16, u16)>, color: u32) -> bool {
        if color > 0xffffff || position.is_some_and(|(x, y)| x as usize >= SIZE || y as usize >= SIZE) {
            return false;
        }
        let mut state = self.state.lock().await;
        let Some(visitor) = state.visitors.get_mut(&id) else {
            return false;
        };
        let name: String = name.trim().chars().filter(|c| !c.is_control()).take(24).collect();
        let name = if name.is_empty() { format!("Player {id}") } else { name };
        if name != visitor.name || color != visitor.color {
            visitor.name = name;
            visitor.color = color;
            visitor.position = position;
            state.roster_dirty = true;
        } else if position != visitor.position {
            visitor.position = position;
            state.moved.insert(id);
        }
        true
    }

    pub async fn presence(&self) -> Bytes {
        self.state.lock().await.presence()
    }

    pub async fn flush(&self) {
        let mut state = self.state.lock().await;
        if state.roster_dirty {
            self.broadcast(state.presence());
        } else if !state.moved.is_empty() || state.changed != state.announced_changed {
            self.broadcast(state.cursors());
        }
        state.roster_dirty = false;
        state.moved.clear();
        state.announced_changed = state.changed;
        if state.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut state.pending);
        let _ = self.changes.send(batch_message(&pending));
        if self.legacy_changes.receiver_count() > 0 {
            let _ = self.legacy_changes.send(legacy_batch_message(&pending));
        }
    }

    fn broadcast(&self, message: Bytes) {
        let _ = self.changes.send(message.clone());
        let _ = self.legacy_changes.send(message);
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

fn snapshot_message(pixels: &[u8]) -> Bytes {
    compressed_message(0, pixels)
}

// Each run of consecutive indices is a varint gap from the end of the previous run, a varint length, then its colors.
fn batch_message(pixels: &BTreeMap<usize, [u8; 3]>) -> Bytes {
    let mut runs = Vec::with_capacity(pixels.len() * 3 + 16);
    let mut entries = pixels.iter().peekable();
    let mut next = 0;
    while let Some(&(&start, _)) = entries.peek() {
        let length = pixels
            .range(start..)
            .zip(start..)
            .take_while(|((index, _), expected)| *index == expected)
            .count();
        write_varint(&mut runs, start - next);
        write_varint(&mut runs, length);
        for (_, color) in entries.by_ref().take(length) {
            runs.extend_from_slice(color);
        }
        next = start + length;
    }
    compressed_message(1, &runs)
}

fn legacy_batch_message(pixels: &BTreeMap<usize, [u8; 3]>) -> Bytes {
    let mut batch = Vec::with_capacity(1 + pixels.len() * 6);
    batch.push(1);
    for (&index, color) in pixels {
        batch.extend_from_slice(&(index as u32).to_le_bytes()[..3]);
        batch.extend_from_slice(color);
    }
    batch.into()
}

fn write_varint(bytes: &mut Vec<u8>, mut value: usize) {
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}

fn compressed_message(kind: u8, data: &[u8]) -> Bytes {
    let mut encoder = ZlibEncoder::new(vec![kind], Compression::default());
    encoder.write_all(data).expect("Writing to memory cannot fail");
    encoder.finish().expect("Writing to memory cannot fail").into()
}

async fn load_palette_canvas() -> laravel::Result<(Vec<u8>, u64)> {
    let (indexed, changed) = match storage::get("canvas-v2.bin").await {
        Ok(bytes) if bytes.len() == 8 + SIZE * SIZE => {
            (bytes[8..].to_vec(), u64::from_le_bytes(bytes[..8].try_into()?))
        }
        Ok(_) => {
            return Err(laravel::abort_with(
                500,
                "Canvas snapshot is corrupt; refusing to overwrite it",
            ));
        }
        Err(error) if error.is::<storage::NotFound>() => (load_original_canvas().await?, 0),
        Err(error) => return Err(error),
    };
    let palette: Vec<_> = PALETTE
        .iter()
        .map(|hex| u32::from_str_radix(&hex[1..], 16))
        .collect::<Result<_, _>>()?;
    let mut pixels = Vec::with_capacity(SIZE * SIZE * 3);
    for index in indexed {
        let Some(color) = palette.get(index as usize) else {
            return Err(laravel::abort_with(
                500,
                "Canvas snapshot is corrupt; refusing to overwrite it",
            ));
        };
        pixels.extend_from_slice(&color.to_be_bytes()[1..]);
    }
    Ok((pixels, changed))
}

async fn load_original_canvas() -> laravel::Result<Vec<u8>> {
    let original = match storage::get("canvas-v1.bin").await {
        Ok(bytes) => bytes,
        Err(error) if error.is::<storage::NotFound>() => return Ok(vec![0; SIZE * SIZE]),
        Err(error) => return Err(error),
    };
    let original_size = 500;
    if original.len() != original_size * original_size {
        return Err(laravel::abort_with(
            500,
            "Original canvas snapshot is corrupt; refusing to overwrite it",
        ));
    }

    let mut pixels = vec![0; SIZE * SIZE];
    let offset = (SIZE - original_size) / 2;
    for (y, row) in original.chunks_exact(original_size).enumerate() {
        let start = (y + offset) * SIZE + offset;
        pixels[start..start + original_size].copy_from_slice(row);
    }
    Ok(pixels)
}
