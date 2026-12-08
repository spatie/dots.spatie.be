use std::io::Cursor;

use app::services::{
    canvas::Canvas, canvas_history::CanvasHistory, canvas_timelapse::CanvasTimelapse, content_check::ContentCheck,
};
use laravel::{http::client, storage, testing::prelude::*, time::Timestamp};

fn history_app() -> Application {
    history_builder().create()
}

fn cutting_app() -> Application {
    history_builder().with_env("CONTENT_CHECK_CUT", "true").create()
}

fn history_builder() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("FILESYSTEM_DISK", "local"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("OPENAI_API_KEY", "test-key"),
        ])
        .with_services(|app| {
            app.singleton(async |_| Ok(ContentCheck::default()));
            app.singleton(async |_| Canvas::load().await);
            app.singleton(async |_| CanvasHistory::load().await);
            app.singleton(async |_| CanvasTimelapse::load().await);
        })
        .with_routing(|routing, _| {
            routing.web(app::routes::web::routes).routes(app::routes::web::files);
        })
}

#[laravel::test(app = history_app)]
async fn captures_keep_exact_pixels_across_midnight_and_restarts(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.travel_to("2026-12-04T22:59:59Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    let canvas = app.resolve::<Canvas>().await;
    canvas.place(&[3, 2, 3, 18, 171, 239, 143, 208, 3, 130, 0, 128]).await?;
    app.resolve::<CanvasHistory>().await.capture(&canvas).await?;

    let bytes = storage::get(&format!("history/{first}.png")).await?;
    let mut reader = png::Decoder::new(Cursor::new(&bytes)).read_info()?;
    assert_eq!((reader.info().width, reader.info().height), (1000, 1000));
    assert_eq!(reader.info().color_type, png::ColorType::Rgb);
    let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut decoded)?;
    assert_eq!(&decoded[591_369..591_372], &[18, 171, 239]);
    assert_eq!(&decoded[749_997..750_000], &[130, 0, 128]);
    assert_eq!(&decoded[369_591..369_594], &[255, 255, 255]);

    canvas.place(&[3, 2, 3, 229, 0, 0]).await?;
    let restored = CanvasHistory::load().await?;
    restored.capture(&canvas).await?;
    assert_eq!(restored.image(first).await?, bytes);

    app.travel(1.second());
    restored.capture(&canvas).await?;
    let page = restored.page(1).await;
    assert_eq!(page["captures"], json!([first + 1, first]));
    assert_eq!(page["next_capture_at"], first + 601);
    assert_eq!(page["capture_interval_seconds"], 600);
    let reloaded = CanvasHistory::load().await?;
    assert_eq!(reloaded.page(1).await["captures"], page["captures"]);
    assert!(reloaded.image(first + 2).await.is_err());

    app.get("/history").await.assert_ok().assert_see("Board history");
    app.get("/history/captures")
        .await
        .assert_ok()
        .assert_header("cache-control", "no-store")
        .assert_json(json!({"total": 1}));
    app.get(format!("/history/images/{first}"))
        .await
        .assert_ok()
        .assert_header("content-type", "image/png")
        .assert_header("cache-control", "public, max-age=31536000, immutable")
        .assert_header_missing("set-cookie");
    app.get(format!("/history/images/{}", first + 2))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test(app = history_app)]
async fn captures_keep_ten_minute_slots_after_brussels_midnight(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let history = app.resolve::<CanvasHistory>().await;
    let canvas = app.resolve::<Canvas>().await;
    app.travel_to("2026-12-04T12:09:59Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["next_capture_at"], first + 1);
    assert_eq!(history.page(1).await["capture_interval_seconds"], 600);
    app.travel(1.second());
    canvas.place(&[0, 0, 0, 229, 0, 0]).await?;
    history.capture(&canvas).await?;
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["captures"], json!([first + 1, first]));
    assert_eq!(history.page(1).await["next_capture_at"], first + 601);

    app.travel_to("2026-12-04T23:00:00Z".parse::<Timestamp>()?);
    canvas.place(&[0, 0, 0, 18, 171, 239]).await?;
    history.capture(&canvas).await?;
    let midnight = laravel::now().timestamp().as_second();
    app.travel(9.minutes());
    canvas.place(&[0, 0, 0, 255, 255, 255]).await?;
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["total"], 3);
    assert_eq!(history.page(1).await["next_capture_at"], midnight + 600);
    app.travel(1.minute());
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["total"], 4);
    assert_eq!(history.page(1).await["next_capture_at"], midnight + 1200);
    Ok(())
}

