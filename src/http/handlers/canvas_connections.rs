use axum::extract::ws::WebSocketUpgrade;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use laravel::prelude::*;

use crate::http::canvas_socket;
use crate::services::{
    canvas::{Canvas, Protocol},
    moderation::Moderation,
};

#[laravel::query]
pub struct Visitor {
    #[default]
    name: String,
    #[default = 0xe50000]
    color: u32,
}

pub async fn show_roster(
    upgrade: WebSocketUpgrade,
    Query(visitor): Query<Visitor>,
    headers: HeaderMap,
    canvas: Inject<Canvas>,
    moderation: Inject<Moderation>,
    request: laravel::http::Request,
) -> Response {
    connect(upgrade, visitor, headers, canvas, moderation, request, Protocol::Roster).await
}

// Serves full rosters to tabs loaded before `/ws/rgb-roster`. Remove once they have reloaded.
pub async fn show_runs(
    upgrade: WebSocketUpgrade,
    Query(visitor): Query<Visitor>,
    headers: HeaderMap,
    canvas: Inject<Canvas>,
    moderation: Inject<Moderation>,
    request: laravel::http::Request,
) -> Response {
    connect(upgrade, visitor, headers, canvas, moderation, request, Protocol::Runs).await
}

// Serves six-byte batches to tabs loaded before `/ws/rgb-runs`. Remove once they have reloaded.
pub async fn show_deflate(
    upgrade: WebSocketUpgrade,
    Query(visitor): Query<Visitor>,
    headers: HeaderMap,
    canvas: Inject<Canvas>,
    moderation: Inject<Moderation>,
    request: laravel::http::Request,
) -> Response {
    connect(
        upgrade,
        visitor,
        headers,
        canvas,
        moderation,
        request,
        Protocol::Deflate,
    )
    .await
}
async fn connect(
    upgrade: WebSocketUpgrade,
    visitor: Visitor,
    headers: HeaderMap,
    canvas: Inject<Canvas>,
    moderation: Inject<Moderation>,
    request: laravel::http::Request,
    protocol: Protocol,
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
    if moderation.banned(ip).await {
        return StatusCode::FORBIDDEN.into_response();
    }

    // Client messages are at most 6 KB, so the default 128 KB read buffer per connection is mostly unused.
    upgrade
        .read_buffer_size(8 * 1024)
        .max_message_size(6144)
        .max_frame_size(6144)
        .on_upgrade(move |socket| async move {
            canvas_socket::serve(socket, &canvas, &moderation, ip, &visitor.name, visitor.color, protocol).await;
        })
}
