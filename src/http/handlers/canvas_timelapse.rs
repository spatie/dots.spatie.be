use axum::response::Html;
use laravel::prelude::*;
use serde_json::json;

use crate::services::canvas_timelapse::CanvasTimelapse;

#[laravel::query]
pub struct PlaylistQuery {
    from: i64,
}

pub async fn show() -> Html<&'static str> {
    Html(include_str!("../../../resources/views/timelapse.html"))
}

pub async fn index(timelapse: Inject<CanvasTimelapse>) -> Response {
    let spans = timelapse.spans().await;
    Json(json!({
        "from": spans.first().map(|span| span.0),
        "until": spans.last().map(|span| span.1),
        "spans": spans,
        "now": laravel::now().timestamp().as_second(),
    }))
    .with_header("cache-control", "no-store")
}

pub async fn playlist(
    timelapse: Inject<CanvasTimelapse>,
    Query(query): Query<PlaylistQuery>,
) -> laravel::Result<Response> {
    Ok(timelapse.playlist(query.from).await?.with_headers([
        ("content-type", "application/vnd.apple.mpegurl"),
        ("cache-control", "no-store"),
    ]))
}

pub async fn segment(timelapse: Inject<CanvasTimelapse>, Params(started_at): Params<i64>) -> laravel::Result<Response> {
    Ok(timelapse
        .segment(started_at)
        .await?
        .with_header("cache-control", "public, max-age=31536000, immutable"))
}