#[laravel::test(app = history_app)]
async fn captures_older_than_six_calendar_months_are_hidden_and_deleted_even_between_captures(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.travel_to("2026-12-04T12:15:00Z".parse::<Timestamp>()?);
    let expired = "2026-06-04T12:14:59Z".parse::<Timestamp>()?.as_second();
    let boundary = expired + 1;
    let latest = "2026-12-04T12:10:00Z".parse::<Timestamp>()?.as_second();
    storage::put(
        "history/index-v1.json",
        serde_json::to_vec(&[expired, boundary, latest])?,
    )
    .await?;
    for at in [expired, boundary, latest] {
        storage::put(&format!("history/{at}.png"), "capture").await?;
    }
    let history = app.resolve::<CanvasHistory>().await;
    let canvas = app.resolve::<Canvas>().await;
    app.get("/history/captures")
        .await
        .assert_ok()
        .assert_json(json!({"captures": [latest, boundary], "total": 2}));
    app.get(format!("/history/images/{expired}")).await.assert_not_found();
    history.capture(&canvas).await?;
    assert!(storage::get(&format!("history/{expired}.png")).await.is_err());
    assert_eq!(
        storage::get(&format!("history/{boundary}.png")).await?.as_ref(),
        b"capture"
    );
    assert_eq!(
        storage::json::<serde_json::Value>("history/index-v1.json").await?,
        json!({"captures": [boundary, latest], "captured_changed": null})
    );
    assert_eq!(CanvasHistory::load().await?.page(1).await["total"], 2);

    app.travel(1.second());
    history.capture(&canvas).await?;
    assert!(storage::get(&format!("history/{boundary}.png")).await.is_err());
    assert_eq!(history.page(1).await["captures"], json!([latest]));
    Ok(())
}

#[laravel::test(app = history_app)]
async fn history_paginates_newest_first_without_inventing_missed_hours(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let start = "2026-11-29T07:02:00Z".parse::<Timestamp>()?.as_second();
    let saved: Vec<_> = (0..103).map(|hour| start + hour * 3600).collect();
    storage::put("history/index-v1.json", serde_json::to_vec(&saved)?).await?;
    app.travel_to("2026-12-04T14:15:00Z".parse::<Timestamp>()?);
    let canvas = app.resolve::<Canvas>().await;
    app.resolve::<CanvasHistory>().await.capture(&canvas).await?;

    let page = app.get("/history/captures").await;
    page.assert_ok();
    let data = page.json();
    let captures = data["captures"].as_array().unwrap();
    assert_eq!(captures.len(), 100);
    assert_eq!(captures[0], laravel::now().timestamp().as_second());
    assert_eq!(captures[1], start + 102 * 3600);
    assert_eq!(captures[99], start + 4 * 3600);
    assert_eq!(data["total"], 104);
    assert_eq!(data["pages"], 2);
    let older = app.get("/history/captures?page=2").await;
    older.assert_ok().assert_json(
        json!({"captures": [start + 3 * 3600, start + 2 * 3600, start + 3600, start], "page": 2, "pages": 2, "per_page": 100, "total": 104}),
    );
    app.get("/history/captures?page=0")
        .await
        .assert_ok()
        .assert_json(json!({"page": 1}));
    Ok(())
}

