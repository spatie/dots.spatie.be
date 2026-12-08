use std::{fmt::Write, process::Stdio};

use futures_util::TryStreamExt;
use laravel::{config::filesystems::LocalDisk, storage, time::Timestamp};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::Mutex,
};

use super::canvas::{Canvas, SIZE};

const SEGMENT_SECONDS: i64 = 600;
const PLAYBACK_FPS: u32 = 30;
// Version 1 listed 4:4:4 segments, which Firefox can't play; `upgrade` re-encodes them into this one.
const INDEX: &str = "timelapse/index-v2.json";
// Stretches removed by moderation, as inclusive `[from, to]` seconds; overlapping segments are dropped.
const CUTS: &str = "timelapse/cuts.json";
const PATH_FORMAT: &str = "timelapse/%Y-%m-%d/%H-%M-%S.mp4";
// Two days of segments keeps playlists small however long the archive grows.
const PLAYLIST_SEGMENTS: usize = 2 * 144;

pub struct CanvasTimelapse {
    state: Mutex<State>,
}

struct State {
    recording: Option<Recording>,
    unsaved: Vec<(i64, u32)>,
    paused_until: i64,
    segments: Vec<Segment>,
    cuts: Vec<(i64, i64)>,
    index_dirty: bool,
}

struct Recording {
    started_at: i64,
    frames: u32,
    encoder: Child,
}

/// A saved segment: its start time, frame count (one per second), and the byte lengths of its
/// initialization section and whole file, stored as a JSON array to keep the index small.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Segment(i64, u32, u64, u64);

impl CanvasTimelapse {
    pub async fn load() -> laravel::Result<Self> {
        let segments = stored_segments().await?;
        let cuts = stored_cuts().await?;
        Ok(Self {
            state: Mutex::new(State {
                recording: None,
                unsaved: Vec::new(),
                paused_until: 0,
                segments,
                cuts,
                index_dirty: false,
            }),
        })
    }

    /// Adds the current board as one frame, after saving the previous segment once its 10 minutes end.
    pub async fn record(&self, canvas: &Canvas) -> laravel::Result<()> {
        let now = laravel::now().timestamp().as_second();
        let mut guard = self.state.lock().await;
        let state = &mut *guard;
        let saved = if state
            .recording
            .as_ref()
            .is_some_and(|recording| recording.started_at / SEGMENT_SECONDS != now / SEGMENT_SECONDS)
        {
            state.finish().await
        } else {
            Ok(())
        };
        if now < state.paused_until {
            return saved;
        }

        let recording = match &mut state.recording {
            Some(recording) => recording,
            recording @ None => match start(now) {
                Ok(started) => recording.insert(started),
                Err(error) => {
                    // Without FFmpeg, report once per segment instead of every second.
                    state.paused_until = (now / SEGMENT_SECONDS + 1) * SEGMENT_SECONDS;
                    return Err(error);
                }
            },
        };
        let pixels = canvas.pixels().await;
        if let Some(frames) = recording.encoder.stdin.as_mut() {
            if let Err(error) = frames.write_all(&pixels).await {
                // Keep the segment: FFmpeg may have stopped on a signal and still saved its frames.
                recording.encoder.stdin = None;
                return Err(error.into());
            }
            recording.frames += 1;
        }
        saved
    }

