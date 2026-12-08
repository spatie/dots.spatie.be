use app::services::canvas::{Canvas, PlacementError, Protocol};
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
    let mut request = format!("ws://{address}/ws/rgb-roster?name=Zed&color=1193046").into_client_request()?;
    request
        .headers_mut()
        .insert("Origin", format!("http://{address}").parse()?);
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await?;

    let initial = socket.next().await.unwrap()?;
    assert!(matches!(initial, Message::Binary(bytes) if inflate_snapshot(&bytes).len() == 3_000_000));
    let _identity = socket.next().await.unwrap()?;
    let Message::Binary(roster) = socket.next().await.unwrap()? else {
        panic!("Expected the roster")
    };
    let roster: serde_json::Value = serde_json::from_slice(&roster[1..])?;
    assert_eq!(roster["visitors"][0]["name"], "Zed");
    assert_eq!(roster["visitors"][0]["color"], 0x123456);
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
    let (initial, _, mut changes) = canvas.subscribe(Protocol::Roster).await;
    let (_, _, mut runs_changes) = canvas.subscribe(Protocol::Runs).await;
    let (_, _, mut legacy_changes) = canvas.subscribe(Protocol::Deflate).await;
    assert!(inflate_snapshot(&initial).iter().all(|&byte| byte == 255));

    canvas.place(&[3, 2, 3, 18, 171, 239, 1, 1, 0, 0, 255, 1]).await?;
    canvas.place(&[3, 2, 3, 254, 0, 128, 2, 1, 0, 9, 8, 7]).await?;
    assert!(changes.try_recv().is_err());
    canvas.flush().await;
    let batch = changes.recv().await.unwrap();
    assert_eq!(
        inflate_batch(&batch),
        [(257, [0, 255, 1]), (258, [9, 8, 7]), (197_123, [254, 0, 128])]
    );
    assert_eq!(runs_changes.recv().await.unwrap(), batch);
    assert_eq!(
        &legacy_changes.recv().await.unwrap()[..],
        &[1, 1, 1, 0, 0, 255, 1, 2, 1, 0, 9, 8, 7, 3, 2, 3, 254, 0, 128]
    );
    canvas.flush_cursors().await;
    assert_eq!(&changes.recv().await.unwrap()[..], &[5, 4, 0, 0, 0, 0, 0, 0, 0]);

    let snapshot = inflate_snapshot(&canvas.subscribe(Protocol::Roster).await.0);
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
    let snapshot = inflate_snapshot(&canvas.subscribe(Protocol::Roster).await.0);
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
    let alice = canvas.join("", 0xe50000).await;
    let bob = canvas.join("", 0xe50000).await;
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
async fn roster_changes_list_joined_renamed_and_left_visitors(_app: Application) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    let (.., mut changes) = canvas.subscribe(Protocol::Roster).await;
    let (.., mut runs_changes) = canvas.subscribe(Protocol::Runs).await;
    let alice = canvas.join(" Alice\n", 0x12abef).await;
    let bob = canvas.join("", 0xe50000).await;
    canvas.flush().await;
    let roster = changes.recv().await.unwrap();
    assert_eq!(roster[0], 6);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&roster[1..])?,
        json!({"visitors": [
            {"id": alice, "name": "Alice", "x": null, "y": null, "color": 0x12abef},
            {"id": bob, "name": format!("Player {bob}"), "x": null, "y": null, "color": 0xe50000},
        ], "left": []})
    );
    let full_roster = runs_changes.recv().await.unwrap();
    assert_eq!(full_roster[0], 3);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&full_roster[1..])?["visitors"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    canvas.leave(bob).await;
    assert!(canvas.update_visitor(alice, "Al", Some((6, 999)), 0x12abef).await);
    canvas.flush().await;
    let roster: serde_json::Value = serde_json::from_slice(&changes.recv().await.unwrap()[1..])?;
    assert_eq!(
        roster,
        json!({"visitors": [{"id": alice, "name": "Al", "x": 6, "y": 999, "color": 0x12abef}], "left": [bob]})
    );
    canvas.flush().await;
    assert!(changes.try_recv().is_err());
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn cursor_updates_send_the_64_longest_waiting_cursors(_app: Application) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    let alice = canvas.join("Alice", 0xe50000).await;
    let mut others = Vec::new();
    for _ in 0..70 {
        others.push(canvas.join("", 0xe50000).await);
    }
    let (.., mut changes) = canvas.subscribe(Protocol::Roster).await;
    let move_others = async |y| {
        for (i, &id) in others.iter().enumerate() {
            assert!(
                canvas
                    .update_visitor(id, &format!("Player {id}"), Some((i as u16, y)), 0xe50000)
                    .await
            );
        }
    };
    let mut flush_cursors = async || {
        canvas.flush_cursors().await;
        let cursors = changes.recv().await.unwrap();
        assert_eq!(&cursors[..9], &[5, 1, 0, 0, 0, 0, 0, 0, 0]);
        cursors[9..]
            .chunks(8)
            .map(|c| {
                let id = u32::from_le_bytes(c[..4].try_into().unwrap());
                (id, u16::from_le_bytes([c[4], c[5]]), u16::from_le_bytes([c[6], c[7]]))
            })
            .collect::<Vec<_>>()
    };
    canvas.place(&[1, 0, 0, 0, 0, 0]).await?;

    assert!(canvas.update_visitor(alice, "Alice", Some((5, 999)), 0xe50000).await);
    move_others(7).await;
    move_others(8).await;
    let sent = flush_cursors().await;
    assert_eq!(sent.len(), 64);
    assert_eq!(sent[0], (alice, 5, 999));
    assert_eq!(sent[1], (others[0], 0, 8));
    assert_eq!(sent[63].0, others[62]);

    // Alice hides her cursor while everyone else keeps moving; the hide still goes out before their newer moves.
    assert!(canvas.update_visitor(alice, "Alice", None, 0xe50000).await);
    move_others(9).await;
    let sent = flush_cursors().await;
    assert_eq!(sent[..7].iter().map(|c| c.0).collect::<Vec<_>>(), others[63..]);
    assert_eq!(sent[7], (alice, u16::MAX, u16::MAX));
    assert_eq!(sent[8].0, others[0]);
    assert_eq!(flush_cursors().await.len(), 7);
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
    let snapshot = inflate_snapshot(&restored.subscribe(Protocol::Roster).await.0);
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