#[laravel::test(app = history_app)]
async fn history_cursor_keeps_older_captures_stable_when_new_captures_arrive_or_are_removed(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let start = "2026-11-29T07:02:00Z".parse::<Timestamp>()?.as_second();
    let saved: Vec<_> = (0..203).map(|hour| start + hour * 3600).collect();
    storage::put("history/index-v1.json", serde_json::to_vec(&saved)?).await?;
    app.travel_to("2026-12-08T14:15:00Z".parse::<Timestamp>()?);
    let first = app.get("/history/captures").await;
    first.assert_ok().assert_json(json!({"next_before": saved[103]}));

    let canvas = app.resolve::<Canvas>().await;
    let history = app.resolve::<CanvasHistory>().await;
    history.capture(&canvas).await?;
    history.remove(&[saved[103], saved[101]].into()).await?;
    let second = app.get(format!("/history/captures?before={}", saved[103])).await;
    let expected: Vec<_> = saved[2..103]
        .iter()
        .rev()
        .copied()
        .filter(|at| *at != saved[101])
        .collect();
    second
        .assert_ok()
        .assert_json(json!({"captures": expected, "next_before": saved[2]}));
    app.get(format!("/history/captures?before={}", saved[2]))
        .await
        .assert_ok()
        .assert_json(json!({"captures": [saved[1], saved[0]], "next_before": null}));
    app.get(format!("/history/captures?before={}", saved[0]))
        .await
        .assert_ok()
        .assert_json(json!({"captures": [], "next_before": null}));
    Ok(())
}

#[laravel::test(app = history_app)]
async fn failed_history_writes_can_retry_and_do_not_publish_partial_captures(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.freeze_second();
    let history = app.resolve::<CanvasHistory>().await;
    let canvas = app.resolve::<Canvas>().await;
    storage::make_directory("history/index-v1.json").await?;
    assert!(history.capture(&canvas).await.is_err());
    app.get("/history/captures")
        .await
        .assert_ok()
        .assert_json(json!({"captures": [], "total": 0}));

    storage::delete_directory("history/index-v1.json").await?;
    history.capture(&canvas).await?;
    let at = laravel::now().timestamp().as_second();
    app.get("/history/captures")
        .await
        .assert_ok()
        .assert_json(json!({"captures": [at], "total": 1}));
    assert!(!history.image(at).await?.is_empty());
    storage::put("history/index-v1.json", "not json").await?;
    assert!(CanvasHistory::load().await.is_err());
    Ok(())
}

#[laravel::test(app = history_app)]
async fn unchanged_intervals_skip_images_and_advance_the_countdown(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.travel_to("2026-12-05T12:00:00Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    let history = app.resolve::<CanvasHistory>().await;
    let canvas = app.resolve::<Canvas>().await;
    history.capture(&canvas).await?;
    let index = storage::get("history/index-v1.json").await?;

    let visitor = canvas.join().await;
    assert!(
        canvas
            .update_visitor(visitor, "Painter", Some((10, 20)), 0xe50000)
            .await
    );
    canvas.leave(visitor).await;
    canvas.place(&[0, 0, 0, 255, 255, 255]).await?;
    canvas.flush().await;
    for slot in 1..=3 {
        app.travel(30.minutes());
        let at = laravel::now().timestamp().as_second();
        assert_eq!(history.page(1).await["next_capture_at"], at);
        history.capture(&canvas).await?;
        app.get("/history/captures")
            .await
            .assert_ok()
            .assert_json(json!({"captures": [first], "total": 1, "next_capture_at": first + slot * 1800 + 600}));
        assert!(storage::get(&format!("history/{at}.png")).await.is_err());
        assert_eq!(storage::get("history/index-v1.json").await?, index);
    }
    Ok(())
}

#[laravel::test(app = history_app)]
async fn edits_after_a_skipped_check_wait_for_the_next_slot_even_after_snapshotting(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.travel_to("2026-12-05T12:00:00Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    let history = app.resolve::<CanvasHistory>().await;
    let canvas = app.resolve::<Canvas>().await;
    history.capture(&canvas).await?;
    app.travel(30.minutes());
    history.capture(&canvas).await?;
    canvas.place(&[0, 0, 0, 18, 171, 239]).await?;
    canvas.snapshot().await?;
    app.travel(1.minute());
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["captures"], json!([first]));

    app.travel(29.minutes());
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["captures"], json!([first + 3600, first]));
    let bytes = history.image(first + 3600).await?;
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info()?;
    let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut decoded)?;
    assert_eq!(&decoded[..3], &[18, 171, 239]);
    Ok(())
}

