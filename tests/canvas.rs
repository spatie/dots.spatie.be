use app::services::canvas::{Canvas, PlacementError};
use laravel::storage;
use laravel::testing::prelude::*;

fn storage_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("FILESYSTEM_DISK", "local"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
        ])
        .create()
}

#[laravel::test]
async fn the_canvas_and_palette_are_available(app: Application) {
    app.get("/").await.assert_ok().assert_see("Pick a color");
    app.get("/canvas/config")
        .await
        .assert_ok()
        .assert_json(json!({ "size": 500, "cooldown": 3000 }));
}

#[laravel::test(app = storage_app)]
async fn placements_are_batched_and_new_clients_receive_the_current_canvas(_app: Application) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    let (initial, mut changes) = canvas.subscribe().await;
    assert_eq!(initial.len(), 250_001);
    assert!(initial.iter().all(|&byte| byte == 0));

    canvas.place("alice", 197_123, 12).await?;
    canvas.place("bob", 257, 6).await?;
    canvas.place("carol", 197_123, 15).await?;
    assert!(changes.try_recv().is_err());
    canvas.flush().await;
    assert_eq!(&changes.recv().await.unwrap()[..], &[1, 1, 1, 0, 6, 3, 2, 3, 15]);

    let (snapshot, _) = canvas.subscribe().await;
    assert_eq!((snapshot[258], snapshot[197_124]), (6, 15));
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn cooldown_is_shared_across_connections_of_one_session_but_not_other_clients(
    _app: Application,
) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    canvas.place("alice", 499, 5).await?;
    let _reconnected = canvas.subscribe().await;
    assert!(matches!(
        canvas.place("alice", 500, 7).await,
        Err(PlacementError::Cooldown(1..=3000))
    ));
    canvas.place("bob", 500, 7).await?;
    assert!(matches!(
        canvas.place("invalid", 250_000, 0).await,
        Err(PlacementError::Invalid)
    ));
    assert!(matches!(
        canvas.place("invalid", 249_999, 16).await,
        Err(PlacementError::Invalid)
    ));
    tokio::time::sleep(std::time::Duration::from_millis(3010)).await;
    canvas.place("alice", 249_999, 15).await?;
    let (snapshot, _) = canvas.subscribe().await;
    assert_eq!((snapshot[500], snapshot[501], snapshot[250_000]), (5, 7, 15));
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn snapshots_restore_pixels_and_corrupt_snapshots_are_not_silently_reset(
    _app: Application,
) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    canvas.place("alice", 179_432, 11).await?;
    canvas.snapshot().await?;
    let restored = Canvas::load().await?;
    let (snapshot, _) = restored.subscribe().await;
    assert_eq!(snapshot[179_433], 11);
    assert_eq!(storage::get("canvas-v1.bin").await?.len(), 250_000);

    storage::put("canvas-v1.bin", vec![16; 250_000]).await?;
    assert!(Canvas::load().await.is_err());
    storage::put("canvas-v1.bin", vec![0; 249_999]).await?;
    assert!(Canvas::load().await.is_err());
    Ok(())
}
