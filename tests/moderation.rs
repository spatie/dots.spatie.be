use std::net::SocketAddr;

use app::services::{canvas::Canvas, canvas_history::CanvasHistory, moderation::Moderation};
use futures_util::{SinkExt, StreamExt};
use laravel::{
    storage,
    testing::prelude::*,
    time::{Timestamp, ToSpan},
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

fn moderation_app() -> Application {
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
            app.singleton(async |_| Moderation::load().await);
        })
        .with_commands(|commands, _| {
            commands.add::<app::services::moderation::moderate>();
        })
        .with_routing(|routing, _| {
            routing.web(app::routes::web::routes);
        })
        .create()
}

#[laravel::test(app = moderation_app)]
async fn private_sender_images_survive_other_players_evicting_recent_batches(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let canvas = app.resolve::<Canvas>().await;
    let history = app.resolve::<CanvasHistory>().await;
    let moderation = app.resolve::<Moderation>().await;
    moderation
        .record(1, "192.0.2.1".parse()?, "First".into(), &[3, 2, 0, 18, 171, 239], true)
        .await;
    for _ in 0..129 {
        moderation
            .record(2, "192.0.2.2".parse()?, "Busy".into(), &[7, 0, 0, 22, 33, 44], true)
            .await;
    }
    moderation.refresh(&canvas, &history).await?;
    let recent: serde_json::Value = storage::json("moderation/activity.json").await?;
    assert!(
        recent["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["ip"] == "192.0.2.2")
    );
    let bytes = storage::get("moderation/evidence/192.0.2.1.png").await?;
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info()?;
    assert_eq!(reader.info().color_type, png::ColorType::Rgba);
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels)?;
    assert_eq!(&pixels[515 * 4..516 * 4], &[18, 171, 239, 255]);
    assert_eq!(&pixels[7 * 4..8 * 4], &[0, 0, 0, 0]);
    app.command("canvas:moderate evidence").await.assert_successful();
    app.command("canvas:moderate evidence 192.0.2.1")
        .await
        .assert_successful();
    Ok(())
}

#[laravel::test(app = moderation_app)]
async fn archive_removal_preserves_unselected_captures_and_survives_restart(app: Application) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let canvas = app.resolve::<Canvas>().await;
    let history = app.resolve::<CanvasHistory>().await;
    let moderation = app.resolve::<Moderation>().await;
    app.travel_to("2026-12-05T05:30:00Z".parse::<Timestamp>()?);
    let first = laravel::now().timestamp().as_second();
    for n in 0..5 {
        canvas.place(&[0, 0, 0, n, 1, 2]).await?;
        history.capture(&canvas).await?;
        app.travel(10.minutes());
    }
    app.command(&format!(
        "canvas:moderate delete-captures {} {}",
        first + 600,
        first + 659
    ))
    .await
    .assert_successful();
    app.command(&format!(
        "canvas:moderate delete-captures {} {}",
        first + 1800,
        first + 2400
    ))
    .await
    .assert_successful();
    moderation.refresh(&canvas, &history).await?;
    let expected = vec![first, first + 1200];
    assert_eq!(history.capture_times().await, expected);
    assert_eq!(CanvasHistory::load().await?.capture_times().await, expected);
    for at in [first + 600, first + 1800, first + 2400] {
        assert!(history.image(at).await.is_err());
        assert!(!storage::exists(&format!("history/{at}.png")).await?);
    }
    assert!(!history.image(first + 1200).await?.is_empty());
    moderation.refresh(&canvas, &history).await?;
    assert_eq!(history.capture_times().await, expected);
    Ok(())
}

#[laravel::test(app = moderation_app)]
async fn a_clear_broadcasts_and_persists_white_without_replaying_after_restart(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    let canvas = app.resolve::<Canvas>().await;
    let history = app.resolve::<CanvasHistory>().await;
    let moderation = app.resolve::<Moderation>().await;
    canvas.place(&[7, 0, 0, 18, 171, 239]).await?;
    let (.., mut updates) = canvas.subscribe().await;
    app.command("canvas:moderate clear").await.assert_successful();
    moderation.refresh(&canvas, &history).await?;
    let clear = updates.recv().await?;
    assert!(app::testing::inflate_snapshot(&clear).iter().all(|byte| *byte == 255));
    assert!(Canvas::load().await?.pixels().await.iter().all(|byte| *byte == 255));
    canvas.place(&[8, 0, 0, 21, 43, 65]).await?;
    canvas.snapshot().await?;
    Moderation::load().await?.refresh(&canvas, &history).await?;
    assert_eq!(&canvas.pixels().await[24..27], &[21, 43, 65]);
    Ok(())
}

