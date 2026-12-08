use std::collections::BTreeSet;

use base64::Engine;
use laravel::{config::Section, http::client, task, time::ToSpan};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{
    canvas::Canvas,
    canvas_history::{CanvasHistory, encode_png},
    canvas_timelapse::CanvasTimelapse,
};

const MODERATIONS: &str = "https://api.openai.com/v1/moderations";
// Images only score these categories; violence alone also matches cartoons and games.
const BLOCKED: [&str; 2] = ["sexual", "violence/graphic"];

#[derive(Clone, Section)]
pub struct OpenAi {
    /// Without a key, the board isn't checked.
    #[env("OPENAI_API_KEY")]
    pub api_key: Option<String>,
}

/// Checks the board with OpenAI's moderation model and cuts flagged stretches from the timelapse
/// and the capture history.
#[derive(Default)]
pub struct ContentCheck {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    checked_at: Option<i64>,
    changed: Option<u64>,
    flagged_since: Option<i64>,
}

impl ContentCheck {
    pub async fn check(
        &self,
        canvas: &Canvas,
        history: &CanvasHistory,
        timelapse: &CanvasTimelapse,
    ) -> laravel::Result<()> {
        let Some(key) = laravel::config().section::<OpenAi>().api_key.clone() else {
            return Ok(());
        };
        let now = laravel::now().timestamp().as_second();
        let mut state = self.state.lock().await;
        // An unchanged board keeps its last verdict.
        let flagged = match canvas.pixels_if_changed(state.changed).await {
            None => state.flagged_since.is_some(),
            Some((pixels, changed)) => {
                let png = task::spawn_blocking(move || encode_png(&pixels)).await??;
                let flagged = flagged(&key, &png).await?;
                state.changed = Some(changed);
                flagged
            }
        };

        // A flagged stretch runs from the last clean check to the first clean check after it.
        let checked_at = state.checked_at.replace(now);
        let from = match (flagged, state.flagged_since) {
            (true, None) => checked_at.unwrap_or(now - 60),
            (_, Some(from)) => from,
            (false, None) => return Ok(()),
        };
        state.flagged_since = flagged.then_some(from);
        tracing::warn!(from, to = now, flagged, "Cut flagged canvas content from the timelapse");
        timelapse.cut(from, now).await?;
        let captures: BTreeSet<i64> = history
            .capture_times()
            .await
            .into_iter()
            .filter(|at| (from..=now).contains(at))
            .collect();
        history.remove(&captures).await
    }
}

async fn flagged(key: &str, png: &[u8]) -> laravel::Result<bool> {
    let image = base64::engine::general_purpose::STANDARD.encode(png);
    let response = client::post(MODERATIONS)
        .token(key)
        .timeout(30.seconds())
        .json(json!({
            "model": "omni-moderation-latest",
            "input": [{"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{image}")}}],
        }))
        .await?;
    if !response.successful() {
        return Err(laravel::abort_with(
            502,
            format!("OpenAI moderation returned {}", response.status()),
        ));
    }
    let body: Value = response.json()?;
    let categories = &body["results"][0]["categories"];
    Ok(BLOCKED.iter().any(|category| categories[category] == true))
}