    /// Re-encodes and indexes segment files the index doesn't list: 4:4:4 files from before
    /// version 2, and segments a server that a deploy replaced saved after this one loaded.
    pub async fn upgrade(&self) -> laravel::Result<()> {
        let known = {
            let mut state = self.state.lock().await;
            for segment in stored_segments().await? {
                state.add(segment);
            }
            state.segments.iter().map(|segment| segment.0).collect::<Vec<_>>()
        };
        // Leaves recent files to the server that is still saving and indexing them.
        let settled = laravel::now().timestamp().as_second() - 2 * SEGMENT_SECONDS;
        let mut files: Vec<(i64, String)> = storage::all_files("timelapse")?
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .filter_map(|path| Some((started_at(&path)?, path)))
            .filter(|&(at, _)| at < settled && known.binary_search(&at).is_err())
            .collect();
        files.sort();

        let temp = storage::build(LocalDisk::new(std::env::temp_dir()))?;
        for (started_at, path) in files {
            let (source, output) = (format!("source-{}", file_name(started_at)), file_name(started_at));
            storage::default_disk()?.copy_to_disk_as(&temp, &path, &source).await?;
            let transcoded = encode(
                Command::new("ffmpeg")
                    .args(["-loglevel", "error", "-y", "-threads", "1", "-i"])
                    .arg(std::env::temp_dir().join(&source)),
            )
            .args(["-progress", "pipe:1", "-nostats"])
            .arg(std::env::temp_dir().join(&output))
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await;
            temp.delete(&source).await?;
            let transcoded = transcoded?;
            let frames = String::from_utf8_lossy(&transcoded.stdout)
                .lines()
                .filter_map(|line| line.strip_prefix("frame=")?.trim().parse::<u32>().ok())
                .next_back()
                .filter(|&frames| transcoded.status.success() && frames > 0);
            let Some(frames) = frames else {
                let _ = temp.delete(&output).await;
                tracing::error!(started_at, "FFmpeg failed to re-encode a timelapse segment");
                continue;
            };
            if overlaps_cut(&self.state.lock().await.cuts, started_at, frames) {
                temp.delete(&output).await?;
                storage::delete(&path).await?;
                continue;
            }
            let (init, size) = inspect(&output).await?;
            temp.move_to_disk_as(&storage::default_disk()?, &output, &path).await?;
            let mut state = self.state.lock().await;
            state.add(Segment(started_at, frames, init, size));
            state.write_index().await?;
            tracing::info!(started_at, frames, "Re-encoded canvas timelapse segment");
        }
        Ok(())
    }

    /// Removes `[from, to]` from the timelapse: deletes the saved segments that overlap it, and
    /// drops the segment being recorded and any later file that overlaps it.
    pub async fn cut(&self, from: i64, to: i64) -> laravel::Result<()> {
        let mut state = self.state.lock().await;
        state.cuts = stored_cuts().await?;
        // A stretch that is still flagged grows each minute, so its cut is replaced, not repeated.
        state.cuts.retain(|cut| cut.0 != from);
        state.cuts.push((from, to));
        storage::put(CUTS, serde_json::to_vec(&state.cuts)?).await?;
        state.write_index().await
    }

    /// Saves the segment recorded so far, such as before the server stops.
    pub async fn finish(&self) -> laravel::Result<()> {
        self.state.lock().await.finish().await
    }

    /// The stretches of time the saved stream covers, joining segments that follow each other
    /// within a minute, so only real interruptions such as restarts show up as gaps.
    pub async fn spans(&self) -> Vec<(i64, i64)> {
        let state = self.state.lock().await;
        let mut spans: Vec<(i64, i64)> = Vec::new();
        for &Segment(started_at, frames, ..) in &state.segments {
            let ends_at = started_at + i64::from(frames);
            match spans.last_mut() {
                Some(span) if started_at - span.1 <= 60 => span.1 = ends_at,
                _ => spans.push((started_at, ends_at)),
            }
        }
        spans
    }

