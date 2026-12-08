//! Opens many canvas sockets against a running server and reports traffic, latency and server cost as JSON.
//!
//! Run with `cargo run --release --example load -- --scenario heavy --connections 1000 --server target/release/dots`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app::services::wire;
use app::testing::inflate_batch;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Error = Box<dyn std::error::Error + Send + Sync>;
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const SIZE: u32 = 1000;
// The first byte of a server message, on `/ws/v4` and on the older `/ws/rgb-runs`.
const MESSAGE_TYPES: [&str; 6] = ["hello", "snapshot_part", "snapshot_end", "roster", "tick", "ack"];
const LEGACY_MESSAGE_TYPES: [&str; 6] = ["snapshot", "batch", "ack", "presence", "identity", "cursors"];
// Painters stay out of the last row, so nothing overwrites a probe pixel before it is broadcast.
const PROBE_ROW: u32 = SIZE - 1;
const OBSERVERS: usize = 8;
const USAGE: &str =
    "Usage: load [--scenario idle|cursors|light|heavy|crowd|frenzy|script] [--connections N] [--seconds N]
            [--url ws://127.0.0.1:8000/ws/v4] [--server PATH | --pid PID] [--seed N]

--server starts that binary with `serve` on the URL's port and stops it afterwards. It needs APP_KEY or .env.
--pid measures a server that is already running.";

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Idle,
    Cursors,
    Light,
    Heavy,
    Crowd,
    Frenzy,
    Script,
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Listener,
    Observer,
    Cursor,
    Probe,
    Thin,
    Wide,
    Smudge,
    Script,
}

impl Scenario {
    fn role(self, id: usize, connections: usize) -> Role {
        let painters = |percent: usize| (connections * percent / 100).max(1);
        let observers = OBSERVERS.min(connections.saturating_sub(2));
        match self {
            Self::Idle => Role::Listener,
            Self::Cursors => Role::Cursor,
            Self::Script if id == 0 => Role::Script,
            Self::Script => Role::Listener,
            Self::Light | Self::Heavy | Self::Crowd | Self::Frenzy if id == 0 => Role::Probe,
            Self::Light | Self::Heavy | Self::Crowd | Self::Frenzy if id <= observers => Role::Observer,
            Self::Crowd => Role::Thin,
            Self::Frenzy if id.is_multiple_of(2) => Role::Wide,
            Self::Frenzy => Role::Smudge,
            Self::Light if id <= observers + painters(1) => Role::Thin,
            Self::Heavy if id <= observers + painters(20) => {
                if id.is_multiple_of(2) {
                    Role::Wide
                } else {
                    Role::Smudge
                }
            }
            Self::Light | Self::Heavy => Role::Listener,
        }
    }
}

impl Role {
    fn period(self) -> Option<Duration> {
        match self {
            Self::Listener | Self::Observer => None,
            Self::Cursor => Some(Duration::from_millis(50)),
            Self::Probe => Some(Duration::from_millis(250)),
            // One animation frame, which is how often the browser sends a stroke.
            Self::Thin | Self::Wide | Self::Smudge => Some(Duration::from_millis(16)),
            Self::Script => Some(Duration::from_secs(3600)),
        }
    }
}

struct Config {
    /// A URL that ends in `/ws/rgb-runs` is spoken to in that older protocol.
    url: String,
    scenario: Scenario,
    connections: usize,
    seconds: u64,
    seed: u64,
}

impl Config {
    fn legacy(&self) -> bool {
        self.url.ends_with("/ws/rgb-runs")
    }
}

enum Server {
    None,
    Running(u32),
    Start(String),
}

#[derive(Default)]
struct Stats {
    measuring: AtomicBool,
    frames: [AtomicU64; 6],
    bytes: [AtomicU64; 6],
    upload_frames: AtomicU64,
    upload_bytes: AtomicU64,
    upload_pixels: AtomicU64,
    presence_frames: AtomicU64,
    presence_bytes: AtomicU64,
    resyncs: AtomicU64,
    closed: AtomicU64,
    probes_sent: AtomicU64,
    probes: Mutex<HashMap<u32, Instant>>,
    latencies: Mutex<Vec<Duration>>,
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        let mut mixed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        Self((mixed ^ (mixed >> 31)) | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn below(&mut self, limit: u64) -> u64 {
        (self.unit() * limit as f64) as u64
    }
}

struct Brush {
    rng: Rng,
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    color: u32,
    shades: [u32; 8],
    last: HashSet<u32>,
    sequence: u32,
    done: bool,
}

impl Brush {
    fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let angle = rng.unit() * std::f64::consts::TAU;
        Self {
            x: 40.0 + rng.unit() * 920.0,
            y: 40.0 + rng.unit() * 920.0,
            dx: angle.cos() * 8.0,
            dy: angle.sin() * 8.0,
            color: rng.below(1 << 24) as u32,
            shades: std::array::from_fn(|_| rng.below(1 << 24) as u32),
            last: HashSet::new(),
            sequence: 0,
            done: false,
            rng,
        }
    }