#[laravel::test(app = moderation_app)]
async fn submissions_have_private_server_ip_evidence_and_bans_cover_existing_connections(
    app: Application,
) -> laravel::Result<()> {
    let _disk = storage::fake("local")?;
    app.boot().await?;
    let canvas = app.resolve::<Canvas>().await;
    let history = app.resolve::<CanvasHistory>().await;
    let moderation = app.resolve::<Moderation>().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let router = app.clone().into_router();
    let server =
        tokio::spawn(
            async move { axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await },
        );
    let make_request = || {
        let mut request = format!("ws://{address}/ws/rgb-roster").into_client_request().unwrap();
        request
            .headers_mut()
            .insert("Origin", format!("http://{address}").parse().unwrap());
        request
            .headers_mut()
            .insert("X-Forwarded-For", "203.0.113.75".parse().unwrap());
        request
    };
    let (mut socket, _) = tokio_tungstenite::connect_async(make_request()).await?;
    socket.send(Message::Binary(vec![7, 0, 0, 18, 171, 239].into())).await?;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while let Some(message) = socket.next().await {
            if let Message::Binary(bytes) = message? {
                if bytes[0] == 3 {
                    assert!(!String::from_utf8_lossy(&bytes).contains("127.0.0.1"));
                }
                if bytes[0] == 2 {
                    break;
                }
            }
        }
        Ok::<_, tokio_tungstenite::tungstenite::Error>(())
    })
    .await??;
    moderation.refresh(&canvas, &history).await?;
    let activity: serde_json::Value = storage::json("moderation/activity.json").await?;
    assert_eq!(activity["events"][0]["ip"], "127.0.0.1");
    assert_eq!(activity["events"][0]["data"], json!([7, 0, 0, 18, 171, 239]));
    app.command("canvas:moderate ban 127.0.0.1").await.assert_successful();
    moderation.refresh(&canvas, &history).await?;
    let handshake = tokio_tungstenite::connect_async(make_request()).await.unwrap_err();
    assert!(matches!(handshake, tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == 403));
    socket.send(Message::Binary(vec![7, 0, 0, 1, 2, 3].into())).await?;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while let Some(message) = socket.next().await {
            if matches!(message?, Message::Close(_)) {
                break;
            }
        }
        Ok::<_, tokio_tungstenite::tungstenite::Error>(())
    })
    .await??;
    assert_eq!(&canvas.pixels().await[21..24], &[18, 171, 239]);
    app.command("canvas:moderate unban 127.0.0.1").await.assert_successful();
    app.command("canvas:moderate ban 127.0.0.255/24")
        .await
        .assert_successful();
    moderation.refresh(&canvas, &history).await?;
    let handshake = tokio_tungstenite::connect_async(make_request()).await.unwrap_err();
    assert!(matches!(handshake, tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == 403));
    app.command("canvas:moderate unban 127.0.0.0/24")
        .await
        .assert_successful();
    app.command("canvas:moderate pause").await.assert_successful();
    moderation.refresh(&canvas, &history).await?;
    let (mut paused, _) = tokio_tungstenite::connect_async(make_request()).await?;
    paused.send(Message::Binary(vec![8, 0, 0, 9, 8, 7].into())).await?;
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while let Some(message) = paused.next().await {
            if matches!(message?, Message::Close(_)) {
                break;
            }
        }
        Ok::<_, tokio_tungstenite::tungstenite::Error>(())
    })
    .await??;
    assert_eq!(&canvas.pixels().await[24..27], &[255, 255, 255]);
    assert!(Moderation::load().await?.paused().await);
    server.abort();
    Ok(())
}