    /// An HLS playlist of the stream so far, starting at the segment that shows `from`. It is
    /// closed, so native players can seek it; each new request includes newly saved segments.
    pub async fn playlist(&self, from: i64) -> laravel::Result<String> {
        let state = self.state.lock().await;
        let start = state
            .segments
            .partition_point(|segment| segment.0 + i64::from(segment.1) <= from);
        let end = state.segments.len().min(start + PLAYLIST_SEGMENTS);
        if start == end {
            return Err(laravel::abort(404));
        }

        // Players that support it start at `from` instead of the segment's start.
        let offset = (from - state.segments[start].0).max(0) as f64 / f64::from(PLAYBACK_FPS);
        // Older segments are longer, so the target follows the longest one listed.
        let target = state.segments[start..end]
            .iter()
            .map(|segment| segment.1.div_ceil(PLAYBACK_FPS))
            .max()
            .unwrap_or(1);
        let mut playlist = format!(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:{start}\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXT-X-START:TIME-OFFSET={offset:.3},PRECISE=YES\n"
        );
        for (index, &Segment(started_at, frames, init, size)) in state.segments[start..end].iter().enumerate() {
            let uri = format!("/history/timelapse/v2/segments/{started_at}");
            // Each segment comes from its own encoder, with its own initialization and timestamps.
            if index > 0 {
                playlist.push_str("#EXT-X-DISCONTINUITY\n");
            }
            writeln!(
                playlist,
                "#EXT-X-PROGRAM-DATE-TIME:{}\n#EXT-X-MAP:URI=\"{uri}\",BYTERANGE=\"{init}@0\"\n#EXTINF:{:.3},\n#EXT-X-BYTERANGE:{}@{init}\n{uri}",
                Timestamp::from_second(started_at)?,
                f64::from(frames) / f64::from(PLAYBACK_FPS),
                size - init,
            )?;
        }
        playlist.push_str("#EXT-X-ENDLIST\n");
        Ok(playlist)
    }

    pub async fn segment(&self, started_at: i64) -> laravel::Result<storage::FileResponse> {
        if self
            .state
            .lock()
            .await
            .segments
            .binary_search_by_key(&started_at, |segment| segment.0)
            .is_err()
        {
            return Err(laravel::abort(404));
        }
        Ok(storage::response(&storage_path(started_at)?)?.content_type("video/mp4"))
    }
}

impl State {
    async fn finish(&mut self) -> laravel::Result<()> {
        if let Some(mut recording) = self.recording.take() {
            drop(recording.encoder.stdin.take());
            let status = recording.encoder.wait().await?;
            // FFmpeg exits with 255 after a stop signal, once it has finished the file.
            if (status.success() || status.code() == Some(255)) && recording.frames > 0 {
                self.unsaved.push((recording.started_at, recording.frames));
            } else {
                tracing::error!(started_at = recording.started_at, %status, "FFmpeg failed to finish a timelapse segment");
                let _ = tokio::fs::remove_file(std::env::temp_dir().join(file_name(recording.started_at))).await;
            }
        }

        while let Some(&(started_at, frames)) = self.unsaved.first() {
            if overlaps_cut(&self.cuts, started_at, frames) {
                let _ = tokio::fs::remove_file(std::env::temp_dir().join(file_name(started_at))).await;
                self.unsaved.remove(0);
                continue;
            }
            let (init, size) = inspect(&file_name(started_at)).await?;
            // Streams the file instead of holding a busy segment's megabytes in memory.
            storage::build(LocalDisk::new(std::env::temp_dir()))?
                .move_to_disk_as(
                    &storage::default_disk()?,
                    &file_name(started_at),
                    &storage_path(started_at)?,
                )
                .await?;
            self.unsaved.remove(0);
            self.add(Segment(started_at, frames, init, size));
            self.index_dirty = true;
            tracing::info!(started_at, frames, "Saved canvas timelapse segment");
        }
        if self.index_dirty {
            self.write_index().await?;
        }
        Ok(())
    }

    fn add(&mut self, segment: Segment) {
        if overlaps_cut(&self.cuts, segment.0, segment.1) {
            return;
        }
        if let Err(at) = self.segments.binary_search_by_key(&segment.0, |segment| segment.0) {
            self.segments.insert(at, segment);
        }
    }

    /// Writes the index, keeping segments other servers saved, such as the one a deploy replaces
    /// while both run.
    async fn write_index(&mut self) -> laravel::Result<()> {
        self.cuts = stored_cuts().await?;
        for segment in stored_segments().await? {
            self.add(segment);
        }
        let mut removed = Vec::new();
        let cuts = &self.cuts;
        self.segments.retain(|&Segment(started_at, frames, ..)| {
            let cut = overlaps_cut(cuts, started_at, frames);
            if cut {
                removed.push(started_at);
            }
            !cut
        });
        for started_at in removed {
            match storage::delete(&storage_path(started_at)?).await {
                Ok(()) => {}
                Err(error) if error.is::<storage::NotFound>() => {}
                Err(error) => return Err(error),
            }
        }
        storage::put(INDEX, serde_json::to_vec(&self.segments)?).await?;
        self.index_dirty = false;
        Ok(())
    }
}

