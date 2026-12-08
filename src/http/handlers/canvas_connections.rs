use axum::extract::ws::WebSocketUpgrade;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use laravel::prelude::*;

use crate::http::{canvas_socket, legacy_canvas_socket};
use crate::services::{canvas::Canvas, moderation::Moderation};

pub async fn show(
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
    canvas: Inject<Canvas>,
    moderation: Inject<Moderation>,
    request: laravel::http::Request,
) -> Response {
    connect(upgrade, headers, canvas, moderation, request, false).await
}

// Serves `/ws/rgb-runs` to tabs loaded before `/ws/v4`. Remove once they have reloaded.
pub async fn show_legacy(
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
    canvas: Inject<Canvas>,
    moderation: Inject<Moderation>,
    request: laravel::http::Request,
) -> Response {
    connect(upgrade, headers, canvas, moderation, request, true).await
}

async fn connect(
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
    canvas: Inject<Canvas>,
    moderation: Inject<Moderation>,
    request: laravel::http::Request,
    legacy: bool,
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
    let ip = request.ip();
    if moderation.banned(ip) {
        return StatusCode::FORBIDDEN.into_response();
    }

    // The defaults reserve 128 KiB per connection for each buffer. An upload of 1024 pixels is at most 8195 bytes,
    // and the small write buffer only joins an ack and a broadcast into one write.
    upgrade
        .max_message_size(12 * 1024)
        .max_frame_size(12 * 1024)
        .read_buffer_size(4 * 1024)
        .write_buffer_size(1024)
        .on_upgrade(move |socket| async move {
            if legacy {
                legacy_canvas_socket::serve(socket, &canvas, &moderation, ip).await;
            } else {
                canvas_socket::serve(socket, &canvas, &moderation, ip).await;
            }
        })
}