    /// Move one frame and return the pixels a browser would send for it.
    fn stroke(&mut self, role: Role) -> BTreeMap<u32, u32> {
        let (from_x, from_y) = (self.x, self.y);
        for (position, direction) in [(&mut self.x, &mut self.dx), (&mut self.y, &mut self.dy)] {
            *position += *direction;
            if !(40.0..960.0).contains(position) {
                *direction = -*direction;
                *position += 2.0 * *direction;
            }
        }

        let mut stamped = BTreeMap::new();
        for step in 1..=8 {
            let progress = f64::from(step) / 8.0;
            let x = (from_x + (self.x - from_x) * progress).round() as i32;
            let y = (from_y + (self.y - from_y) * progress).round() as i32;
            match role {
                Role::Thin => {
                    stamped.insert(y as u32 * SIZE + x as u32, self.color);
                }
                Role::Wide => {
                    for (dx, dy) in (-5..5).flat_map(|dy| (-5..5).map(move |dx| (dx, dy))) {
                        stamped.insert((y + dy) as u32 * SIZE + (x + dx) as u32, self.color);
                    }
                }
                _ => {
                    for (dx, dy) in (-15..15).flat_map(|dy| (-15..15).map(move |dx| (dx, dy))) {
                        if dx * dx + dy * dy < 225 && self.rng.unit() < 0.6 {
                            let shade = self.shades[self.rng.below(8) as usize];
                            stamped.insert((y + dy) as u32 * SIZE + (x + dx) as u32, shade);
                        }
                    }
                }
            }
        }

        // The browser skips pixels that already have the color, which is the overlap with the last frame.
        let fresh = match role {
            Role::Smudge => stamped.clone(),
            _ => stamped
                .iter()
                .filter(|(index, _)| !self.last.contains(index))
                .map(|(&index, &color)| (index, color))
                .collect(),
        };
        self.last = stamped.into_keys().collect();
        fresh
    }
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let (config, server) = arguments().map_err(|error| format!("{error}\n\n{USAGE}"))?;
    let (pid, _child) = match server {
        Server::None => (None, None),
        Server::Running(pid) => (Some(pid), None),
        Server::Start(path) => {
            let child = start_server(&path, &config.url).await?;
            (child.id(), Some(child))
        }
    };
    println!("{:#}", run(Arc::new(config), pid).await?);
    Ok(())
}

fn arguments() -> Result<(Config, Server), Error> {
    let mut config = Config {
        url: "ws://127.0.0.1:8000/ws/v4".into(),
        scenario: Scenario::Idle,
        connections: 100,
        seconds: 60,
        seed: 1,
    };
    let mut server = Server::None;
    let mut arguments = std::env::args().skip(1);
    while let Some(flag) = arguments.next() {
        let value = arguments.next().ok_or(format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--url" => config.url = value,
            "--scenario" => {
                config.scenario = match value.as_str() {
                    "idle" => Scenario::Idle,
                    "cursors" => Scenario::Cursors,
                    "light" => Scenario::Light,
                    "heavy" => Scenario::Heavy,
                    "crowd" => Scenario::Crowd,
                    "frenzy" => Scenario::Frenzy,
                    "script" => Scenario::Script,
                    _ => return Err(format!("Unknown scenario {value}").into()),
                }
            }
            "--connections" => config.connections = value.parse()?,
            "--seconds" => config.seconds = value.parse()?,
            "--seed" => config.seed = value.parse()?,
            "--pid" => server = Server::Running(value.parse()?),
            "--server" => server = Server::Start(value),
            _ => return Err(format!("Unknown option {flag}").into()),
        }
    }
    if matches!(
        config.scenario,
        Scenario::Light | Scenario::Heavy | Scenario::Crowd | Scenario::Frenzy
    ) && config.connections < 3
    {
        return Err("Painting scenarios need at least 3 connections".into());
    }
    Ok((config, server))
}

