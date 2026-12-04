use laravel::{
    storage, task,
    time::{Dates, ToSpan},
};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::canvas::{Canvas, PALETTE, SIZE};

const INDEX: &str = "history/index-v1.json";
const PAGE_SIZE: usize = 100;
// 5 December 2026 at midnight in Europe/Brussels.
const HALF_HOURLY_FROM: i64 = 1_796_425_200;

pub struct CanvasHistory {
    captures: Mutex<Vec<i64>>,
}

impl CanvasHistory {
    pub async fn load() -> laravel::Result<Self> {
        let captures = match storage::json::<Vec<i64>>(INDEX).await {
            Ok(captures) => captures,
            Err(error) if error.is::<storage::NotFound>() => Vec::new(),
            Err(error) => return Err(error),
        };

        Ok(Self {
            captures: Mutex::new(captures),
        })
    }

    pub async fn capture(&self, canvas: &Canvas) -> laravel::Result<()> {
        let mut captures = self.captures.lock().await;
        let captured_at = laravel::now().timestamp().as_second();
        let cutoff = retention_cutoff();
        let expired = captures.partition_point(|&at| at < cutoff);
        if expired > 0 {
            for at in &captures[..expired] {
                storage::delete(&format!("history/{at}.png")).await?;
            }
            storage::put(INDEX, serde_json::to_vec(&captures[expired..])?).await?;
            captures.drain(..expired);
        }

        let interval = capture_interval(captured_at);
        if captures
            .last()
            .is_some_and(|last| last / interval >= captured_at / interval)
        {
            return Ok(());
        }

        let pixels = canvas.pixels().await;
        let png = task::spawn_blocking(move || encode_png(&pixels)).await??;
        storage::put(&format!("history/{captured_at}.png"), png).await?;

        let mut saved = captures.clone();
        saved.push(captured_at);
        storage::put(INDEX, serde_json::to_vec(&saved)?).await?;
        *captures = saved;
        tracing::info!(captured_at, "Saved canvas history capture");
        Ok(())
    }

    pub async fn page(&self, page: usize) -> Value {
        let captures = self.captures.lock().await;
        let cutoff = retention_cutoff();
        let captures = &captures[captures.partition_point(|&at| at < cutoff)..];
        let pages = captures.len().div_ceil(PAGE_SIZE).max(1);
        let page = page.clamp(1, pages);
        let end = captures.len().saturating_sub((page - 1) * PAGE_SIZE);
        let start = end.saturating_sub(PAGE_SIZE);
        let items: Vec<_> = captures[start..end].iter().rev().copied().collect();
        let now = laravel::now().timestamp().as_second();
        let interval = capture_interval(now);
        let captured_this_interval = captures.last().is_some_and(|last| last / interval >= now / interval);

        json!({
            "captures": items,
            "total": captures.len(),
            "page": page,
            "pages": pages,
            "per_page": PAGE_SIZE,
            "server_time": now,
            "capture_interval_seconds": interval,
            "next_capture_at": (now / interval + i64::from(captured_this_interval)) * interval,
        })
    }

    pub async fn image(&self, captured_at: i64) -> laravel::Result<storage::Bytes> {
        if captured_at < retention_cutoff() || self.captures.lock().await.binary_search(&captured_at).is_err() {
            return Err(laravel::abort(404));
        }

        storage::get(&format!("history/{captured_at}.png")).await
    }
}

fn capture_interval(timestamp: i64) -> i64 {
    if timestamp < HALF_HOURLY_FROM { 600 } else { 1800 }
}

fn retention_cutoff() -> i64 {
    laravel::now().minus(6.months()).timestamp().as_second()
}

fn encode_png(pixels: &[u8]) -> laravel::Result<Vec<u8>> {
    let mut palette = Vec::with_capacity(PALETTE.len() * 3);
    for color in PALETTE {
        let rgb = u32::from_str_radix(&color[1..], 16)?;
        palette.extend_from_slice(&rgb.to_be_bytes()[1..]);
    }

    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, SIZE as u32, SIZE as u32);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(palette);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(pixels)?;
        writer.finish()?;
    }
    Ok(bytes)
}
