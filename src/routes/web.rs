use laravel::prelude::*;

use crate::http::handlers::{canvas, canvas_captures, canvas_connections, canvas_history, canvas_timelapse};

pub fn routes(route: &mut Router) {
    route.get("/", canvas::show);
    route.get("/canvas/config", canvas::config);
    route.get("/ws/rgb", canvas_connections::show);
    route.get("/history", canvas_history::index);
    route.get("/history/captures", canvas_captures::index);
    route.get("/history/images/{captured_at}", canvas_captures::show);
    route.get("/history/timelapse", canvas_timelapse::index);
    route.get("/history/timelapse/days/{day}", canvas_timelapse::day);
    route.get("/history/timelapse/videos/{started_at}", canvas_timelapse::show);
}