async fn start_server(path: &str, url: &str) -> Result<tokio::process::Child, Error> {
    let uri: tungstenite::http::Uri = url.parse()?;
    let (host, port) = (uri.host().ok_or("The URL has no host")?, uri.port_u16().unwrap_or(80));
    if std::env::var_os("APP_KEY").is_none() && !std::path::Path::new(".env").exists() {
        return Err("The server needs an app key: set APP_KEY or create .env as the README describes".into());
    }
    let child = tokio::process::Command::new(path)
        .args(["serve", "--host", host, "--port", &port.to_string()])
        // The server rejects requests whose Host differs from the app URL.
        .env("APP_URL", format!("http://{host}:{port}"))
        .env("LOG_LEVEL", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    for _ in 0..100 {
        if TcpStream::connect((host, port)).await.is_ok() {
            // Boot work such as the first history capture would otherwise count as load.
            tokio::time::sleep(Duration::from_secs(3)).await;
            return Ok(child);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("The server did not start listening within 10 seconds".into())
}

async fn run(config: Arc<Config>, pid: Option<u32>) -> Result<Value, Error> {
    let stats = Arc::new(Stats::default());
    let before = usage(pid).await?;
    let (ready, mut readiness) = mpsc::unbounded_channel();
    let (start, started) = watch::channel(false);
    // macOS queues at most 128 pending connections, so a larger wave would be dropped and retried.
    let connecting = Arc::new(Semaphore::new(64));
    let mut clients = JoinSet::new();
    for id in 0..config.connections {
        clients.spawn(client(
            id,
            config.clone(),
            stats.clone(),
            connecting.clone(),
            ready.clone(),
            started.clone(),
        ));
    }
    drop(ready);

    let mut connected = 0;
    for _ in 0..config.connections {
        match tokio::time::timeout(Duration::from_secs(300), readiness.recv()).await {
            Ok(Some(true)) => connected += 1,
            Ok(Some(false)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    if connected == 0 {
        return Err(format!("No connection reached {}", config.url).into());
    }
    // The roster broadcasts that follow the last joins must not count as load.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let connected_usage = usage(pid).await?;
    stats.measuring.store(true, Relaxed);
    let measured = Instant::now();
    start.send(true)?;
    tokio::time::sleep(Duration::from_secs(config.seconds)).await;
    stats.measuring.store(false, Relaxed);
    let seconds = measured.elapsed().as_secs_f64();
    let end_usage = usage(pid).await?;
    clients.shutdown().await;

    let per_client_second = |count: u64| count as f64 / (connected as f64 * seconds);
    let mut received = serde_json::Map::new();
    let (mut frames, mut bytes) = (0, 0);
    let names = if config.legacy() {
        LEGACY_MESSAGE_TYPES
    } else {
        MESSAGE_TYPES
    };
    for (index, name) in names.iter().enumerate() {
        let (type_frames, type_bytes) = (stats.frames[index].load(Relaxed), stats.bytes[index].load(Relaxed));
        frames += type_frames;
        bytes += type_bytes;
        received.insert(
            (*name).into(),
            json!({
                "frames": type_frames,
                "bytes": type_bytes,
                "bytes_per_client_per_second": per_client_second(type_bytes),
            }),
        );
    }
    let upload_pixels = stats.upload_pixels.load(Relaxed);
    let upload_bytes = stats.upload_bytes.load(Relaxed);

    let mut latencies = std::mem::take(&mut *stats.latencies.lock().map_err(|_| "A client panicked")?);
    latencies.sort_unstable();
    let milliseconds = |duration: &Duration| duration.as_secs_f64() * 1000.0;
    let percentile =
        |percent: usize| latencies.get((latencies.len() * percent / 100).min(latencies.len().saturating_sub(1)));
    let observers = (0..config.connections)
        .filter(|&id| config.scenario.role(id, config.connections) == Role::Observer)
        .count() as u64;
    let expected = stats.probes_sent.load(Relaxed) * observers;

    Ok(json!({
        "connections": {
            "requested": config.connections,
            "connected": connected,
            "closed_while_measuring": stats.closed.load(Relaxed),
            "resyncs": stats.resyncs.load(Relaxed),
        },
        "seconds": seconds,
        "received": {
            "by_type": received,
            "frames_per_client_per_second": per_client_second(frames),
            "bytes_per_client_per_second": per_client_second(bytes),
        },
        "sent": {
            "upload_frames": stats.upload_frames.load(Relaxed),
            "upload_bytes": upload_bytes,
            "upload_pixels": upload_pixels,
            "upload_bytes_per_pixel": (upload_pixels > 0).then(|| upload_bytes as f64 / upload_pixels as f64),
            "presence_frames": stats.presence_frames.load(Relaxed),
            "presence_bytes": stats.presence_bytes.load(Relaxed),
        },
        "latency_ms": (expected > 0).then(|| json!({
            "samples": latencies.len(),
            "lost": expected.saturating_sub(latencies.len() as u64),
            "p50": percentile(50).map(milliseconds),
            "p99": percentile(99).map(milliseconds),
            "max": latencies.last().map(milliseconds),
        })),
        "server": match (before, connected_usage, end_usage) {
            (Some(before), Some(connected_usage), Some(end)) => json!({
                "rss_before_kb": before.rss_kb,
                "rss_connected_kb": connected_usage.rss_kb,
                "rss_end_kb": end.rss_kb,
                "kb_per_connection": (connected_usage.rss_kb as f64 - before.rss_kb as f64) / connected as f64,
                "cpu_seconds": end.cpu_seconds - connected_usage.cpu_seconds,
            }),
            _ => Value::Null,
        },
    }))
}

struct Usage {
    rss_kb: u64,
    cpu_seconds: f64,
}

async fn usage(pid: Option<u32>) -> Result<Option<Usage>, Error> {
    let Some(pid) = pid else { return Ok(None) };
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        // After the command name, which may hold spaces, user and system time are fields 12 and 13, in 10 ms ticks.
        let fields: Vec<&str> = stat
            .rsplit_once(')')
            .map_or("", |(_, rest)| rest)
            .split_whitespace()
            .collect();
        let ticks = |index: usize| fields.get(index).and_then(|value| value.parse::<u64>().ok());
        let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
        let rss = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:")?.split_whitespace().next()?.parse().ok());
        let (Some(user), Some(system), Some(rss_kb)) = (ticks(11), ticks(12), rss) else {
            return Err(format!("Could not read the usage of process {pid}").into());
        };
        return Ok(Some(Usage {
            rss_kb,
            cpu_seconds: (user + system) as f64 / 100.0,
        }));
    }
    let output = tokio::process::Command::new("ps")
        .args(["-o", "rss=,time=", "-p", &pid.to_string()])
        .output()
        .await?;
    let text = String::from_utf8(output.stdout)?;
    let mut fields = text.split_whitespace();
    let (Some(rss), Some(time)) = (fields.next(), fields.next()) else {
        return Err(format!("Process {pid} is not running").into());
    };
    // macOS prints `minutes:seconds.hundredths`.
    let mut cpu_seconds = 0.0;
    for part in time.split(':') {
        cpu_seconds = cpu_seconds * 60.0 + part.parse::<f64>()?;
    }
    Ok(Some(Usage {
        rss_kb: rss.parse()?,
        cpu_seconds,
    }))
}

async fn client(
    id: usize,
    config: Arc<Config>,
    stats: Arc<Stats>,
    connecting: Arc<Semaphore>,
    ready: mpsc::UnboundedSender<bool>,
    mut started: watch::Receiver<bool>,
) {
    let role = config.scenario.role(id, config.connections);
    let mut permit = connecting.acquire_owned().await.ok();
    let mut socket = match connect(&config.url).await {
        Ok(socket) => socket,
        Err(error) => {
            if id == 0 {
                eprintln!("Connection 0 failed: {error}");
            }
            let _ = ready.send(false);
            return;
        }
    };

    let mut brush = Brush::new(config.seed ^ (id as u64) << 20);
    let period = role.period();
    // A random phase keeps clients from sending in the same instant; the script sends once, right away.
    let phase = match period {
        Some(period) if role != Role::Script => period.mul_f64(brush.rng.unit()),
        _ => Duration::ZERO,
    };
    let mut ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + phase,
        period.unwrap_or(Duration::from_secs(3600)),
    );
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let legacy = config.legacy();
    let (mut visitor, mut synced, mut active) = (0, false, false);
    loop {
        tokio::select! {
            message = socket.next() => {
                let Some(Ok(message)) = message else { break };
                let Message::Binary(bytes) = message else { continue };
                let Some(&kind) = bytes.first() else { continue };
                if stats.measuring.load(Relaxed) && let Some(frames) = stats.frames.get(usize::from(kind)) {
                    frames.fetch_add(1, Relaxed);
                    stats.bytes[usize::from(kind)].fetch_add(bytes.len() as u64, Relaxed);
                }
                let board = match (legacy, kind) {
                    (true, 1) | (false, wire::TICK) if role == Role::Observer => {
                        observe(&stats, &bytes, legacy);
                        false
                    }
                    (true, 4) if bytes.len() == 5 => {
                        visitor = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
                        false
                    }
                    (false, wire::HELLO) => {
                        visitor = wire::Reader::new(&bytes[1..]).varint().unwrap_or_default() as u32;
                        false
                    }
                    (true, 0) | (false, wire::SNAPSHOT_END) => true,
                    _ => false,
                };
                if board && synced {
                    stats.resyncs.fetch_add(1, Relaxed);
                } else if board {
                    synced = true;
                    permit.take();
                    let _ = ready.send(true);
                }
            }
            changed = started.changed(), if !active => {
                if changed.is_err() { return; }
                active = true;
            }
            _ = ticker.tick(), if active && period.is_some() => {
                if act(&mut socket, role, &mut brush, visitor, &stats, legacy).await.is_err() { break; }
            }
        }
    }
    if !synced {
        let _ = ready.send(false);
    } else if stats.measuring.load(Relaxed) {
        stats.closed.fetch_add(1, Relaxed);
    }
}

async fn connect(url: &str) -> Result<Socket, Error> {
    let mut request = url.into_client_request()?;
    let authority = request.uri().authority().ok_or("The URL has no host")?.clone();
    // The server only accepts sockets whose Origin matches the Host header.
    request
        .headers_mut()
        .insert("Origin", format!("http://{authority}").parse()?);
    Ok(tokio_tungstenite::connect_async(request).await?.0)
}

fn observe(stats: &Stats, batch: &[u8], legacy: bool) {
    let now = Instant::now();
    let pixels = if legacy {
        inflate_batch(batch)
    } else {
        let tick = wire::read_tick(batch).expect("The server sent an invalid tick");
        tick.pixels
            .into_iter()
            .map(|(index, color)| (index as usize, color))
            .collect()
    };
    for (index, color) in pixels {
        if index as u32 / SIZE != PROBE_ROW {
            continue;
        }
        let color = u32::from_be_bytes([0, color[0], color[1], color[2]]);
        let sent = stats.probes.lock().ok().and_then(|probes| probes.get(&color).copied());
        if let (Some(sent), Ok(mut latencies)) = (sent, stats.latencies.lock()) {
            latencies.push(now - sent);
        }
    }
}

async fn act(
    socket: &mut Socket,
    role: Role,
    brush: &mut Brush,
    visitor: u32,
    stats: &Stats,
    legacy: bool,
) -> Result<(), tungstenite::Error> {
    let measuring = stats.measuring.load(Relaxed);
    let pixels: Vec<(u32, u32)> = match role {
        Role::Cursor => {
            brush.stroke(Role::Thin);
            Vec::new()
        }
        Role::Probe => {
            brush.sequence += 1;
            if measuring {
                stats.probes_sent.fetch_add(1, Relaxed);
                if let Ok(mut probes) = stats.probes.lock() {
                    probes.insert(brush.sequence, Instant::now());
                }
            }
            vec![(PROBE_ROW * SIZE + brush.sequence % SIZE, brush.sequence)]
        }
        Role::Script if brush.done => Vec::new(),
        Role::Script => {
            brush.done = true;
            vec![(197_123, 0x12abef), (257, 0x00ff01), (258, 0x090807)]
        }
        _ => brush.stroke(role).into_iter().collect(),
    };

    let mut pixels = pixels;
    pixels.sort_unstable();
    for batch in pixels.chunks(1024) {
        let bytes = if legacy {
            let mut bytes = Vec::with_capacity(batch.len() * 6);
            for &(index, color) in batch {
                bytes.extend_from_slice(&index.to_le_bytes()[..3]);
                bytes.extend_from_slice(&color.to_be_bytes()[1..]);
            }
            bytes
        } else {
            let batch: Vec<wire::Pixel> = batch
                .iter()
                .map(|&(index, color)| {
                    let [_, red, green, blue] = color.to_be_bytes();
                    (index, [red, green, blue])
                })
                .collect();
            let mut bytes = vec![wire::PIXELS];
            wire::write_pixels(&mut bytes, &batch);
            bytes
        };
        if measuring {
            stats.upload_frames.fetch_add(1, Relaxed);
            stats.upload_bytes.fetch_add(bytes.len() as u64, Relaxed);
            stats.upload_pixels.fetch_add(batch.len() as u64, Relaxed);
        }
        socket.feed(Message::Binary(bytes.into())).await?;
    }
    if !matches!(role, Role::Probe | Role::Script) {
        let presence = if legacy {
            // The server's own name and default color, so a cursor move never resends the whole roster.
            let presence = json!({
                "name": format!("Player {visitor}"),
                "x": brush.x as u32,
                "y": brush.y as u32,
                "color": 0xe50000,
            });
            Message::Text(presence.to_string().into())
        } else {
            let [low, middle, high, _] = (brush.x as u32 | (brush.y as u32) << 10).to_le_bytes();
            Message::Binary(vec![wire::CURSOR, low, middle, high].into())
        };
        if measuring {
            stats.presence_frames.fetch_add(1, Relaxed);
            stats.presence_bytes.fetch_add(presence.len() as u64, Relaxed);
        }
        socket.feed(presence).await?;
    }
    socket.flush().await
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::SocketAddr;

    use app::services::canvas::Canvas;
    use laravel::testing::prelude::*;

    use super::*;

    #[laravel::test]
    async fn counts_match_the_sizes_computed_by_hand_for_a_known_script(app: Application) -> laravel::Result<()> {
        app.boot().await?;
        let canvas = app.resolve::<Canvas>().await;
        let resetting = app.resolve::<Canvas>().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let router = app.into_router();
        let server = tokio::spawn(async move {
            axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await
        });
        // Tests have no ticks, so this stands in for the server's 25 ms flush.
        let flushing = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(25)).await;
                canvas.flush().await;
            }
        });

        let script = async |path: &str| {
            let config = Config {
                url: format!("ws://{address}{path}"),
                scenario: Scenario::Script,
                connections: 2,
                seconds: 1,
                seed: 1,
            };
            run(Arc::new(config), None).await.unwrap()
        };
        let report = script("/ws/v4").await;
        // The second run only broadcasts pixels that change again.
        resetting
            .place(&[1, 1, 0, 255, 255, 255, 2, 1, 0, 255, 255, 255, 3, 2, 3, 255, 255, 255])
            .await?;
        let legacy = script("/ws/rgb-runs").await;
        server.abort();
        flushing.abort();

        // Three colors with one run each. A color's first run is the distance from the previous color's first run.
        let tick = [
            4, 0, 3, 0, 0, // tick, no flags, three changed pixels, no roster changes, no cursors
            3, // colors
            0, 255, 1, 1, 0x81, 0x02, 0, // one run at 257, one pixel long
            9, 8, 7, 1, 1, 0, // one run 1 further, at 258
            0x12, 0xab, 0xef, 1, 0x81, 0x82, 0x0c, 0, // one run 196,865 further, at 197,123
        ];
        assert_eq!(report["connections"]["connected"], 2);
        assert_eq!(report["sent"]["upload_bytes"], tick.len() - 4);
        assert_eq!(report["sent"]["upload_pixels"], 3);
        assert_eq!(report["sent"]["presence_frames"], 0);
        let received = &report["received"]["by_type"];
        assert_eq!(received["tick"]["frames"], 2);
        assert_eq!(received["tick"]["bytes"], 2 * tick.len());
        // The sender also gets a two-byte ack for its one upload.
        assert_eq!(received["ack"]["bytes"], 2);
        for kind in ["hello", "snapshot_part", "snapshot_end", "roster"] {
            assert_eq!(received[kind]["frames"], 0);
        }

        // On `/ws/rgb-runs`, pixels 257 and 258 form one run after a gap of 257, then 197,123 follows a gap of 196,864.
        let runs = [
            0x81, 0x02, 2, 0, 255, 1, 9, 8, 7, // gap 257, length 2, two colors
            0x80, 0x82, 0x0c, 1, 0x12, 0xab, 0xef, // gap 196,864, length 1, one color
        ];
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&runs)?;
        let batch = 1 + encoder.finish()?.len();
        assert_eq!(legacy["sent"]["upload_bytes"], 18);
        let received = &legacy["received"]["by_type"];
        assert_eq!(received["batch"]["frames"], 2);
        assert_eq!(received["batch"]["bytes"], 2 * batch);
        // Both clients get the nine-byte change counter, and the sender gets a one-byte ack.
        assert_eq!(received["cursors"]["bytes"], 18);
        assert_eq!(received["ack"]["bytes"], 1);
        Ok(())
    }
}
