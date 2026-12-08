use laravel::prelude::*;

use crate::http::handlers::{canvas, canvas_captures, canvas_connections, canvas_history, canvas_timelapse};

pub fn routes(route: &mut Router) {
    route.get("/", canvas::show);
    route.get("/canvas/config", canvas::config);
    route.get("/ws/rgb-roster", canvas_connections::show_roster);
    route.get("/ws/rgb-runs", canvas_connections::show_runs);
    route.get("/ws/rgb-deflate", canvas_connections::show_deflate);
    route.get("/history", canvas_history::index);
    route.get("/history/captures", canvas_captures::index);
    route.get("/timelapse", canvas_timelapse::show);
    route.get("/history/timelapse", canvas_timelapse::index);
    route.get("/history/timelapse.m3u8", canvas_timelapse::playlist);
}

// Immutable files without session cookies, so the edge can cache them.
pub fn files(route: &mut Router) {
    route.get("/history/images/{captured_at}", canvas_captures::show);
    route.get("/history/timelapse/v2/segments/{started_at}", canvas_timelapse::segment);
}
