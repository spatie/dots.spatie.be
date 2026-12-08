use std::collections::BTreeSet;

use laravel::{
    storage, task,
    time::{Dates, ToSpan},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::canvas::{Canvas, SIZE};

const INDEX: &str = "history/index-v1.json";
const PAGE_SIZE: usize = 100;
const CAPTURE_INTERVAL: i64 = 600;

pub struct CanvasHistory {
    state: Mutex<State>,
}

struct State {
    captures: Vec<i64>,
    checked_at: Option<i64>,
    captured_changed: Option<u64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Index {
    Current {
        captures: Vec<i64>,
        captured_changed: Option<u64>,
    },
    Legacy(Vec<i64>),
}

impl CanvasHistory {
    pub async fn load() -> laravel::Result<Self> {
        let (captures, captured_changed) = match storage::json::<Index>(INDEX).await {
            Ok(Index::Current {
                captures,
                captured_changed,
            }) => (captures, captured_changed),
            Ok(Index::Legacy(captures)) => (captures, None),
            Err(error) if error.is::<storage::NotFound>() => (Vec::new(), None),
            Err(error) => return Err(error),
        };

        Ok(Self {
            state: Mutex::new(State {
                checked_at: captures.last().copied(),
                captures,
                captured_changed,
            }),
        })
    }

    pub async fn capture_times(&self) -> Vec<i64> {
        self.state.lock().await.captures.clone()
    }

    pub async fn remove(&self, removed: &BTreeSet<i64>) -> laravel::Result<()> {
        let mut state = self.state.lock().await;
        if !state.captures.iter().any(|at| removed.contains(at)) {
            return Ok(());
        }
        for at in state.captures.iter().filter(|at| removed.contains(at)) {
            match storage::delete(&format!("history/{at}.png")).await {
                Ok(()) => {}
                Err(error) if error.is::<storage::NotFound>() => {}
                Err(error) => return Err(error),
            }
        }
        let saved: Vec<_> = state
            .captures
            .iter()
            .copied()
            .filter(|at| !removed.contains(at))
            .collect();
        storage::put(
            INDEX,
            serde_json::to_vec(&json!({"captures": saved, "captured_changed": state.captured_changed}))?,
        )
        .await?;
        state.captures = saved;
        Ok(())
    }

    pub async fn capture(&self, canvas: &Canvas) -> laravel::Result<()> {
        let mut state = self.state.lock().await;
        let captured_at = laravel::now().timestamp().as_second();
        let cutoff = retention_cutoff();
        let expired = state.captures.partition_point(|&at| at < cutoff);
        if expired > 0 {
            for at in &state.captures[..expired] {
                storage::delete(&format!("history/{at}.png")).await?;
            }
            storage::put(
                INDEX,
                serde_json::to_vec(&json!({
                    "captures": &state.captures[expired..],
                    "captured_changed": state.captured_changed,
                }))?,
            )
            .await?;
            state.captures.drain(..expired);
        }

        if state
            .checked_at
            .is_some_and(|last| last / CAPTURE_INTERVAL >= captured_at / CAPTURE_INTERVAL)
        {
            return Ok(());
        }

        let Some((pixels, changed)) = canvas.pixels_if_changed(state.captured_changed).await else {
            state.checked_at = Some(captured_at);
            return Ok(());
        };
        let png = task::spawn_blocking(move || encode_png(&pixels)).await??;
        storage::put(&format!("history/{captured_at}.png"), png).await?;

        let mut saved = state.captures.clone();
        saved.push(captured_at);
        storage::put(
            INDEX,
            serde_json::to_vec(&json!({"captures": saved, "captured_changed": changed}))?,
        )
        .await?;
        state.captures = saved;
        state.captured_changed = Some(changed);
        state.checked_at = Some(captured_at);
        tracing::info!(captured_at, "Saved canvas history capture");
        Ok(())
    }

    pub async fn page(&self, page: usize) -> Value {
        self.captures(page, None).await
    }

    pub async fn captures(&self, page: usize, before: Option<i64>) -> Value {
        let state = self.state.lock().await;
        let cutoff = retention_cutoff();
        let captures = &state.captures[state.captures.partition_point(|&at| at < cutoff)..];
        let pages = captures.len().div_ceil(PAGE_SIZE).max(1);
        let page = page.clamp(1, pages);
        let end = before.map_or_else(
            || captures.len().saturating_sub((page - 1) * PAGE_SIZE),
            |before| captures.partition_point(|&at| at < before),
        );
        let start = end.saturating_sub(PAGE_SIZE);
        let items: Vec<_> = captures[start..end].iter().rev().copied().collect();
        let now = laravel::now().timestamp().as_second();
        let checked_this_interval = state
            .checked_at
            .is_some_and(|last| last / CAPTURE_INTERVAL >= now / CAPTURE_INTERVAL);

        json!({
            "captures": items,
            "total": captures.len(),
            "page": page,
            "pages": pages,
            "per_page": PAGE_SIZE,
            "next_before": if start > 0 { items.last().copied() } else { None },
            "server_time": now,
            "capture_interval_seconds": CAPTURE_INTERVAL,
            "next_capture_at": (now / CAPTURE_INTERVAL + i64::from(checked_this_interval)) * CAPTURE_INTERVAL,
        })
    }

    pub async fn image(&self, captured_at: i64) -> laravel::Result<storage::Bytes> {
        if captured_at < retention_cutoff() || self.state.lock().await.captures.binary_search(&captured_at).is_err() {
            return Err(laravel::abort(404));
        }

        storage::get(&format!("history/{captured_at}.png")).await
    }
}

fn retention_cutoff() -> i64 {
    laravel::now().minus(6.months()).timestamp().as_second()
}

pub fn encode_png(pixels: &[u8]) -> laravel::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, SIZE as u32, SIZE as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(pixels)?;
        writer.finish()?;
    }
    Ok(bytes)
}
