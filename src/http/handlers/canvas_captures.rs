use laravel::prelude::*;

use crate::services::canvas_history::CanvasHistory;

#[laravel::query]
pub struct HistoryQuery {
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    before: Option<i64>,
}

pub async fn index(history: Inject<CanvasHistory>, Query(query): Query<HistoryQuery>) -> Response {
    Json(history.captures(query.page, query.before).await).with_header("cache-control", "no-store")
}

pub async fn show(history: Inject<CanvasHistory>, Params(captured_at): Params<i64>) -> laravel::Result<Response> {
    Ok(history.image(captured_at).await?.with_headers([
        ("content-type", "image/png"),
        ("cache-control", "public, max-age=31536000, immutable"),
        ("x-content-type-options", "nosniff"),
    ]))
}
