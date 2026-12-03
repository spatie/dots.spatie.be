use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use laravel::storage;
use tokio::sync::{Mutex, broadcast};

pub const SIZE: usize = 500;
pub const COOLDOWN: Duration = Duration::from_secs(3);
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
    cooldowns: HashMap<String, Instant>,
    revision: u64,
    saved_revision: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum PlacementError {
    #[error("Pixel coordinates or color are invalid")]
    Invalid,
    #[error("Wait {0} milliseconds before placing another pixel")]
    Cooldown(u16),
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
                pixels,
                pending: BTreeMap::new(),
                cooldowns: HashMap::new(),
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

    pub async fn place(&self, session: &str, index: usize, color: u8) -> Result<(), PlacementError> {
        if index >= SIZE * SIZE || color as usize >= PALETTE.len() {
            return Err(PlacementError::Invalid);
        }

        let mut state = self.state.lock().await;
        let now = Instant::now();
        if let Some(&ready) = state.cooldowns.get(session)
            && let Some(remaining) = ready.checked_duration_since(now)
        {
            return Err(PlacementError::Cooldown(remaining.as_millis().max(1) as u16));
        }

        state.cooldowns.insert(session.to_owned(), now + COOLDOWN);
        state.pixels[index] = color;
        state.pending.insert(index, color);
        state.revision += 1;
        Ok(())
    }

    pub async fn flush(&self) {
        let mut state = self.state.lock().await;
        state.cooldowns.retain(|_, ready| *ready > Instant::now());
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