#[laravel::test(app = history_app)]
async fn unchanged_ticks_still_expire_the_last_capture(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.travel_to("2026-12-05T12:00:00Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    let history = app.resolve::<CanvasHistory>().await;
    let canvas = app.resolve::<Canvas>().await;
    history.capture(&canvas).await?;
    app.travel_to("2027-06-05T12:00:01Z".parse::<Timestamp>()?);
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["total"], 0);
    assert!(storage::get(&format!("history/{first}.png")).await.is_err());
    assert_eq!(
        storage::json::<serde_json::Value>("history/index-v1.json").await?,
        json!({"captures": [], "captured_changed": 0})
    );
    assert_eq!(
        history.page(1).await["next_capture_at"],
        laravel::now().timestamp().as_second() + 599
    );
    let restored = CanvasHistory::load().await?;
    restored.capture(&canvas).await?;
    assert_eq!(restored.page(1).await["total"], 0);
    Ok(())
}

#[laravel::test(app = history_app)]
async fn restarts_preserve_the_captured_counter_and_skip_unchanged_intervals(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.travel_to("2026-12-05T12:00:00Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    let canvas = app.resolve::<Canvas>().await;
    canvas.place(&[0, 0, 0, 18, 171, 239]).await?;
    canvas.snapshot().await?;
    app.resolve::<CanvasHistory>().await.capture(&canvas).await?;

    let restored_canvas = Canvas::load().await?;
    let restored_history = CanvasHistory::load().await?;
    restored_history.capture(&restored_canvas).await?;
    assert_eq!(restored_history.page(1).await["captures"], json!([first]));
    app.travel(30.minutes());
    restored_history.capture(&restored_canvas).await?;
    assert_eq!(restored_history.page(1).await["captures"], json!([first]));
    assert_eq!(restored_history.page(1).await["next_capture_at"], first + 2400);
    app.travel(30.minutes());
    let reloaded = CanvasHistory::load().await?;
    reloaded.capture(&restored_canvas).await?;
    assert_eq!(reloaded.page(1).await["total"], 1);
    assert_eq!(reloaded.page(1).await["next_capture_at"], first + 4200);

    restored_canvas.place(&[0, 0, 0, 229, 0, 0]).await?;
    restored_canvas.snapshot().await?;
    app.travel(30.minutes());
    let edited_canvas = Canvas::load().await?;
    let edited_history = CanvasHistory::load().await?;
    edited_history.capture(&edited_canvas).await?;
    assert_eq!(edited_history.page(1).await["captures"], json!([first + 5400, first]));
    assert_eq!(
        storage::json::<serde_json::Value>("history/index-v1.json").await?,
        json!({"captures": [first, first + 5400], "captured_changed": 2})
    );
    Ok(())
}

#[laravel::test(app = history_app)]
async fn legacy_indexes_get_one_baseline_then_skip_unchanged_captures_across_restarts(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.travel_to("2026-12-05T12:00:00Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    storage::put("history/index-v1.json", serde_json::to_vec(&[first])?).await?;
    let canvas = app.resolve::<Canvas>().await;
    let history = app.resolve::<CanvasHistory>().await;
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["captures"], json!([first]));
    app.travel(30.minutes());
    history.capture(&canvas).await?;
    assert_eq!(
        storage::json::<serde_json::Value>("history/index-v1.json").await?,
        json!({"captures": [first, first + 1800], "captured_changed": 0})
    );
    app.travel(30.minutes());
    let restored = CanvasHistory::load().await?;
    restored.capture(&canvas).await?;
    assert_eq!(restored.page(1).await["captures"], json!([first + 1800, first]));
    assert_eq!(restored.page(1).await["next_capture_at"], first + 4200);
    Ok(())
}

#[laravel::test(app = history_app)]
async fn failed_png_and_index_writes_do_not_mark_changes_or_intervals_as_captured(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.travel_to("2026-12-05T12:00:00Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    let history = app.resolve::<CanvasHistory>().await;
    let canvas = app.resolve::<Canvas>().await;
    history.capture(&canvas).await?;
    canvas.place(&[0, 0, 0, 18, 171, 239]).await?;
    app.travel(30.minutes());
    let at = laravel::now().timestamp().as_second();
    storage::make_directory(&format!("history/{at}.png")).await?;
    assert!(history.capture(&canvas).await.is_err());
    assert_eq!(history.page(1).await["next_capture_at"], at);
    assert_eq!(history.page(1).await["captures"], json!([first]));
    assert_eq!(
        storage::json::<serde_json::Value>("history/index-v1.json").await?,
        json!({"captures": [first], "captured_changed": 0})
    );

    storage::delete_directory(&format!("history/{at}.png")).await?;
    storage::delete("history/index-v1.json").await?;
    storage::make_directory("history/index-v1.json").await?;
    assert!(history.capture(&canvas).await.is_err());
    assert_eq!(history.page(1).await["next_capture_at"], at);
    assert!(history.image(at).await.is_err());

    storage::delete_directory("history/index-v1.json").await?;
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["captures"], json!([at, first]));
    assert_eq!(history.page(1).await["next_capture_at"], at + 600);
    assert!(!history.image(at).await?.is_empty());
    assert_eq!(
        storage::json::<serde_json::Value>("history/index-v1.json").await?,
        json!({"captures": [first, at], "captured_changed": 1})
    );
    app.travel(30.minutes());
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["total"], 2);
    Ok(())
}

