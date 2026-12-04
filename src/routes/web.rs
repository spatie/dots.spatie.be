use laravel::prelude::*;

use crate::http::handlers::{canvas, canvas_captures, canvas_connections, canvas_history};

pub fn routes(route: &mut Router) {
    route.get("/", canvas::show);
    route.get("/canvas/config", canvas::config);
    route.get("/ws/rgb", canvas_connections::show);
    route.get("/history", canvas_history::index);
    route.get("/history/captures", canvas_captures::index);
    route.get("/history/images/{captured_at}", canvas_captures::show);
}
