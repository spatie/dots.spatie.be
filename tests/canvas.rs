use app::services::canvas::{Canvas, PlacementError, interval};
use app::services::wire::{self, Profile, ReadTick, read_roster, read_tick};
use app::testing::{inflate_batch, inflate_snapshot, snapshot_pixels, upload};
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
    let sync = canvas.subscribe(0).await;
    let mut changes = sync.changes;
    let (initial, _, mut legacy_changes) = canvas.subscribe_legacy().await;
    assert!(snapshot_pixels(&sync.snapshot).iter().all(|&byte| byte == 255));
    assert!(inflate_snapshot(&initial).iter().all(|&byte| byte == 255));

    canvas.place(&[3, 2, 3, 18, 171, 239, 1, 1, 0, 0, 255, 1]).await?;
    canvas.place(&[3, 2, 3, 254, 0, 128, 2, 1, 0, 9, 8, 7]).await?;
    assert!(changes.try_recv().is_err());
    canvas.flush().await;
    assert_eq!(
        read_tick(&changes.recv().await.unwrap()).unwrap(),
        ReadTick {
            changed: 4,
            pixels: vec![(257, [0, 255, 1]), (258, [9, 8, 7]), (197_123, [254, 0, 128])],
            ..ReadTick::default()
        }
    );
    assert_eq!(&legacy_changes.recv().await.unwrap()[..], &[5, 4, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        inflate_batch(&legacy_changes.recv().await.unwrap()),
        [(257, [0, 255, 1]), (258, [9, 8, 7]), (197_123, [254, 0, 128])]
    );
    canvas.flush().await;
    assert!(changes.try_recv().is_err());

    let snapshot = snapshot_pixels(&canvas.subscribe(0).await.snapshot);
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
    let snapshot = snapshot_pixels(&canvas.subscribe(0).await.snapshot);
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
    let (.., mut changes) = canvas.subscribe_legacy().await;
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
    let snapshot = snapshot_pixels(&restored.subscribe(0).await.snapshot);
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
async fn one_tick_carries_names_cursors_leaves_and_pixels(_app: Application) -> laravel::Result<()> {
    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    let (alice, bob, carol) = (canvas.join().await, canvas.join().await, canvas.join().await);
    let anonymous = Profile {
        name: None,
        color: wire::DEFAULT_COLOR,
        position: None,
    };

    let sync = canvas.subscribe(alice).await;
    assert_eq!(&sync.hello[..], &[wire::HELLO, alice as u8, 0, 25]);
    let roster: Vec<_> = sync
        .roster
        .iter()
        .flat_map(|part| read_roster(&part[1..]).unwrap())
        .collect();
    let everyone = [alice, bob, carol].map(|id| (id, Some(anonymous.clone())));
    assert_eq!(roster, everyone);
    let mut changes = sync.changes;
    canvas.flush().await;
    assert_eq!(read_tick(&changes.recv().await.unwrap()).unwrap().roster, everyone);

    assert_eq!(
        canvas.update_profile(alice, " Alice\n ", 0x12abef).await.as_deref(),
        Some("Alice")
    );
    assert_eq!(
        canvas.update_profile(bob, "", wire::DEFAULT_COLOR).await,
        Some(format!("Player {bob}"))
    );
    assert_eq!(canvas.update_profile(bob, "Bob", 0x1000000).await, None);
    canvas.move_cursor(alice, Some((5, 999))).await;
    canvas.move_cursor(bob, Some((300, 2))).await;
    canvas.leave(carol).await;
    canvas.place(&[1, 0, 0, 0, 0, 0]).await?;
    canvas.flush().await;
    let named = Profile {
        name: Some("Alice".into()),
        color: 0x12abef,
        position: Some((5, 999)),
    };
    assert_eq!(
        read_tick(&changes.recv().await.unwrap()).unwrap(),
        ReadTick {
            interval: None,
            changed: 1,
            roster: vec![(alice, Some(named)), (carol, None)],
            cursors: vec![(bob, Some((300, 2)))],
            pixels: vec![(1, [0, 0, 0])],
        }
    );
    canvas.flush().await;
    assert!(changes.try_recv().is_err());
    Ok(())
}

#[laravel::test(app = storage_app)]
async fn a_crowd_takes_turns_moving_cursors_and_gets_fewer_broadcasts(_app: Application) -> laravel::Result<()> {
    assert_eq!([1, 2500, 2501, 10_000].map(interval), [25, 25, 50, 100]);

    storage::fake("local")?;
    let canvas = Canvas::load().await?;
    for _ in 0..300 {
        canvas.join().await;
    }
    canvas.flush().await;
    let mut changes = canvas.subscribe(1).await.changes;
    for id in 1..=300 {
        canvas.move_cursor(id, Some((id as u16, 7))).await;
    }
    canvas.flush().await;
    let first = read_tick(&changes.recv().await.unwrap()).unwrap().cursors;
    canvas.flush().await;
    let second = read_tick(&changes.recv().await.unwrap()).unwrap().cursors;
    assert_eq!(first.len(), 256);
    assert_eq!(first[255], (256, Some((256, 7))));
    assert_eq!((second.len(), second[0].0, second[43].0), (44, 257, 300));
    Ok(())
}

#[laravel::test]
async fn the_socket_syncs_acks_uploads_and_keeps_the_latest_presence(app: Application) -> laravel::Result<()> {
    app.boot().await?;
    let canvas = app.resolve::<Canvas>().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, app.into_router()).await });
    let mut request = format!("ws://{address}/ws/v4").into_client_request()?;
    request
        .headers_mut()
        .insert("Origin", format!("http://{address}").parse()?);
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await?;

    let mut received = Vec::new();
    while received
        .last()
        .is_none_or(|part: &axum::body::Bytes| part[0] != wire::SNAPSHOT_END)
    {
        let Message::Binary(bytes) = socket.next().await.unwrap()? else {
            continue;
        };
        received.push(bytes);
    }
    assert_eq!(received[0][0], wire::HELLO);
    let visitor = u32::from(received[0][1]);
    assert_eq!(read_roster(&received[1][1..]).unwrap()[0].0, visitor);
    assert_eq!(snapshot_pixels(&received[2..]).len(), 3_000_000);

    let cursor = |x: u32, y: u32| {
        let packed = (x | y << 10).to_le_bytes();
        Message::Binary(vec![wire::CURSOR, packed[0], packed[1], packed[2]].into())
    };
    let profile = |name: &str, color: u32| {
        let mut message = vec![wire::PROFILE];
        message.extend_from_slice(&color.to_be_bytes()[1..]);
        message.extend_from_slice(name.as_bytes());
        Message::Binary(message.into())
    };
    let pixels: Vec<_> = (998_976..1_000_000).map(|index| (index, [18, 171, 239])).collect();
    socket.feed(Message::Binary(upload(&pixels).into())).await?;
    // 1024 unrelated pixels make an upload that is longer than the socket's 4 KiB read buffer.
    let noise: Vec<_> = (0..1024)
        .map(|index| (index * 900, [index as u8, (index >> 8) as u8, 77]))
        .collect();
    assert!(upload(&noise).len() > 7000);
    socket.feed(Message::Binary(upload(&noise).into())).await?;
    socket.feed(cursor(10, 20)).await?;
    socket.feed(profile("Before", 0xe50000)).await?;
    socket.feed(profile("Latest", 0x12abef)).await?;
    socket.feed(cursor(123, 394)).await?;
    socket.flush().await?;

    let acked = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if let Message::Binary(bytes) = socket.next().await.unwrap().unwrap()
                && bytes[0] == wire::ACK
            {
                return bytes;
            }
        }
    })
    .await
    .expect("An upload is acked even when no broadcast follows");
    assert_eq!(&acked[..], &[wire::ACK, 2]);
    let presence: serde_json::Value = serde_json::from_slice(&canvas.presence().await[1..])?;
    socket.close(None).await?;
    server.abort();

    let visitor = presence["visitors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == visitor)
        .expect("The visitor is in the roster");
    assert_eq!(visitor["name"], "Latest");
    assert_eq!(
        (&visitor["x"], &visitor["y"], &visitor["color"]),
        (&json!(123), &json!(394), &json!(0x12abef))
    );
    assert_eq!(&canvas.pixels().await[2_999_997..], &[18, 171, 239]);
    assert_eq!(&canvas.pixels().await[8100..8103], &[3, 0, 77]);
    Ok(())
}