#[laravel::test(app = history_app)]
async fn timelapse_is_one_growing_full_color_stream_of_10_minute_segments_in_4_2_0(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let canvas = app.resolve::<Canvas>().await;
    let timelapse = app.resolve::<CanvasTimelapse>().await;
    app.travel_to("2026-12-04T23:59:58Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    timelapse.record(&canvas).await?;
    // 4:2:0 shares color between 2 × 2 pixels, so a block keeps its color, a bit softer, where a lone pixel blurs.
    canvas
        .place(&[
            26, 254, 2, 18, 171, 239, 27, 254, 2, 18, 171, 239, 2, 2, 3, 18, 171, 239, 3, 2, 3, 18, 171, 239,
        ])
        .await?;
    app.travel(1.second());
    timelapse.record(&canvas).await?;
    app.travel(1.second());
    timelapse.record(&canvas).await?;
    timelapse.finish().await?;

    let video = storage::get("timelapse/2026-12-04/23-59-58.mp4").await?;
    let path = std::env::temp_dir().join(format!("dots-timelapse-test-{}.mp4", std::process::id()));
    std::fs::write(&path, &video)?;
    let probe = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_frames",
            "-show_entries",
            "stream=width,height,pix_fmt,nb_read_frames",
        ])
        .args(["-of", "csv=p=0"])
        .arg(&path)
        .output()?;
    assert_eq!(String::from_utf8(probe.stdout)?.trim(), "1000,1000,yuv420p,2");
    let last = std::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-i"])
        .arg(&path)
        .args([
            "-vf",
            "select=eq(n\\,1)",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .output()?
        .stdout;
    std::fs::remove_file(&path)?;
    let dot = &last[591_369..591_372];
    assert!(
        dot.iter()
            .zip([18, 171, 239])
            .all(|(&got, want)| got.abs_diff(want) <= 32),
        "a drawn block kept its color: {dot:?}"
    );

    let second = first + 2;
    app.get("/history/timelapse").await.assert_ok().assert_json(json!({
        "from": first,
        "until": second + 1,
        "spans": [[first, second + 1]],
        "now": second,
    }));
    let response = app.get(format!("/history/timelapse.m3u8?from={}", first + 1)).await;
    response
        .assert_ok()
        .assert_header("content-type", "application/vnd.apple.mpegurl")
        .assert_header("cache-control", "no-store");
    let playlist = response.text();
    let init: usize = playlist
        .split("BYTERANGE=\"")
        .nth(1)
        .unwrap()
        .split('@')
        .next()
        .unwrap()
        .parse()?;
    assert_eq!(
        &video[init + 4..init + 8],
        b"moof",
        "the map range ends where the media starts"
    );
    let segment = |at: i64, extinf: &str, init: usize, size: usize| {
        format!(
            "#EXT-X-PROGRAM-DATE-TIME:{}\n#EXT-X-MAP:URI=\"/history/timelapse/v2/segments/{at}\",BYTERANGE=\"{init}@0\"\n#EXTINF:{extinf},\n#EXT-X-BYTERANGE:{}@{init}\n/history/timelapse/v2/segments/{at}\n",
            Timestamp::from_second(at).unwrap(),
            size - init
        )
    };
    assert!(playlist.starts_with(&format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXT-X-START:TIME-OFFSET=0.033,PRECISE=YES\n{}#EXT-X-DISCONTINUITY\n#EXT-X-PROGRAM-DATE-TIME:2026-12-05T00:00:00Z\n",
        segment(first, "0.067", init, video.len())
    )));
    assert!(playlist.ends_with(&format!("/history/timelapse/v2/segments/{second}\n#EXT-X-ENDLIST\n")));
    assert_eq!(CanvasTimelapse::load().await?.playlist(first + 1).await?, playlist);

    app.get(format!("/history/timelapse.m3u8?from={second}"))
        .await
        .assert_ok()
        .assert_see("#EXT-X-MEDIA-SEQUENCE:1\n")
        .assert_dont_see(&format!("segments/{first}"));
    app.get(format!("/history/timelapse.m3u8?from={}", second + 1))
        .await
        .assert_not_found();
    app.get(format!("/history/timelapse/v2/segments/{first}"))
        .header("range", format!("bytes={init}-"))
        .await
        .assert_status(206)
        .assert_header("content-type", "video/mp4")
        .assert_header("cache-control", "public, max-age=31536000, immutable")
        .assert_header_missing("set-cookie")
        .assert_header(
            "content-range",
            &format!("bytes {init}-{}/{}", video.len() - 1, video.len()),
        );
    app.get(format!("/history/timelapse/v2/segments/{}", first + 1))
        .await
        .assert_not_found();

    app.travel(10.minutes());
    let resumed = laravel::now().timestamp().as_second();
    timelapse.record(&canvas).await?;
    timelapse.finish().await?;
    app.get("/history/timelapse")
        .await
        .assert_json_path("spans", json!([[first, second + 1], [resumed, resumed + 1]]));
    app.get("/timelapse").await.assert_ok().assert_see("Timelapse");
    Ok(())
}

