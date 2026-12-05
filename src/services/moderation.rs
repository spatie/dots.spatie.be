use std::{
    collections::{BTreeSet, VecDeque},
    net::IpAddr,
};

use laravel::{
    console::{Console, command},
    container::Inject,
    storage,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use super::{canvas::Canvas, canvas_history::CanvasHistory};

const SETTINGS: &str = "moderation/settings.json";
const ACTIVITY: &str = "moderation/activity.json";
const CLEARED: &str = "moderation/cleared.json";

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub paused: bool,
    pub clear_generation: u64,
    pub banned_ips: BTreeSet<IpAddr>,
    pub removed_captures: BTreeSet<i64>,
}

pub struct Moderation {
    settings: Mutex<Settings>,
    activity: Mutex<Activity>,
    cleared: Mutex<u64>,
}

#[derive(Default)]
struct Activity {
    events: VecDeque<serde_json::Value>,
    sequence: u64,
    saved_sequence: u64,
}

impl Settings {
    pub async fn load() -> laravel::Result<Self> {
        match storage::json(SETTINGS).await {
            Ok(settings) => Ok(settings),
            Err(error) if error.is::<storage::NotFound>() => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }
}

impl Moderation {
    pub async fn load() -> laravel::Result<Self> {
        let cleared = match storage::json(CLEARED).await {
            Ok(cleared) => cleared,
            Err(error) if error.is::<storage::NotFound>() => 0,
            Err(error) => return Err(error),
        };
        Ok(Self {
            settings: Mutex::new(Settings::load().await?),
            activity: Mutex::new(Activity::default()),
            cleared: Mutex::new(cleared),
        })
    }

    pub async fn banned(&self, ip: IpAddr) -> bool {
        self.settings.lock().await.banned_ips.contains(&ip)
    }

    pub async fn paused(&self) -> bool {
        self.settings.lock().await.paused
    }

    pub async fn record(&self, visitor: u32, ip: IpAddr, name: String, data: &[u8], accepted: bool) {
        let mut activity = self.activity.lock().await;
        activity.sequence += 1;
        let event = json!({
            "at": laravel::time::Timestamp::now().as_second(),
            "sequence": activity.sequence,
            "visitor": visitor,
            "ip": ip,
            "name": name,
            "accepted": accepted,
            "data": data,
        });
        if activity.events.len() == 128 {
            activity.events.pop_front();
        }
        activity.events.push_back(event);
        tracing::info!(visitor, %ip, pixels = data.len() / 6, accepted, "Canvas pixel submission");
    }

    pub async fn refresh(&self, canvas: &Canvas, history: &CanvasHistory) -> laravel::Result<()> {
        let settings = Settings::load().await?;
        *self.settings.lock().await = settings.clone();
        let mut cleared = self.cleared.lock().await;
        if settings.clear_generation > *cleared {
            canvas.clear().await?;
            storage::put(CLEARED, serde_json::to_vec(&settings.clear_generation)?).await?;
            *cleared = settings.clear_generation;
        }
        history.remove(&settings.removed_captures).await?;
        let pending = {
            let activity = self.activity.lock().await;
            (activity.sequence != activity.saved_sequence)
                .then(|| (activity.sequence, json!({"events": activity.events})))
        };
        if let Some((sequence, events)) = pending {
            storage::put(ACTIVITY, serde_json::to_vec(&events)?).await?;
            self.activity.lock().await.saved_sequence = sequence;
        }
        Ok(())
    }
}

/// Privately inspect submissions, pause drawing, ban an IP, or remove archived captures.
#[command("canvas:moderate")]
pub async fn moderate(
    action: String,
    value: Option<String>,
    end: Option<i64>,
    history: Inject<CanvasHistory>,
    console: &mut Console,
) -> laravel::Result<()> {
    let mut settings = Settings::load().await?;
    match action.as_str() {
        "activity" => {
            let activity: serde_json::Value = storage::json(ACTIVITY).await?;
            console.line(serde_json::to_string(&activity)?);
            return Ok(());
        }
        "status" => {
            console.line(serde_json::to_string(&settings)?);
            return Ok(());
        }
        "pause" => settings.paused = true,
        "resume" => settings.paused = false,
        "clear" => settings.clear_generation += 1,
        "ban" | "unban" => {
            let ip: IpAddr = value
                .ok_or_else(|| laravel::abort_with(422, "An IP address is required"))?
                .parse()?;
            let ip = ip.to_canonical();
            if ip.is_unspecified() {
                return Err(laravel::abort_with(422, "Cannot ban an unknown IP"));
            }
            if action == "ban" {
                settings.banned_ips.insert(ip);
            } else {
                settings.banned_ips.remove(&ip);
            }
        }
        "delete-captures" => {
            let from: i64 = value
                .ok_or_else(|| laravel::abort_with(422, "A UTC Unix timestamp is required"))?
                .parse()?;
            let to = end.unwrap_or(from);
            if to < from {
                return Err(laravel::abort_with(422, "End must not precede start"));
            }
            settings.removed_captures.extend(
                history
                    .capture_times()
                    .await
                    .into_iter()
                    .filter(|at| *at >= from && *at <= to),
            );
        }
        _ => {
            return Err(laravel::abort_with(
                422,
                "Use status, activity, pause, resume, clear, ban, unban, or delete-captures",
            ));
        }
    }
    storage::put(SETTINGS, serde_json::to_vec(&settings)?).await?;
    console.line("Moderation settings saved; the running server applies them within five seconds.");
    Ok(())
}
