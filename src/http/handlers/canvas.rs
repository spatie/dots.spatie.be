use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use laravel::prelude::*;
use serde_json::json;
use tokio::sync::broadcast;

use crate::services::canvas::{COOLDOWN, Canvas, PALETTE, PlacementError, SIZE};

pub async fn show() -> Html<&'static str> {
    Html(include_str!("../../../resources/views/canvas.html"))
}

pub async fn config() -> Json<serde_json::Value> {
    Json(json!({ "size": SIZE, "palette": PALETTE, "cooldown": COOLDOWN.as_millis() }))
}

pub async fn connect(
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
    session: Session,
    canvas: Inject<Canvas>,
) -> Response {
    let origin_host = headers
        .get(header::ORIGIN)
        .and_then(|origin| origin.to_str().ok())
        .and_then(|origin| origin.parse::<axum::http::Uri>().ok())
        .and_then(|origin| origin.authority().map(|host| host.as_str().to_owned()));
    let host = headers.get(header::HOST).and_then(|host| host.to_str().ok());
    if origin_host.as_deref() != host || host.is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }

    let session = session.id();
    upgrade
        .max_message_size(64)
        .max_frame_size(64)
        .on_upgrade(move |socket| serve(socket, canvas, session))
}

async fn serve(mut socket: WebSocket, canvas: Inject<Canvas>, session: String) {
    let (snapshot, mut changes) = canvas.subscribe().await;
    if !send(&mut socket, Message::Binary(snapshot)).await {
        return;
    }

    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if !send(&mut socket, Message::Ping(Vec::new().into())).await { break; }
            }
            change = changes.recv() => {
                let data = match change {
                    Ok(data) => data,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let (snapshot, receiver) = canvas.subscribe().await;
                        changes = receiver;
                        snapshot
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                if !send(&mut socket, Message::Binary(data)).await { break; }
            }
            message = socket.recv() => {
                match message {
                    Some(Ok(Message::Binary(data))) if data.len() == 4 => {
                        let index = u32::from_le_bytes([data[0], data[1], data[2], 0]) as usize;
                        let remaining = match canvas.place(&session, index, data[3]).await {
                            Ok(()) => COOLDOWN.as_millis() as u16,
                            Err(PlacementError::Cooldown(remaining)) => remaining,
                            Err(PlacementError::Invalid) => break,
                        };
                        let remaining = remaining.to_le_bytes();
                        if !send(&mut socket, Message::Binary(vec![2, remaining[0], remaining[1]].into())).await { break; }
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Ping(_))) => {}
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
