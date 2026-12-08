use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

use axum::Error;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket};
use tokio::sync::broadcast;

use crate::services::{
    canvas::{Canvas, SIZE},
    moderation::Moderation,
};

pub async fn serve(
    socket: WebSocket,
    canvas: &Canvas,
    moderation: &Moderation,
    ip: IpAddr,
    (name, color): (&str, u32),
    legacy: bool,
) {
    let visitor = canvas.join(name, color).await;
    tracing::info!(visitor, %ip, "Canvas connection joined");
    if let Err(error) = run(socket, canvas, visitor, moderation, ip, legacy).await {
        tracing::debug!(visitor, %error, "Canvas connection ended");
    }
    canvas.leave(visitor).await;
}

async fn run(
    mut socket: WebSocket,
    canvas: &Canvas,
    visitor: u32,
    moderation: &Moderation,
    ip: IpAddr,
    legacy: bool,
) -> Result<(), Error> {
    let subscribe = async || {
        if legacy {
            canvas.subscribe_legacy().await
        } else {
            canvas.subscribe().await
        }
    };
    let (snapshot, presence, mut changes) = subscribe().await;
    send(&mut socket, Message::Binary(snapshot)).await?;

    let mut identity = vec![4];
    identity.extend_from_slice(&visitor.to_le_bytes());
    send(&mut socket, Message::Binary(identity.into())).await?;
    send(&mut socket, Message::Binary(presence)).await?;

    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
    // Presence is applied at most every 50 ms, with a timer armed only while an update waits, so idle tabs cost no wakeups.
    let mut pending_presence: Option<Utf8Bytes> = None;
    let mut next_presence = tokio::time::Instant::now();
    let mut last_pong = Instant::now();
    let mut last_lag: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if last_pong.elapsed() > Duration::from_secs(20) || moderation.banned(ip).await { break; }
                send(&mut socket, Message::Ping(Vec::new().into())).await?;
            }
            _ = tokio::time::sleep_until(next_presence), if pending_presence.is_some() => {
                next_presence = tokio::time::Instant::now() + Duration::from_millis(50);
                if let Some(message) = pending_presence.take()
                    && !update_presence(canvas, visitor, &message).await { break; }
            }
            change = changes.recv() => {
                let data = match change {
                    Ok(data) => data,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // A second lag soon after a resync means this client can't keep up; resending the board would only add load.
                        if last_lag.is_some_and(|at| at.elapsed() < Duration::from_secs(30)) { break; }
                        last_lag = Some(Instant::now());
                        let (snapshot, presence, receiver) = subscribe().await;
                        changes = receiver;
                        send(&mut socket, Message::Binary(presence)).await?;
                        snapshot
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                send(&mut socket, Message::Binary(data)).await?;
            }
            message = socket.recv() => {
                match message {
                    Some(Ok(Message::Binary(data))) => {
                        let blocked = moderation.banned(ip).await || moderation.paused().await;
                        if blocked {
                            moderation.record(visitor, ip, canvas.visitor_name(visitor).await, &data, false).await;
                            send(&mut socket, Message::Close(None)).await?;
                            break;
                        }
                        if canvas.place(&data).await.is_err() { break; }
                        moderation.record(visitor, ip, canvas.visitor_name(visitor).await, &data, true).await;
                        send(&mut socket, Message::Binary(vec![2].into())).await?;
                    }
                    Some(Ok(Message::Text(data))) => {
                        pending_presence = Some(data);
                    }
                    Some(Ok(Message::Pong(_))) => { last_pong = Instant::now(); }
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(Message::Close(_))) => {
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                    _ => break,
                }
            }
        }
    }
    Ok(())
}

async fn update_presence(canvas: &Canvas, visitor: u32, message: &str) -> bool {
    let Ok(input) = serde_json::from_str::<serde_json::Value>(message) else {
        return false;
    };
    let Some(name) = input["name"].as_str() else {
        return false;
    };
    let Some(color) = input["color"].as_u64().and_then(|n| u32::try_from(n).ok()) else {
        return false;
    };
    let position = match (input["x"].as_u64(), input["y"].as_u64()) {
        (Some(x), Some(y)) if x < SIZE as u64 && y < SIZE as u64 => Some((x as u16, y as u16)),
        (None, None) if input["x"].is_null() && input["y"].is_null() => None,
        _ => return false,
    };
    canvas.update_visitor(visitor, name, position, color).await
}

async fn send(socket: &mut WebSocket, message: Message) -> Result<(), Error> {
    tokio::time::timeout(Duration::from_secs(5), socket.send(message))
        .await
        .map_err(Error::new)?
}
