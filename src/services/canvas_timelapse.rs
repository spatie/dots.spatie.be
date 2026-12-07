use std::{path::PathBuf, process::Stdio};

use laravel::{
    storage,
    stream::TryStreamExt,
    time::{Timestamp, ToSpan, civil, tz::TimeZone},
};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, Command},
    sync::Mutex,
};

use super::canvas::{Canvas, SIZE};

const SEGMENT_SECONDS: i64 = 3600;
const DIRECTORY: &str = "timelapse";
const PATH_FORMAT: &str = "%Y-%m-%d/%H-%M-%S.mp4";

#[derive(Default)]
pub struct CanvasTimelapse {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    segment: Option<Segment>,
    unsaved: Vec<i64>,
    paused_until: i64,
}

struct Segment {
    started_at: i64,
    encoder: Child,
}

impl CanvasTimelapse {
    /// Adds the current board as one frame of this hour's video, after saving any finished hour.
    pub async fn record(&self, canvas: &Canvas) -> laravel::Result<()> {
        let now = laravel::now().timestamp().as_second();
        let mut guard = self.state.lock().await;
        let state = &mut *guard;
        let saved = if state
            .segment
            .as_ref()
            .is_some_and(|segment| segment.started_at / SEGMENT_SECONDS != now / SEGMENT_SECONDS)
        {
            state.finish().await
        } else {
            Ok(())
        };
        if now < state.paused_until {
            return saved;
        }

        let segment = match &mut state.segment {
            Some(segment) => segment,
            segment @ None => match start(now) {
                Ok(started) => segment.insert(started),
                Err(error) => {
                    // Without FFmpeg, report once an hour instead of every second.
                    state.paused_until = (now / SEGMENT_SECONDS + 1) * SEGMENT_SECONDS;
                    return Err(error);
                }
            },
        };
        let pixels = canvas.pixels().await;
        if let Some(frames) = segment.encoder.stdin.as_mut()
            && let Err(error) = frames.write_all(&pixels).await
        {
            // Keep the segment: FFmpeg may have stopped on a signal and still saved its frames.
            segment.encoder.stdin = None;
            return Err(error.into());
        }
        saved
    }

    /// Saves the video recorded so far, such as before the server stops.
    pub async fn finish(&self) -> laravel::Result<()> {
        self.state.lock().await.finish().await
    }

    /// Lists the UTC days that have videos, newest first.
    pub async fn days(&self) -> laravel::Result<Vec<String>> {
        let mut days: Vec<String> = match storage::directories(DIRECTORY) {
            Ok(directories) => directories.try_collect().await?,
            Err(error) if error.is::<storage::NotFound>() => Vec::new(),
            Err(error) => return Err(error),
        };
        days.retain_mut(|path| match path.strip_prefix(&format!("{DIRECTORY}/")) {
            Some(day) if day.parse::<civil::Date>().is_ok() => {
                *path = day.to_owned();
                true
            }
            _ => false,
        });
        days.sort_unstable_by(|a, b| b.cmp(a));
        Ok(days)
    }

    /// Lists the start times of a day's videos, oldest first.
    pub async fn videos(&self, day: civil::Date) -> laravel::Result<Vec<i64>> {
        let files: Vec<String> = storage::files(&format!("{DIRECTORY}/{day}"))?.try_collect().await?;
        let mut videos: Vec<i64> = files
            .iter()
            .filter_map(|path| path.strip_prefix(&format!("{DIRECTORY}/")))
            .filter_map(|path| civil::DateTime::strptime(PATH_FORMAT, path).ok())
            .filter_map(|time| time.to_zoned_datetime(TimeZone::UTC).ok())
            .map(|time| time.timestamp().as_second())
            .collect();
        videos.sort_unstable();
        Ok(videos)
    }

    /// Returns a signed URL to the video, so browsers stream it from the bucket instead of keeping
    /// requests open on the server, which would delay shutdown.
    pub async fn video_url(&self, started_at: i64) -> laravel::Result<String> {
        let path = storage_path(started_at)?;
        if !storage::exists(&path).await? {
            return Err(laravel::abort(404));
        }
        storage::temporary_url(&path, 6.hours()).await
    }
}

impl State {
    async fn finish(&mut self) -> laravel::Result<()> {
        if let Some(mut segment) = self.segment.take() {
            drop(segment.encoder.stdin.take());
            let status = segment.encoder.wait().await?;
            // FFmpeg exits with 255 after a stop signal, once it has finished the file.
            if status.success() || status.code() == Some(255) {
                self.unsaved.push(segment.started_at);
            } else {
                tracing::error!(started_at = segment.started_at, %status, "FFmpeg failed to finish a timelapse video");
                let _ = tokio::fs::remove_file(local_path(segment.started_at)).await;
            }
        }

        while let Some(&started_at) = self.unsaved.first() {
            let file = local_path(started_at);
            storage::put(&storage_path(started_at)?, tokio::fs::read(&file).await?).await?;
            tokio::fs::remove_file(&file).await?;
            self.unsaved.remove(0);
            tracing::info!(started_at, "Saved canvas timelapse video");
        }
        Ok(())
    }
}

fn start(started_at: i64) -> laravel::Result<Segment> {
    let size = format!("{SIZE}x{SIZE}");
    let encoder = Command::new("ffmpeg")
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
        .args([
            "-r",
            "30",
            "-i",
            "-",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-tune",
            "zerolatency",
        ])
        // 4:4:4 keeps single-pixel colors sharp; one keyframe per 30 minutes keeps quiet hours small.
        .args(["-crf", "20", "-pix_fmt", "yuv444p", "-g", "1800", "-threads", "1"])
        .args(["-movflags", "+faststart"])
        .arg(local_path(started_at))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    Ok(Segment { started_at, encoder })
}

fn local_path(started_at: i64) -> PathBuf {
    std::env::temp_dir().join(format!("dots-timelapse-{}-{started_at}.mp4", std::process::id()))
}

fn storage_path(started_at: i64) -> laravel::Result<String> {
    Ok(format!(
        "{DIRECTORY}/{}",
        Timestamp::from_second(started_at)?.strftime(PATH_FORMAT)
    ))
}
