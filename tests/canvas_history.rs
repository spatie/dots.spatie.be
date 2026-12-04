use std::io::Cursor;

use app::services::{canvas::Canvas, canvas_history::CanvasHistory};
use laravel::{storage, testing::prelude::*, time::Timestamp};

fn history_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("FILESYSTEM_DISK", "local"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
        ])
        .with_services(|app| {
            app.singleton(async |_| Canvas::load().await);
            app.singleton(async |_| CanvasHistory::load().await);
        })
        .with_routing(|routing, _| {
            routing.web(app::routes::web::routes);
        })
        .create()
}

#[laravel::test(app = history_app)]
async fn captures_keep_exact_pixels_across_the_schedule_change_and_restarts(app: Application) -> laravel::Result<()> {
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
    assert_eq!(page["next_capture_at"], first + 1801);
    assert_eq!(page["capture_interval_seconds"], 1800);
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
        .assert_header("cache-control", "public, max-age=31536000, immutable");
    app.get(format!("/history/images/{}", first + 2))
        .await
        .assert_not_found();
    Ok(())
}

#[laravel::test(app = history_app)]
async fn captures_use_ten_minute_slots_today_and_half_hour_slots_after_brussels_midnight(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let history = app.resolve::<CanvasHistory>().await;
    let canvas = app.resolve::<Canvas>().await;
    app.travel_to("2026-12-04T12:09:59Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["next_capture_at"], first + 1);
    assert_eq!(history.page(1).await["capture_interval_seconds"], 600);
    app.travel(1.second());
    history.capture(&canvas).await?;
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["captures"], json!([first + 1, first]));
    assert_eq!(history.page(1).await["next_capture_at"], first + 601);

    app.travel_to("2026-12-04T23:00:00Z".parse::<Timestamp>()?);
    history.capture(&canvas).await?;
    let midnight = laravel::now().timestamp().as_second();
    app.travel(10.minutes());
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["total"], 3);
    assert_eq!(history.page(1).await["next_capture_at"], midnight + 1800);
    app.travel(20.minutes());
    history.capture(&canvas).await?;
    assert_eq!(history.page(1).await["total"], 4);
    assert_eq!(history.page(1).await["next_capture_at"], midnight + 3600);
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
        storage::json::<Vec<i64>>("history/index-v1.json").await?,
        vec![boundary, latest]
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
