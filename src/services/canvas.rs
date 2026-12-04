use std::collections::BTreeMap;

use axum::body::Bytes;
use laravel::storage;
use serde_json::json;
use tokio::sync::{Mutex, broadcast};

pub const SIZE: usize = 500;
pub const PALETTE: [&str; 16] = [
    "#ffffff", "#e4e4e4", "#888888", "#222222", "#ffa7d1", "#e50000", "#e59500", "#a06a42", "#e5d900", "#94e044",
    "#02be01", "#00d3dd", "#0083c7", "#0000ea", "#cf6ee4", "#820080",
];
const SNAPSHOT: &str = "canvas-v1.bin";

pub struct Canvas {
    state: Mutex<State>,
    changes: broadcast::Sender<Bytes>,
}

struct State {
    pixels: Vec<u8>,
    pending: BTreeMap<usize, u8>,
    visitors: BTreeMap<u32, Visitor>,
    next_visitor: u32,
    presence_dirty: bool,
    painted: usize,
    revision: u64,
    saved_revision: u64,
}

struct Visitor {
    name: String,
    position: Option<(u16, u16)>,
    color: u8,
}

impl State {
    fn presence(&self) -> Bytes {
        let visitors: Vec<_> = self.visitors.iter().map(|(id, visitor)| {
            json!({"id": id, "name": visitor.name, "x": visitor.position.map(|p| p.0), "y": visitor.position.map(|p| p.1), "color": visitor.color})
        }).collect();
        let mut bytes = vec![3];
        bytes.extend_from_slice(
            json!({"visitors": visitors, "painted": self.painted})
                .to_string()
                .as_bytes(),
        );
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
        let pixels = match storage::get(SNAPSHOT).await {
            Ok(bytes) => bytes.to_vec(),
            Err(error) if error.is::<storage::NotFound>() => vec![0; SIZE * SIZE],
            Err(error) => return Err(error),
        };
        if pixels.len() != SIZE * SIZE || pixels.iter().any(|&color| color as usize >= PALETTE.len()) {
            return Err(laravel::abort_with(
                500,
                "Canvas snapshot is corrupt; refusing to overwrite it",
            ));
        }

        Ok(Self {
            state: Mutex::new(State {
                painted: pixels.iter().filter(|&&color| color != 0).count(),
                pixels,
                pending: BTreeMap::new(),
                visitors: BTreeMap::new(),
                next_visitor: 0,
                presence_dirty: false,
                revision: 0,
                saved_revision: 0,
            }),
            changes: broadcast::channel(64).0,
        })
    }

    pub async fn subscribe(&self) -> (Bytes, broadcast::Receiver<Bytes>) {
        let state = self.state.lock().await;
        let receiver = self.changes.subscribe();
        let mut snapshot = Vec::with_capacity(1 + state.pixels.len());
        snapshot.push(0);
        snapshot.extend_from_slice(&state.pixels);
        (snapshot.into(), receiver)
    }

    pub async fn place(&self, data: &[u8]) -> Result<(), PlacementError> {
        if data.is_empty() || data.len() > 4096 || !data.len().is_multiple_of(4) {
            return Err(PlacementError::Invalid);
        }
        for pixel in data.as_chunks::<4>().0 {
            let index = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]) as usize;
            if index >= SIZE * SIZE || pixel[3] as usize >= PALETTE.len() {
                return Err(PlacementError::Invalid);
            }
        }

        let mut state = self.state.lock().await;
        for pixel in data.as_chunks::<4>().0 {
            let index = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]) as usize;
            let color = pixel[3];
            if state.pixels[index] == color {
                continue;
            }
            if state.pixels[index] == 0 {
                state.painted += 1;
            }
            if color == 0 {
                state.painted -= 1;
            }
            state.pixels[index] = color;
            state.pending.insert(index, color);
            state.revision += 1;
            state.presence_dirty = true;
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
                color: 5,
            },
        );
        state.presence_dirty = true;
        id
    }

    pub async fn leave(&self, id: u32) {
        let mut state = self.state.lock().await;
        state.visitors.remove(&id);
        state.presence_dirty = true;
    }

    pub async fn update_visitor(&self, id: u32, name: &str, position: Option<(u16, u16)>, color: u8) -> bool {
        if color as usize >= PALETTE.len() || position.is_some_and(|(x, y)| x as usize >= SIZE || y as usize >= SIZE) {
            return false;
        }
        let mut state = self.state.lock().await;
        let Some(visitor) = state.visitors.get_mut(&id) else {
            return false;
        };
        let name: String = name.trim().chars().filter(|c| !c.is_control()).take(24).collect();
        visitor.name = if name.is_empty() { format!("Player {id}") } else { name };
        visitor.position = position;
        visitor.color = color;
        state.presence_dirty = true;
        true
    }

    pub async fn presence(&self) -> Bytes {
        self.state.lock().await.presence()
    }

    pub async fn flush(&self) {
        let mut state = self.state.lock().await;
        if state.presence_dirty {
            let _ = self.changes.send(state.presence());
            state.presence_dirty = false;
        }
        if state.pending.is_empty() {
            return;
        }

        let mut batch = Vec::with_capacity(1 + state.pending.len() * 4);
        batch.push(1);
        for (index, color) in std::mem::take(&mut state.pending) {
            let index = (index as u32).to_le_bytes();
            batch.extend_from_slice(&index[..3]);
            batch.push(color);
        }
        let _ = self.changes.send(batch.into());
    }

    pub async fn snapshot(&self) -> laravel::Result<()> {
        let (pixels, revision) = {
            let state = self.state.lock().await;
            if state.revision == state.saved_revision {
                return Ok(());
            }
            (state.pixels.clone(), state.revision)
        };

        storage::put(SNAPSHOT, pixels).await?;
        self.state.lock().await.saved_revision = revision;
        tracing::info!(revision, "Saved canvas snapshot");
        Ok(())
    }
}