#[laravel::test(app = history_app)]
async fn timelapse_keeps_segments_from_replaced_servers_and_re_encodes_old_files(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let canvas = app.resolve::<Canvas>().await;
    let timelapse = app.resolve::<CanvasTimelapse>().await;
    app.travel_to("2026-12-05T12:00:00Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    timelapse.record(&canvas).await?;
    timelapse.finish().await?;

    // During a deploy, the old server saves its last segment after the new one loaded the index.
    let replaced = CanvasTimelapse::load().await?;
    app.travel(5.minutes());
    replaced.record(&canvas).await?;
    replaced.finish().await?;
    app.travel(10.minutes());
    timelapse.record(&canvas).await?;
    timelapse.finish().await?;
    let indexed = |index: serde_json::Value| {
        index
            .as_array()
            .unwrap()
            .iter()
            .map(|segment| segment[0].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        indexed(storage::json("timelapse/index-v2.json").await?),
        [first, first + 300, first + 900]
    );

    // A 4:4:4 segment from before version 2, which the new index doesn't list yet.
    let path = std::env::temp_dir().join(format!("dots-timelapse-old-{}.mp4", std::process::id()));
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x12abef:s=1000x1000:r=30",
        ])
        .args(["-frames:v", "3", "-c:v", "libx264", "-pix_fmt", "yuv444p"])
        .args(["-movflags", "+frag_keyframe+empty_moov+default_base_moof"])
        .arg(&path)
        .status()?;
    assert!(status.success());
    storage::put("timelapse/2026-12-05/11-00-00.mp4", std::fs::read(&path)?).await?;
    std::fs::remove_file(&path)?;
    timelapse.upgrade().await?;

    let old = first - 3600;
    assert_eq!(
        indexed(storage::json("timelapse/index-v2.json").await?),
        [old, first, first + 300, first + 900]
    );
    let video = storage::get("timelapse/2026-12-05/11-00-00.mp4").await?;
    let path = std::env::temp_dir().join(format!("dots-timelapse-new-{}.mp4", std::process::id()));
    std::fs::write(&path, &video)?;
    let probe = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_frames",
            "-show_entries",
            "stream=pix_fmt,nb_read_frames",
        ])
        .args(["-of", "csv=p=0"])
        .arg(&path)
        .output()?;
    std::fs::remove_file(&path)?;
    assert_eq!(String::from_utf8(probe.stdout)?.trim(), "yuv420p,3");
    app.get(format!("/history/timelapse.m3u8?from={old}"))
        .await
        .assert_ok()
        .assert_see("#EXTINF:0.100,\n")
        .assert_see(&format!("/history/timelapse/v2/segments/{old}\n"));
    Ok(())
}

