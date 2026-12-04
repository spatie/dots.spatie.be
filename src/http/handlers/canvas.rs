use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use laravel::prelude::*;
use serde_json::json;
use tokio::sync::broadcast;

use crate::services::canvas::{Canvas, PALETTE, SIZE};

pub async fn show() -> Html<&'static str> {
    Html(include_str!("../../../resources/views/canvas.html"))
}

pub async fn config() -> Json<serde_json::Value> {
    Json(json!({ "size": SIZE, "palette": PALETTE }))
}

pub async fn connect(upgrade: WebSocketUpgrade, headers: HeaderMap, canvas: Inject<Canvas>) -> Response {
    let origin_host = headers
        .get(header::ORIGIN)
        .and_then(|origin| origin.to_str().ok())
        .and_then(|origin| origin.parse::<axum::http::Uri>().ok())
        .and_then(|origin| origin.authority().map(|host| host.as_str().to_owned()));
    let host = headers.get(header::HOST).and_then(|host| host.to_str().ok());
    if origin_host.as_deref() != host || host.is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }

    upgrade
        .max_message_size(4096)
        .max_frame_size(4096)
        .on_upgrade(move |socket| async move {
            let visitor = canvas.join().await;
            serve(socket, &canvas, visitor).await;
            canvas.leave(visitor).await;
        })
}

async fn serve(mut socket: WebSocket, canvas: &Canvas, visitor: u32) {
    let (snapshot, mut changes) = canvas.subscribe().await;
    if !send(&mut socket, Message::Binary(snapshot)).await {
        return;
    }
    let mut identity = vec![4];
    identity.extend_from_slice(&visitor.to_le_bytes());
    if !send(&mut socket, Message::Binary(identity.into())).await
        || !send(&mut socket, Message::Binary(canvas.presence().await)).await
    {
        return;
    }

    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
    let mut last_pong = Instant::now();
    let mut last_presence: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if last_pong.elapsed() > Duration::from_secs(20) { break; }
                if !send(&mut socket, Message::Ping(Vec::new().into())).await { break; }
            }
            change = changes.recv() => {
                let data = match change {
                    Ok(data) => data,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let (snapshot, receiver) = canvas.subscribe().await;
                        changes = receiver;
                        if !send(&mut socket, Message::Binary(canvas.presence().await)).await { break; }
                        snapshot
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                if !send(&mut socket, Message::Binary(data)).await { break; }
            }
            message = socket.recv() => {
                match message {
                    Some(Ok(Message::Binary(data))) => {
                        if canvas.place(&data).await.is_err() { break; }
                        if !send(&mut socket, Message::Binary(vec![2].into())).await { break; }
                    }
                    Some(Ok(Message::Text(data))) => {
                        if last_presence.is_some_and(|last| last.elapsed() < Duration::from_millis(40)) { continue; }
                        let Ok(input) = serde_json::from_str::<serde_json::Value>(&data) else { break; };
                        let Some(name) = input["name"].as_str() else { break; };
                        let Some(color) = input["color"].as_u64().and_then(|n| u8::try_from(n).ok()) else { break; };
                        let position = match (input["x"].as_u64(), input["y"].as_u64()) {
                            (Some(x), Some(y)) if x < SIZE as u64 && y < SIZE as u64 => Some((x as u16, y as u16)),
                            (None, None) if input["x"].is_null() && input["y"].is_null() => None,
                            _ => break,
                        };
                        if !canvas.update_visitor(visitor, name, position, color).await { break; }
                        last_presence = Some(Instant::now());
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
}

async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(5), socket.send(message)).await,
        Ok(Ok(()))
    )
}
