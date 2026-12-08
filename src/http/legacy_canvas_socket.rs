//! The `/ws/rgb-runs` protocol, for tabs loaded before `/ws/v4`. Remove once they have reloaded.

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

// A connection applies at most one presence update per interval; the latest one waits and is never dropped.
const PRESENCE_INTERVAL: Duration = Duration::from_millis(50);

pub async fn serve(socket: WebSocket, canvas: &Canvas, moderation: &Moderation, ip: IpAddr) {
    let visitor = canvas.join().await;
    tracing::info!(visitor, %ip, "Canvas connection joined");
    if let Err(error) = run(socket, canvas, visitor, moderation, ip).await {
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
) -> Result<(), Error> {
    let subscribe = async || canvas.subscribe_legacy().await;
    let (snapshot, presence, mut changes) = subscribe().await;
    send(&mut socket, Message::Binary(snapshot)).await?;

    let mut identity = vec![4];
    identity.extend_from_slice(&visitor.to_le_bytes());
    send(&mut socket, Message::Binary(identity.into())).await?;
    send(&mut socket, Message::Binary(presence)).await?;

    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
    // Armed only while an update waits, so an idle connection has no timer of its own.
    let presence_due = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(presence_due);
    let mut presence_allowed = tokio::time::Instant::now();
    let mut pending_presence: Option<Utf8Bytes> = None;
    let mut name = canvas.visitor_name(visitor).await;
    let mut last_pong = Instant::now();
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if last_pong.elapsed() > Duration::from_secs(20) || moderation.banned(ip) { break; }
                send(&mut socket, Message::Ping(Vec::new().into())).await?;
            }
            () = &mut presence_due, if pending_presence.is_some() => {
                if let Some(message) = pending_presence.take()
                    && !update_presence(canvas, visitor, &message, &mut name).await { break; }
                presence_allowed = tokio::time::Instant::now() + PRESENCE_INTERVAL;
            }
            change = changes.recv() => {
                let data = match change {
                    Ok(data) => data,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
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
                        if moderation.blocks(ip) {
                            moderation.record(visitor, ip, &name, &data, false).await;
                            send(&mut socket, Message::Close(None)).await?;
                            break;
                        }
                        if canvas.place(&data).await.is_err() { break; }
                        moderation.record(visitor, ip, &name, &data, true).await;
                        send(&mut socket, Message::Binary(vec![2].into())).await?;
                    }
                    Some(Ok(Message::Text(data))) => {
                        let now = tokio::time::Instant::now();
                        if pending_presence.is_none() && now >= presence_allowed {
                            if !update_presence(canvas, visitor, &data, &mut name).await { break; }
                            presence_allowed = now + PRESENCE_INTERVAL;
                        } else {
                            if pending_presence.is_none() {
                                presence_due.as_mut().reset(presence_allowed);
                            }
                            pending_presence = Some(data);
                        }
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

// `name` is the connection's copy of the visitor's stored name, refreshed only when the client sends another one.
async fn update_presence(canvas: &Canvas, visitor: u32, message: &str, name: &mut String) -> bool {
    let Ok(input) = serde_json::from_str::<serde_json::Value>(message) else {
        return false;
    };
    let Some(sent_name) = input["name"].as_str() else {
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
    if !canvas.update_visitor(visitor, sent_name, position, color).await {
        return false;
    }
    if sent_name != name {
        *name = canvas.visitor_name(visitor).await;
    }
    true
}

async fn send(socket: &mut WebSocket, message: Message) -> Result<(), Error> {
    tokio::time::timeout(Duration::from_secs(5), socket.send(message))
        .await
        .map_err(Error::new)?
}