fn overlaps_cut(cuts: &[(i64, i64)], started_at: i64, frames: u32) -> bool {
    cuts.iter()
        .any(|&(from, to)| started_at <= to && started_at + i64::from(frames) > from)
}

async fn stored_cuts() -> laravel::Result<Vec<(i64, i64)>> {
    match storage::json::<Vec<(i64, i64)>>(CUTS).await {
        Ok(cuts) => Ok(cuts),
        Err(error) if error.is::<storage::NotFound>() => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

async fn stored_segments() -> laravel::Result<Vec<Segment>> {
    match storage::json::<Vec<Segment>>(INDEX).await {
        Ok(segments) => Ok(segments),
        Err(error) if error.is::<storage::NotFound>() => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// The initialization length and size of a finished segment in the temporary directory.
async fn inspect(name: &str) -> laravel::Result<(u64, u64)> {
    let file = std::env::temp_dir().join(name);
    let size = tokio::fs::metadata(&file).await?.len();
    let mut header = Vec::new();
    tokio::fs::File::open(&file)
        .await?
        .take(64 * 1024)
        .read_to_end(&mut header)
        .await?;
    let init = init_length(&header).ok_or_else(|| laravel::abort_with(500, "Timelapse segment has no moov box"))?;
    Ok((init, size))
}

/// The end of the `moov` box, which closes a fragmented MP4's initialization section.
fn init_length(header: &[u8]) -> Option<u64> {
    let mut at = 0;
    while let Some(box_header) = header.get(at..at + 8) {
        let size = u32::from_be_bytes(box_header[..4].try_into().ok()?) as usize;
        if size < 8 {
            return None;
        }
        at += size;
        if &box_header[4..] == b"moov" {
            return Some(at as u64);
        }
    }
    None
}

fn start(started_at: i64) -> laravel::Result<Recording> {
    let size = format!("{SIZE}x{SIZE}");
    let mut command = Command::new("ffmpeg");
    command
        .args([
            "-loglevel",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-s",
            &size,
        ])
        .args(["-r", &PLAYBACK_FPS.to_string(), "-i", "-"]);
    let encoder = encode(&mut command)
        .arg(std::env::temp_dir().join(file_name(started_at)))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    Ok(Recording {
        started_at,
        frames: 0,
        encoder,
    })
}

/// Adds the output options every segment shares.
fn encode(command: &mut Command) -> &mut Command {
    command
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-tune",
            "zerolatency",
            "-crf",
            "20",
        ])
        // 4:2:0 plays in every browser, Firefox included; a keyframe every 10 minutes lets
        // players start at any capture without decoding long stretches first.
        .args(["-pix_fmt", "yuv420p", "-g", "600", "-threads", "1"])
        // Fragmented MP4, so HLS players stream each segment as part of one timeline.
        .args(["-movflags", "+frag_keyframe+empty_moov+default_base_moof"])
}

/// The start time in a segment's storage path, such as `timelapse/2026-12-07/13-30-00.mp4`.
fn started_at(path: &str) -> Option<i64> {
    let (date, time) = path.strip_prefix("timelapse/")?.strip_suffix(".mp4")?.split_once('/')?;
    let at = format!("{date}T{}Z", time.replace('-', ":"))
        .parse::<Timestamp>()
        .ok()?;
    Some(at.as_second())
}

fn file_name(started_at: i64) -> String {
    format!("dots-timelapse-{}-{started_at}.mp4", std::process::id())
}

fn storage_path(started_at: i64) -> laravel::Result<String> {
    Ok(Timestamp::from_second(started_at)?.strftime(PATH_FORMAT).to_string())
}
