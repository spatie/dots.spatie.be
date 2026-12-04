use axum::response::Html;
use laravel::prelude::*;
use serde_json::json;

use crate::services::canvas::{PALETTE, SIZE};

pub async fn show() -> Html<&'static str> {
    Html(include_str!("../../../resources/views/canvas.html"))
}

pub async fn config() -> Json<serde_json::Value> {
    Json(json!({ "size": SIZE, "palette": PALETTE }))
}
