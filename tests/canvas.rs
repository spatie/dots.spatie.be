use app::services::canvas::{Canvas, PlacementError};
use app::testing::{inflate_batch, inflate_snapshot};
use futures_util::{SinkExt, StreamExt};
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
        .assert_see("Choose any color")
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
    let mut request = format!("ws://{address}/ws/rgb-runs").into_client_request()?;
    request
        .headers_mut()
        .insert("Origin", format!("http://{address}").parse()?);
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await?;

    let initial = socket.next().await.unwrap()?;
    assert!(matches!(initial, Message::Binary(bytes) if inflate_snapshot(&bytes).len() == 3_000_000));
    socket
        .feed(Message::Binary([63, 66, 15, 18, 171, 239].repeat(1024).into()))
        .await?;
    for (name, x, y, color) in [("Before", 10, 20, 0xe50000), ("Latest", 123, 394, 0x12abef)] {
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
    assert_eq!(visitor["color"], 0x12abef);
    assert_eq!(&canvas.pixels().await[2_999_997..], &[18, 171, 239]);
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn placements_are_batched_and_new_clients_receive_the_current_canvas(_app: Application) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    let (initial, _, mut changes) = canvas.subscribe().await;
    let (_, _, mut legacy_changes) = canvas.subscribe_legacy().await;
    assert!(inflate_snapshot(&initial).iter().all(|&byte| byte == 255));

    canvas.place(&[3, 2, 3, 18, 171, 239, 1, 1, 0, 0, 255, 1]).await?;
    canvas.place(&[3, 2, 3, 254, 0, 128, 2, 1, 0, 9, 8, 7]).await?;
    assert!(changes.try_recv().is_err());
    canvas.flush().await;
    assert_eq!(&changes.recv().await.unwrap()[..], &[5, 4, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        inflate_batch(&changes.recv().await.unwrap()),
        [(257, [0, 255, 1]), (258, [9, 8, 7]), (197_123, [254, 0, 128])]
    );
    assert_eq!(&legacy_changes.recv().await.unwrap()[..], &[5, 4, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        &legacy_changes.recv().await.unwrap()[..],
        &[1, 1, 1, 0, 0, 255, 1, 2, 1, 0, 9, 8, 7, 3, 2, 3, 254, 0, 128]
    );

    let snapshot = inflate_snapshot(&canvas.subscribe().await.0);
    assert_eq!(&snapshot[771..777], &[0, 255, 1, 9, 8, 7]);
    assert_eq!(&snapshot[591_369..591_372], &[254, 0, 128]);
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn strokes_are_unrestricted_and_invalid_batches_are_rejected_atomically(
    _app: Application,
) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    canvas.place(&[243, 1, 0, 18, 171, 239]).await?;
    canvas.place(&[244, 1, 0, 0, 0, 0]).await?;
    for invalid in [
        vec![],
        vec![0, 0, 0],
        vec![0; 6150],
        vec![245, 1, 0, 0, 0, 0, 64, 66, 15, 0, 0, 0],
    ] {
        assert!(matches!(canvas.place(&invalid).await, Err(PlacementError::Invalid)));
    }
    canvas.place(&[63, 66, 15, 255, 254, 253]).await?;
    canvas.place(&vec![0; 6144]).await?;
    let snapshot = inflate_snapshot(&canvas.subscribe().await.0);
    assert_eq!(&snapshot[1497..1500], &[18, 171, 239]);
    assert_eq!(&snapshot[1500..1503], &[0, 0, 0]);
    assert_eq!(&snapshot[1503..1506], &[255, 255, 255]);
    assert_eq!(&snapshot[2_999_997..], &[255, 254, 253]);
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn presence_shares_names_positions_and_actual_color_changes(_app: Application) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    let alice = canvas.join().await;
    let bob = canvas.join().await;
    assert_ne!(alice, bob);
    assert!(
        canvas
            .update_visitor(alice, " Alice\n ", Some((123, 394)), 0x12abef)
            .await
    );
    assert!(!canvas.update_visitor(bob, "Bob", Some((1000, 0)), 0xffffff).await);
    assert!(!canvas.update_visitor(bob, "Bob", None, 0x1000000).await);
    canvas.place(&[3, 2, 3, 18, 171, 239, 1, 1, 0, 255, 254, 255]).await?;
    canvas.place(&[1, 1, 0, 0, 0, 0]).await?;
    canvas.place(&[1, 1, 0, 0, 0, 0]).await?;
    let presence = canvas.presence().await;
    let data: serde_json::Value = serde_json::from_slice(&presence[1..])?;
    assert_eq!(data["changed"], 3);
    assert_eq!(data["visitors"].as_array().unwrap().len(), 2);
    assert_eq!(
        data["visitors"][0],
        json!({"id":alice,"name":"Alice","x":123,"y":394,"color":0x12abef})
    );
    canvas.leave(alice).await;
    canvas.place(&[1, 1, 0, 255, 255, 255]).await?;
    let presence = canvas.presence().await;
    let data: serde_json::Value = serde_json::from_slice(&presence[1..])?;
    assert_eq!(data["changed"], 4);
    assert_eq!(data["visitors"].as_array().unwrap().len(), 1);
    assert_eq!(data["visitors"][0]["id"], bob);
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn cursor_moves_and_drawing_send_compact_updates_instead_of_every_visitor(
    _app: Application,
) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    let alice = canvas.join().await;
    let bob = canvas.join().await;
    let (.., mut changes) = canvas.subscribe().await;
    canvas.flush().await;
    assert_eq!(changes.recv().await.unwrap()[0], 3);

    let (alice_name, bob_name) = (format!("Player {alice}"), format!("Player {bob}"));
    assert!(canvas.update_visitor(bob, &bob_name, Some((300, 2)), 0xe50000).await);
    assert!(
        canvas
            .update_visitor(alice, &alice_name, Some((5, 999)), 0xe50000)
            .await
    );
    canvas.place(&[1, 0, 0, 0, 0, 0]).await?;
    canvas.flush().await;
    let mut expected = vec![5, 1, 0, 0, 0, 0, 0, 0, 0];
    expected.extend_from_slice(&alice.to_le_bytes());
    expected.extend_from_slice(&[5, 0, 231, 3]);
    expected.extend_from_slice(&bob.to_le_bytes());
    expected.extend_from_slice(&[44, 1, 2, 0]);
    assert_eq!(&changes.recv().await.unwrap()[..], &expected[..]);
    assert_eq!(changes.recv().await.unwrap()[0], 1);

    assert!(canvas.update_visitor(bob, &bob_name, None, 0xe50000).await);
    assert!(
        canvas
            .update_visitor(alice, &alice_name, Some((5, 999)), 0xe50000)
            .await
    );
    canvas.flush().await;
    let mut expected = vec![5, 1, 0, 0, 0, 0, 0, 0, 0];
    expected.extend_from_slice(&bob.to_le_bytes());
    expected.extend_from_slice(&[255, 255, 255, 255]);
    assert_eq!(&changes.recv().await.unwrap()[..], &expected[..]);

    assert!(canvas.update_visitor(alice, "Alice", Some((6, 999)), 0xe50000).await);
    canvas.flush().await;
    let roster = changes.recv().await.unwrap();
    let roster: serde_json::Value = serde_json::from_slice(&roster[1..])?;
    assert_eq!(roster["visitors"][0]["name"], "Alice");
    assert_eq!(roster["visitors"][0]["x"], 6);
    canvas.flush().await;
    assert!(changes.try_recv().is_err());
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn snapshots_restore_pixels_and_corrupt_snapshots_are_not_silently_reset(
    _app: Application,
) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    canvas.place(&[232, 188, 2, 18, 171, 239]).await?;
    canvas.snapshot().await?;
    let restored = Canvas::load().await?;
    let snapshot = inflate_snapshot(&restored.subscribe().await.0);
    assert_eq!(&snapshot[538_296..538_299], &[18, 171, 239]);
    let presence = restored.presence().await;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&presence[1..])?["changed"],
        1
    );
    assert_eq!(storage::get("canvas-v3.bin").await?.len(), 3_000_008);

    storage::put("canvas-v3.bin", vec![0; 3_000_007]).await?;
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
            let rgb = match expected {
                0 => [255, 255, 255],
                5 => [229, 0, 0],
                7 => [160, 106, 66],
                11 => [0, 211, 221],
                12 => [0, 131, 199],
                15 => [130, 0, 128],
                _ => unreachable!(),
            };
            let offset = (y * 1000 + x) * 3;
            assert_eq!(&pixels[offset..offset + 3], &rgb, "pixel at {x}, {y}");
        }
    }
    canvas.snapshot().await?;
    assert_eq!(storage::get("canvas-v1.bin").await?.as_ref(), &original);
    assert_eq!(Canvas::load().await?.pixels().await, pixels);
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn palette_snapshots_migrate_exact_colors_and_counter_without_overwriting_the_original(
    _app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let mut original = vec![0; 1_000_008];
    original[..8].copy_from_slice(&1234u64.to_le_bytes());
    for index in 0..16 {
        original[8 + index] = index as u8;
    }
    storage::put("canvas-v2.bin", original.clone()).await?;
    let canvas = Canvas::load().await?;
    let pixels = canvas.pixels().await;
    assert_eq!(
        &pixels[..48],
        &[
            255, 255, 255, 228, 228, 228, 136, 136, 136, 34, 34, 34, 255, 167, 209, 229, 0, 0, 229, 149, 0, 160, 106,
            66, 229, 217, 0, 148, 224, 68, 2, 190, 1, 0, 211, 221, 0, 131, 199, 0, 0, 234, 207, 110, 228, 130, 0, 128,
        ]
    );
    let presence = canvas.presence().await;
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&presence[1..])?["changed"],
        1234
    );
    canvas.snapshot().await?;
    assert_eq!(storage::get("canvas-v2.bin").await?.as_ref(), &original);
    assert_eq!(Canvas::load().await?.pixels().await, pixels);

    storage::delete("canvas-v3.bin").await?;
    original[8] = 16;
    storage::put("canvas-v2.bin", original).await?;
    assert!(Canvas::load().await.is_err());
    storage::put("canvas-v2.bin", vec![0; 1_000_007]).await?;
    assert!(Canvas::load().await.is_err());
    Ok(())
}
