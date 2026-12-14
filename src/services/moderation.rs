use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::Write,
    net::IpAddr,
};

use ipnet::IpNet;
use laravel::{
    console::{Console, command},
    container::Inject,
    storage, task,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

use super::{canvas::Canvas, canvas_history::CanvasHistory, submission_evidence::SubmissionEvidence};

const SETTINGS: &str = "moderation/settings.json";
const ACTIVITY: &str = "moderation/activity.json";
const CLEARED: &str = "moderation/cleared.json";
const EVIDENCE_INDEX: &str = "moderation/evidence/index.json";

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub paused: bool,
    pub clear_generation: u64,
    pub banned_ips: BTreeSet<IpAddr>,
    pub banned_ranges: BTreeSet<IpNet>,
    pub removed_captures: BTreeSet<i64>,
}

pub struct Moderation {
    settings: Mutex<Settings>,
    activity: Mutex<Activity>,
    evidence: Mutex<SubmissionEvidence>,
    cleared: Mutex<u64>,
}

#[derive(Default, Serialize)]
struct Activity {
    events: VecDeque<Submission>,
    #[serde(skip)]
    sequence: u64,
    #[serde(skip)]
    saved_sequence: u64,
}

#[derive(Serialize)]
struct Submission {
    at: i64,
    sequence: u64,
    visitor: u32,
    ip: IpAddr,
    name: String,
    accepted: bool,
    data: Vec<u8>,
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
            evidence: Mutex::new(SubmissionEvidence::default()),
            cleared: Mutex::new(cleared),
        })
    }

    pub async fn banned(&self, ip: IpAddr) -> bool {
        let settings = self.settings.lock().await;
        settings.banned_ips.contains(&ip) || settings.banned_ranges.iter().any(|range| range.contains(&ip))
    }

    pub async fn paused(&self) -> bool {
        self.settings.lock().await.paused
    }

    pub async fn record(&self, visitor: u32, ip: IpAddr, name: String, data: &[u8], accepted: bool) {
        let at = laravel::time::Timestamp::now().as_second();
        if accepted && let Err(error) = self.evidence.lock().await.record(ip, &name, at, data) {
            tracing::error!(%error, "Could not retain submission evidence");
        }
        let mut activity = self.activity.lock().await;
        activity.sequence += 1;
        let event = Submission {
            at,
            sequence: activity.sequence,
            visitor,
            ip,
            name,
            accepted,
            data: data.to_vec(),
        };
        if activity.events.len() == 128 {
            activity.events.pop_front();
        }
        activity.events.push_back(event);
        tracing::debug!(visitor, %ip, pixels = data.len() / 6, accepted, "Canvas pixel submission");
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
            if activity.sequence == activity.saved_sequence {
                None
            } else {
                Some((activity.sequence, serde_json::to_vec(&*activity)?))
            }
        };
        if let Some((sequence, events)) = pending {
            storage::put(ACTIVITY, events).await?;
            self.activity.lock().await.saved_sequence = sequence;
        }
        let ips = self.evidence.lock().await.dirty_ips();
        if !ips.is_empty() {
            let mut index: BTreeMap<IpAddr, serde_json::Value> = match storage::json(EVIDENCE_INDEX).await {
                Ok(index) => index,
                Err(error) if error.is::<storage::NotFound>() => BTreeMap::new(),
                Err(error) => return Err(error),
            };
            for ip in ips {
                let Some(snapshot) = self.evidence.lock().await.snapshot(ip) else {
                    continue;
                };
                let token = snapshot.token();
                let metadata = json!({"name": snapshot.last_name, "at": snapshot.last_at, "version": snapshot.version});
                let png = task::spawn_blocking(move || snapshot.encode_png()).await??;
                storage::put(&format!("moderation/evidence/{ip}.png"), png).await?;
                index.insert(ip, metadata);
                let mut oldest: Vec<_> = index.iter().map(|(&ip, value)| (ip, value["at"].as_i64())).collect();
                oldest.sort_by_key(|(_, at)| *at);
                for (oldest, _) in oldest.into_iter().take(index.len().saturating_sub(16)) {
                    storage::delete(&format!("moderation/evidence/{oldest}.png")).await?;
                    index.remove(&oldest);
                }
                storage::put(EVIDENCE_INDEX, serde_json::to_vec(&index)?).await?;
                self.evidence.lock().await.mark_saved(token);
            }
        }
        Ok(())
    }
}

/// Privately inspect submissions, pause drawing, ban an IP or CIDR range, or remove archived captures.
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
        "evidence" => {
            if let Some(ip) = value {
                let ip = ip.parse::<IpAddr>()?.to_canonical();
                let png = storage::get(&format!("moderation/evidence/{ip}.png")).await?;
                let mut hex = String::with_capacity(png.len() * 2);
                for byte in png {
                    write!(&mut hex, "{byte:02x}")?;
                }
                console.line(serde_json::to_string(&json!({"ip": ip, "png_hex": hex}))?);
            } else {
                let index: serde_json::Value = storage::json(EVIDENCE_INDEX).await?;
                console.line(serde_json::to_string(&index)?);
            }
            return Ok(());
        }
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
        "ban" | "unban" if value.as_deref().is_some_and(|value| value.contains('/')) => {
            let range = value.unwrap_or_default().parse::<IpNet>()?.trunc();
            if range.prefix_len() == 0 {
                return Err(laravel::abort_with(422, "Cannot ban every IP"));
            }
            if action == "ban" {
                settings.banned_ranges.insert(range);
            } else {
                settings.banned_ranges.remove(&range);
            }
        }
        "ban" | "unban" => {
            let ip: IpAddr = value
                .ok_or_else(|| laravel::abort_with(422, "An IP address or CIDR range is required"))?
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
                "Use status, activity, evidence, pause, resume, clear, ban, unban, or delete-captures",
            ));
        }
    }
    storage::put(SETTINGS, serde_json::to_vec(&settings)?).await?;
    console.line("Moderation settings saved; the running server applies them within five seconds.");
    Ok(())
}