#[laravel::test(app = history_app)]
async fn flagged_board_content_is_only_logged_by_default(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let http = client::fake()
        .with(
            "api.openai.com/*",
            json!({"results": [{"categories": {"sexual": true, "violence/graphic": false}}]}),
        )
        .prevent_stray_requests();
    let (canvas, history, timelapse, check) = (
        app.resolve::<Canvas>().await,
        app.resolve::<CanvasHistory>().await,
        app.resolve::<CanvasTimelapse>().await,
        app.resolve::<ContentCheck>().await,
    );
    app.travel_to("2026-12-04T12:00:00Z".parse::<Timestamp>()?);
    let start = laravel::now().timestamp().as_second();
    timelapse.record(&canvas).await?;
    history.capture(&canvas).await?;
    check.check(&canvas, &history, &timelapse).await?;
    timelapse.finish().await?;

    http.assert_sent_count(1);
    assert!(!storage::exists("timelapse/cuts.json").await?);
    assert!(storage::exists("timelapse/2026-12-04/12-00-00.mp4").await?);
    assert_eq!(history.capture_times().await, [start]);
    Ok(())
}

#[laravel::test(app = cutting_app)]
async fn flagged_board_content_is_cut_from_the_timelapse_and_history(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let verdict = |flagged: bool| json!({"results": [{"categories": {"sexual": flagged, "violence/graphic": false}}]});
    let http = client::fake()
        .with(
            "api.openai.com/*",
            client::sequence()
                .push(verdict(false))
                .push(verdict(true))
                .push(verdict(false)),
        )
        .prevent_stray_requests();
    let (canvas, history, timelapse, check) = (
        app.resolve::<Canvas>().await,
        app.resolve::<CanvasHistory>().await,
        app.resolve::<CanvasTimelapse>().await,
        app.resolve::<ContentCheck>().await,
    );
    app.travel_to("2026-12-05T12:00:00Z".parse::<Timestamp>()?);
    let start = laravel::now().timestamp().as_second();
    timelapse.record(&canvas).await?;
    history.capture(&canvas).await?;
    check.check(&canvas, &history, &timelapse).await?;
    // An unchanged board isn't sent again.
    check.check(&canvas, &history, &timelapse).await?;

    // Saves the 12:00 segment, which the stretch flagged below overlaps.
    app.travel(10.minutes());
    canvas.place(&[0, 0, 0, 255, 0, 0]).await?;
    timelapse.record(&canvas).await?;
    history.capture(&canvas).await?;
    check.check(&canvas, &history, &timelapse).await?;
    app.travel(1.minute());
    canvas.place(&[0, 0, 0, 255, 255, 255]).await?;
    check.check(&canvas, &history, &timelapse).await?;
    app.travel(9.minutes());
    timelapse.record(&canvas).await?;
    history.capture(&canvas).await?;
    timelapse.finish().await?;

    http.assert_sent_count(3).assert_sent(|request| {
        request.has_header("authorization", "Bearer test-key")
            && request.json::<serde_json::Value>().unwrap()["input"][0]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
    });
    let index: serde_json::Value = storage::json("timelapse/index-v2.json").await?;
    let starts: Vec<_> = index
        .as_array()
        .unwrap()
        .iter()
        .map(|segment| segment[0].as_i64().unwrap())
        .collect();
    assert_eq!(starts, [start + 1200]);
    assert!(!storage::exists("timelapse/2026-12-05/12-00-00.mp4").await?);
    assert!(!storage::exists("timelapse/2026-12-05/12-10-00.mp4").await?);
    assert_eq!(
        storage::json::<serde_json::Value>("timelapse/cuts.json").await?,
        json!([[start, start + 660]])
    );
    assert_eq!(history.capture_times().await, [start + 1200]);
    app.get(format!("/history/images/{}", start + 600))
        .await
        .assert_not_found();
    Ok(())
}
