use app::services::canvas::{Canvas, PlacementError};
use futures_util::SinkExt;
use laravel::storage;
use laravel::testing::prelude::*;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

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
    app.get("/")
        .await
        .assert_ok()
        .assert_see("Pick a color")
        .assert_see("How Dots works")
        .assert_see("https://github.com/spatie/dots.spatie.be");
    app.get("/canvas/config")
        .await
        .assert_ok()
        .assert_json(json!({ "size": 1000 }));
}

#[laravel::test]
async fn rapid_cursor_updates_keep_the_latest_name_and_position(app: Application) -> laravel::Result<()> {
    app.boot().await?;
    let canvas = app.resolve::<Canvas>().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, app.into_router()).await });
    let mut request = format!("ws://{address}/ws").into_client_request()?;
    request
        .headers_mut()
        .insert("Origin", format!("http://{address}").parse()?);
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await?;

    for (name, x, y, color) in [("Before", 10, 20, 5), ("Latest", 123, 394, 12)] {
        socket
            .feed(Message::Text(
                json!({ "name": name, "x": x, "y": y, "color": color })
                    .to_string()
                    .into(),
            ))
            .await?;
    }
    socket.flush().await?;

    let updated = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let presence = canvas.presence().await;
            let presence: serde_json::Value = serde_json::from_slice(&presence[1..]).unwrap();
            if presence["visitors"][0]["name"] == "Latest" {
                return presence["visitors"][0].clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    socket.close(None).await?;
    server.abort();

    let visitor = updated.expect("The final cursor update should not be discarded by throttling");
    assert_eq!(visitor["x"], 123);
    assert_eq!(visitor["y"], 394);
    assert_eq!(visitor["color"], 12);
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn placements_are_batched_and_new_clients_receive_the_current_canvas(_app: Application) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    let (initial, mut changes) = canvas.subscribe().await;
    assert_eq!(initial.len(), 1_000_001);
    assert!(initial.iter().all(|&byte| byte == 0));

    canvas.place(&[3, 2, 3, 12, 1, 1, 0, 6]).await?;
    canvas.place(&[3, 2, 3, 15]).await?;
    assert!(changes.try_recv().is_err());
    canvas.flush().await;
    let _presence = changes.recv().await.unwrap();
    assert_eq!(&changes.recv().await.unwrap()[..], &[1, 1, 1, 0, 6, 3, 2, 3, 15]);

    let (snapshot, _) = canvas.subscribe().await;
    assert_eq!((snapshot[258], snapshot[197_124]), (6, 15));
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn strokes_are_unrestricted_and_invalid_batches_are_rejected_atomically(
    _app: Application,
) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    canvas.place(&[243, 1, 0, 5]).await?;
    canvas.place(&[244, 1, 0, 7]).await?;
    for invalid in [
        vec![],
        vec![0, 0, 0],
        vec![0; 4100],
        vec![245, 1, 0, 6, 64, 66, 15, 0],
        vec![245, 1, 0, 6, 143, 208, 3, 16],
    ] {
        assert!(matches!(canvas.place(&invalid).await, Err(PlacementError::Invalid)));
    }
    canvas.place(&[63, 66, 15, 15]).await?;
    let (snapshot, _) = canvas.subscribe().await;
    assert_eq!(
        (snapshot[500], snapshot[501], snapshot[502], snapshot[1_000_000]),
        (5, 7, 0, 15)
    );
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn presence_shares_names_positions_counts_and_painted_pixels(_app: Application) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    let alice = canvas.join().await;
    let bob = canvas.join().await;
    assert_ne!(alice, bob);
    assert!(canvas.update_visitor(alice, " Alice\n ", Some((123, 394)), 12).await);
    assert!(!canvas.update_visitor(bob, "Bob", Some((1000, 0)), 12).await);
    canvas.place(&[3, 2, 3, 12, 1, 1, 0, 6]).await?;
    canvas.place(&[1, 1, 0, 7]).await?;
    canvas.place(&[1, 1, 0, 7]).await?;
    let presence = canvas.presence().await;
    let data: serde_json::Value = serde_json::from_slice(&presence[1..])?;
    assert_eq!(data["painted"], 2);
    assert_eq!(data["changed"], 3);
    assert_eq!(data["visitors"].as_array().unwrap().len(), 2);
    assert_eq!(
        data["visitors"][0],
        json!({"id":alice,"name":"Alice","x":123,"y":394,"color":12})
    );
    canvas.leave(alice).await;
    canvas.place(&[1, 1, 0, 0]).await?;
    let presence = canvas.presence().await;
    let data: serde_json::Value = serde_json::from_slice(&presence[1..])?;
    assert_eq!(data["painted"], 1);
    assert_eq!(data["changed"], 4);
    assert_eq!(data["visitors"].as_array().unwrap().len(), 1);
    assert_eq!(data["visitors"][0]["id"], bob);
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn snapshots_restore_pixels_and_corrupt_snapshots_are_not_silently_reset(
    _app: Application,
) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    canvas.place(&[232, 188, 2, 11]).await?;
    canvas.snapshot().await?;
    let restored = Canvas::load().await?;
    let (snapshot, _) = restored.subscribe().await;
    assert_eq!(snapshot[179_433], 11);
    let presence = restored.presence().await;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&presence[1..])?["changed"],
        1
    );
    assert_eq!(storage::get("canvas-v2.bin").await?.len(), 1_000_008);

    storage::put("canvas-v2.bin", vec![16; 1_000_008]).await?;
    assert!(Canvas::load().await.is_err());
    storage::put("canvas-v2.bin", vec![0; 999_999]).await?;
    assert!(Canvas::load().await.is_err());
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn the_original_drawing_is_centered_on_the_larger_board_without_losing_pixels(
    _app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let mut original = vec![0; 250_000];
    for (index, color) in [(0, 5), (499, 11), (249_500, 12), (249_999, 15), (197_123, 7)] {
        original[index] = color;
    }
    storage::put("canvas-v1.bin", original.clone()).await?;
    let canvas = Canvas::load().await?;
    let pixels = canvas.pixels().await;
    for y in 0..1000 {
        for x in 0..1000 {
            let expected = if (250..750).contains(&x) && (250..750).contains(&y) {
                original[(y - 250) * 500 + x - 250]
            } else {
                0
            };
            assert_eq!(pixels[y * 1000 + x], expected, "pixel at {x}, {y}");
        }
    }
    canvas.snapshot().await?;
    assert_eq!(storage::get("canvas-v1.bin").await?.as_ref(), &original);
    assert_eq!(Canvas::load().await?.pixels().await, pixels);
    Ok(())
}
