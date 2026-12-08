use axum::extract::{Query, ws::WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use laravel::prelude::*;

use crate::http::canvas_socket;
use crate::services::{
    canvas::{Canvas, Protocol},
    moderation::Moderation,
};

#[derive(serde::Deserialize)]
pub struct Visitor {
    #[serde(default)]
    name: String,
    #[serde(default = "default_color")]
    color: u32,
}

fn default_color() -> u32 {
    0xe50000
}

impl Default for Visitor {
    fn default() -> Self {
        Self {
            name: String::new(),
            color: default_color(),
        }
    }
}

pub async fn show(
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
        Protocol::RosterChanges,
    )
    .await
}

// Serves full rosters to tabs loaded before `/ws/rgb-roster`. Remove once they have reloaded.
pub async fn show_runs(
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
    canvas: Inject<Canvas>,
    moderation: Inject<Moderation>,
    request: laravel::http::Request,
) -> Response {
    connect(
        upgrade,
        Visitor::default(),
        headers,
        canvas,
        moderation,
        request,
        Protocol::Runs,
    )
    .await
}

// Serves six-byte batches to tabs loaded before `/ws/rgb-runs`. Remove once they have reloaded.
pub async fn show_legacy(
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
    canvas: Inject<Canvas>,
    moderation: Inject<Moderation>,
    request: laravel::http::Request,
) -> Response {
    connect(
        upgrade,
        Visitor::default(),
        headers,
        canvas,
        moderation,
        request,
        Protocol::SixByte,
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

    upgrade
        .max_message_size(6144)
        .max_frame_size(6144)
        .on_upgrade(move |socket| async move {
            canvas_socket::serve(
                socket,
                &canvas,
                &moderation,
                ip,
                (&visitor.name, visitor.color),
                protocol,
            )
            .await;
        })
}
